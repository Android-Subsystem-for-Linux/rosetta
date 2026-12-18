package com.github.asl.foundation

import android.os.Parcel
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.asl.foundation.bindings.NativeSharedWriter
import com.github.asl.foundation.bindings.SharedWriterState
import com.github.asl.foundation.bindings.StreamException
import com.github.asl.foundation.bindings.sendSharedStreamFinished
import java.io.IOException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.channels.ClosedChannelException
import java.nio.channels.WritableByteChannel
import java.nio.channels.spi.AbstractInterruptibleChannel

/**
 * Interruptible NIO [WritableByteChannel] backed by a Rust shared-memory ring (`memfd`) and
 * `SOCK_SEQPACKET` control socket.
 *
 * Follows `android.view.Surface`-style [Parcelable] handoff: [writeToParcel] serializes only the
 * stream's protocol state and two FDs (both before the first write and mid-stream when idle), and
 * releases this local handle when [Parcelable.PARCELABLE_WRITE_RETURN_VALUE] is set.
 *
 * Normal [close] publishes a clean EOF terminal frame unless [finish] was already called or this
 * handle was handed off via [writeToParcel]. Call [finish] with a non-null message to propagate an
 * explicit producer error to the consumer.
 */
class SharedWritableChannel internal constructor(
    memory: ParcelFileDescriptor,
    control: ParcelFileDescriptor,
    initialState: SharedWriterState,
) : AbstractInterruptibleChannel(),
    WritableByteChannel,
    Parcelable {

    constructor(
        memory: ParcelFileDescriptor,
        control: ParcelFileDescriptor,
        capacity: Int = SharedByteChannels.DEFAULT_CAPACITY,
        slotBytes: Int = SharedByteChannels.DEFAULT_SLOT_BYTES,
    ) : this(
        memory = memory,
        control = control,
        initialState = SharedWriterState(
            capacity = capacity.toUInt(),
            slotBytes = slotBytes.toUInt(),
            slotOffset = 0u,
            pending = 0u,
            finished = false,
        ),
    )

    private sealed interface Lifecycle {
        class Pending(
            val memory: ParcelFileDescriptor,
            val control: ParcelFileDescriptor,
            var state: SharedWriterState,
            var handedOff: Boolean = false,
        ) : Lifecycle

        class Attached(val native: NativeSharedWriter, var handedOff: Boolean = false) : Lifecycle

        data object Closed : Lifecycle
    }

    private val lifecycleLock = Any()
    private val ioLock = Any()
    private val stagingCapacity: Int
    private var lifecycle: Lifecycle
    private var stagingBuffer: ByteBuffer? = null

    @Volatile
    private var handoffClosing = false

    init {
        SharedByteChannels.validateWriterState(initialState)
        stagingCapacity = initialState.slotBytes.toInt()
        lifecycle = Lifecycle.Pending(memory, control, initialState)
    }

    @Throws(IOException::class)
    override fun write(src: ByteBuffer): Int {
        if (!src.hasRemaining()) {
            if (!isOpen) throw ClosedChannelException()
            return 0
        }
        return synchronized(ioLock) {
            val handle = ensureNative()
            var completed = false
            try {
                begin()
                val written = writeFromBuffer(handle, src)
                completed = true
                written
            } catch (e: StreamException.Closed) {
                if (!isOpen) {
                    0
                } else {
                    throw ClosedChannelException().apply { initCause(e) }
                }
            } catch (e: StreamException) {
                completed = true
                throw SharedByteChannels.toIoException(e)
            } finally {
                end(completed)
            }
        }
    }

    /**
     * Publishes the terminal frame (`error == null` or empty for normal EOF, non-empty to fail the
     * consumer's read with an [IOException]). Idempotent once finished.
     */
    @Throws(IOException::class)
    fun finish(error: String? = null) {
        synchronized(ioLock) {
            val pending = synchronized(lifecycleLock) {
                if (!isOpen) throw ClosedChannelException()
                when (val current = lifecycle) {
                    Lifecycle.Closed -> throw ClosedChannelException()

                    is Lifecycle.Pending -> {
                        current.handedOff = false
                        current
                    }

                    is Lifecycle.Attached -> {
                        current.handedOff = false
                        null
                    }
                }
            }
            if (pending != null) {
                if (pending.state.finished) return
                try {
                    sendSharedStreamFinished(pending.control.fd, error)
                } catch (e: StreamException) {
                    throw SharedByteChannels.toIoException(e)
                }
                pending.state = pending.state.copy(finished = true)
                return
            }
            val handle = ensureNative()
            var completed = false
            try {
                begin()
                handle.finish(error)
                completed = true
            } catch (e: StreamException.Closed) {
                if (isOpen) throw ClosedChannelException().apply { initCause(e) }
            } catch (e: StreamException) {
                completed = true
                throw SharedByteChannels.toIoException(e)
            } finally {
                end(completed)
            }
        }
    }

    override fun describeContents(): Int = Parcelable.CONTENTS_FILE_DESCRIPTOR

    override fun writeToParcel(dest: Parcel, flags: Int) {
        val takeOwnership = (flags and Parcelable.PARCELABLE_WRITE_RETURN_VALUE) != 0
        var shouldCloseHandoff = false
        synchronized(lifecycleLock) {
            when (val current = lifecycle) {
                Lifecycle.Closed ->
                    throw IllegalStateException("Cannot parcel closed SharedWritableChannel")

                is Lifecycle.Pending -> {
                    writeState(dest, current.state)
                    current.memory.writeToParcel(dest, flags)
                    current.control.writeToParcel(dest, flags)
                    if (takeOwnership) {
                        lifecycle = Lifecycle.Closed
                        shouldCloseHandoff = true
                    } else {
                        current.handedOff = true
                    }
                }

                is Lifecycle.Attached -> {
                    val exported = try {
                        current.native.exportForParcel(takeOwnership)
                    } catch (e: StreamException.Busy) {
                        throw IllegalStateException(
                            "Cannot parcel SharedWritableChannel during active write",
                            e,
                        )
                    } catch (e: StreamException.Closed) {
                        throw IllegalStateException(
                            "Cannot parcel closed SharedWritableChannel",
                            e,
                        )
                    } catch (e: StreamException) {
                        throw IllegalStateException(
                            "Failed to export SharedWritableChannel for parcel",
                            e,
                        )
                    }
                    val memPfd = ParcelFileDescriptor.adoptFd(exported.memoryFd)
                    val ctrlPfd = ParcelFileDescriptor.adoptFd(exported.controlFd)
                    var wroteMem = false
                    var wroteCtrl = false
                    try {
                        writeState(dest, exported.state)
                        memPfd.writeToParcel(dest, flags)
                        wroteMem = true
                        ctrlPfd.writeToParcel(dest, flags)
                        wroteCtrl = true
                    } finally {
                        if (!takeOwnership || !wroteMem) runQuietly { memPfd.close() }
                        if (!takeOwnership || !wroteCtrl) runQuietly { ctrlPfd.close() }
                    }
                    if (takeOwnership) {
                        lifecycle = Lifecycle.Closed
                        current.native.close()
                        shouldCloseHandoff = true
                    } else {
                        current.handedOff = true
                    }
                }
            }
        }
        if (shouldCloseHandoff) {
            closeAfterHandoff()
        }
    }

    override fun implCloseChannel() {
        if (handoffClosing) return
        val previous = synchronized(lifecycleLock) {
            lifecycle.also { lifecycle = Lifecycle.Closed }
        }
        when (previous) {
            Lifecycle.Closed -> Unit

            is Lifecycle.Pending -> {
                if (!previous.state.finished && !previous.handedOff) {
                    runCatching { sendSharedStreamFinished(previous.control.fd, null) }.onFailure {}
                }
                runQuietly { previous.control.close() }
                runQuietly { previous.memory.close() }
            }

            is Lifecycle.Attached -> {
                previous.native.shutdown(sendEof = !previous.handedOff)
                previous.native.close()
            }
        }
    }

    private fun closeAfterHandoff() {
        handoffClosing = true
        try {
            close()
        } finally {
            handoffClosing = false
        }
    }

    private fun ensureNative(): NativeSharedWriter = synchronized(lifecycleLock) {
        if (!isOpen) throw ClosedChannelException()
        when (val current = lifecycle) {
            Lifecycle.Closed -> throw ClosedChannelException()

            is Lifecycle.Attached -> {
                current.handedOff = false
                current.native
            }

            is Lifecycle.Pending -> {
                val memFd = current.memory.detachFd()
                val ctrlFd = try {
                    current.control.detachFd()
                } catch (t: Throwable) {
                    runQuietly { ParcelFileDescriptor.adoptFd(memFd).close() }
                    throw t
                }
                val native = try {
                    NativeSharedWriter.open(memFd, ctrlFd, current.state)
                } catch (e: StreamException) {
                    throw SharedByteChannels.toIoException(e)
                }
                lifecycle = Lifecycle.Attached(native, handedOff = false)
                native
            }
        }
    }

    private fun writeFromBuffer(handle: NativeSharedWriter, src: ByteBuffer): Int {
        if (src.isDirect) {
            val written = handle.writeFrom(src).toInt()
            if (written > 0) {
                val view: Buffer = src
                view.position(view.position() + written)
            }
            return written
        }
        val staging = stagingBuffer ?: ByteBuffer.allocateDirect(stagingCapacity).also {
            stagingBuffer = it
        }
        val stagingView: Buffer = staging
        val srcView: Buffer = src
        var total = 0
        while (src.hasRemaining()) {
            val chunk = minOf(src.remaining(), staging.capacity())
            stagingView.clear()
            if (src.hasArray()) {
                staging.put(src.array(), src.arrayOffset() + src.position(), chunk)
                srcView.position(src.position() + chunk)
            } else {
                val savedLimit = src.limit()
                srcView.limit(src.position() + chunk)
                try {
                    staging.put(src)
                } finally {
                    srcView.limit(savedLimit)
                }
            }
            stagingView.flip()
            total += handle.writeFrom(staging).toInt()
        }
        return total
    }

    companion object {
        private fun writeState(dest: Parcel, state: SharedWriterState) {
            dest.writeInt(state.capacity.toInt())
            dest.writeInt(state.slotBytes.toInt())
            dest.writeInt(state.slotOffset.toInt())
            dest.writeInt(state.pending.toInt())
            dest.writeInt(if (state.finished) 1 else 0)
        }

        private fun readState(source: Parcel): SharedWriterState = SharedWriterState(
            capacity = source.readInt().toUInt(),
            slotBytes = source.readInt().toUInt(),
            slotOffset = source.readInt().toUInt(),
            pending = source.readInt().toUInt(),
            finished = source.readInt() != 0,
        )

        @JvmField
        val CREATOR: Parcelable.Creator<SharedWritableChannel> =
            object : Parcelable.Creator<SharedWritableChannel> {
                override fun createFromParcel(source: Parcel): SharedWritableChannel {
                    val state = readState(source)
                    val memory = ParcelFileDescriptor.CREATOR.createFromParcel(source)
                    val control = try {
                        ParcelFileDescriptor.CREATOR.createFromParcel(source)
                    } catch (t: Throwable) {
                        runQuietly { memory.close() }
                        throw t
                    }
                    return try {
                        SharedWritableChannel(memory, control, state)
                    } catch (t: Throwable) {
                        runQuietly { control.close() }
                        runQuietly { memory.close() }
                        throw t
                    }
                }

                override fun newArray(size: Int): Array<SharedWritableChannel?> = arrayOfNulls(size)
            }
    }
}
