package com.github.asl.foundation

import android.os.Parcel
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.asl.foundation.bindings.NativeSharedReader
import com.github.asl.foundation.bindings.SharedReaderState
import com.github.asl.foundation.bindings.StreamException
import java.io.IOException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.ReadOnlyBufferException
import java.nio.channels.ClosedChannelException
import java.nio.channels.ReadableByteChannel
import java.nio.channels.spi.AbstractInterruptibleChannel

/**
 * Interruptible NIO [ReadableByteChannel] backed by a Rust shared-memory ring (`memfd`) and
 * `SOCK_SEQPACKET` control socket.
 *
 * Follows `android.view.Surface`-style [Parcelable] handoff: [writeToParcel] serializes only the
 * stream's protocol state and two FDs (both before the first read and mid-stream when idle), and
 * releases this local handle when [Parcelable.PARCELABLE_WRITE_RETURN_VALUE] is set.
 */
class SharedReadableChannel internal constructor(
    memory: ParcelFileDescriptor,
    control: ParcelFileDescriptor,
    initialState: SharedReaderState,
) : AbstractInterruptibleChannel(),
    ReadableByteChannel,
    Parcelable {

    constructor(
        memory: ParcelFileDescriptor,
        control: ParcelFileDescriptor,
        capacity: Int = SharedByteChannels.DEFAULT_CAPACITY,
        slotBytes: Int = SharedByteChannels.DEFAULT_SLOT_BYTES,
    ) : this(
        memory = memory,
        control = control,
        initialState = SharedReaderState(
            capacity = capacity.toUInt(),
            slotBytes = slotBytes.toUInt(),
            slotOffset = 0u,
            slotSize = 0u,
            consumed = 0u,
            finished = false,
        ),
    )

    private sealed interface Lifecycle {
        class Pending(
            val memory: ParcelFileDescriptor,
            val control: ParcelFileDescriptor,
            val state: SharedReaderState,
        ) : Lifecycle

        class Attached(val native: NativeSharedReader) : Lifecycle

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
        SharedByteChannels.validateReaderState(initialState)
        stagingCapacity = initialState.slotBytes.toInt()
        lifecycle = Lifecycle.Pending(memory, control, initialState)
    }

    @Throws(IOException::class)
    override fun read(dst: ByteBuffer): Int {
        if (dst.isReadOnly) throw ReadOnlyBufferException()
        if (!dst.hasRemaining()) {
            if (!isOpen) throw ClosedChannelException()
            return 0
        }
        return synchronized(ioLock) {
            val handle = ensureNative()
            var completed = false
            try {
                begin()
                val count = readIntoBuffer(handle, dst)
                completed = true
                count
            } catch (e: StreamException.Closed) {
                if (!isOpen) {
                    // Let AbstractInterruptibleChannel.end(false) raise ClosedByInterruptException
                    // or AsynchronousCloseException.
                    -1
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

    override fun describeContents(): Int = Parcelable.CONTENTS_FILE_DESCRIPTOR

    override fun writeToParcel(dest: Parcel, flags: Int) {
        val takeOwnership = (flags and Parcelable.PARCELABLE_WRITE_RETURN_VALUE) != 0
        var shouldCloseHandoff = false
        synchronized(lifecycleLock) {
            when (val current = lifecycle) {
                Lifecycle.Closed ->
                    throw IllegalStateException("Cannot parcel closed SharedReadableChannel")

                is Lifecycle.Pending -> {
                    writeState(dest, current.state)
                    current.memory.writeToParcel(dest, flags)
                    current.control.writeToParcel(dest, flags)
                    if (takeOwnership) {
                        lifecycle = Lifecycle.Closed
                        shouldCloseHandoff = true
                    }
                }

                is Lifecycle.Attached -> {
                    val exported = try {
                        current.native.exportForParcel(takeOwnership)
                    } catch (e: StreamException.Busy) {
                        throw IllegalStateException(
                            "Cannot parcel SharedReadableChannel during active read",
                            e,
                        )
                    } catch (e: StreamException.Closed) {
                        throw IllegalStateException(
                            "Cannot parcel closed SharedReadableChannel",
                            e,
                        )
                    } catch (e: StreamException) {
                        throw IllegalStateException(
                            "Failed to export SharedReadableChannel for parcel",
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
                        // On flags=0, Rust returned fresh dup'd FDs solely for this Parcel write;
                        // close those temporary wrappers after writing. On PARCELABLE_WRITE_RETURN_VALUE,
                        // writeToParcel closes each PFD it succeeded in writing.
                        if (!takeOwnership || !wroteMem) runQuietly { memPfd.close() }
                        if (!takeOwnership || !wroteCtrl) runQuietly { ctrlPfd.close() }
                    }
                    if (takeOwnership) {
                        lifecycle = Lifecycle.Closed
                        current.native.close()
                        shouldCloseHandoff = true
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
                runQuietly { previous.control.close() }
                runQuietly { previous.memory.close() }
            }

            is Lifecycle.Attached -> {
                previous.native.shutdown()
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

    private fun ensureNative(): NativeSharedReader = synchronized(lifecycleLock) {
        if (!isOpen) throw ClosedChannelException()
        when (val current = lifecycle) {
            Lifecycle.Closed -> throw ClosedChannelException()

            is Lifecycle.Attached -> current.native

            is Lifecycle.Pending -> {
                val memFd = current.memory.detachFd()
                val ctrlFd = try {
                    current.control.detachFd()
                } catch (t: Throwable) {
                    runQuietly { ParcelFileDescriptor.adoptFd(memFd).close() }
                    throw t
                }
                val native = try {
                    NativeSharedReader.open(memFd, ctrlFd, current.state)
                } catch (e: StreamException) {
                    throw SharedByteChannels.toIoException(e)
                }
                lifecycle = Lifecycle.Attached(native)
                native
            }
        }
    }

    private fun readIntoBuffer(handle: NativeSharedReader, dst: ByteBuffer): Int {
        if (dst.isDirect) {
            val count = handle.readInto(dst)
            if (count > 0) {
                val view: Buffer = dst
                view.position(view.position() + count)
            }
            return count
        }
        val staging = stagingBuffer ?: ByteBuffer.allocateDirect(stagingCapacity).also {
            stagingBuffer = it
        }
        val view: Buffer = staging
        view.clear()
        view.limit(minOf(dst.remaining(), staging.capacity()))
        val count = handle.readInto(staging)
        if (count > 0) {
            view.position(0)
            view.limit(count)
            dst.put(staging)
        }
        return count
    }

    companion object {
        private fun writeState(dest: Parcel, state: SharedReaderState) {
            dest.writeInt(state.capacity.toInt())
            dest.writeInt(state.slotBytes.toInt())
            dest.writeInt(state.slotOffset.toInt())
            dest.writeInt(state.slotSize.toInt())
            dest.writeInt(state.consumed.toInt())
            dest.writeInt(if (state.finished) 1 else 0)
        }

        private fun readState(source: Parcel): SharedReaderState = SharedReaderState(
            capacity = source.readInt().toUInt(),
            slotBytes = source.readInt().toUInt(),
            slotOffset = source.readInt().toUInt(),
            slotSize = source.readInt().toUInt(),
            consumed = source.readInt().toUInt(),
            finished = source.readInt() != 0,
        )

        @JvmField
        val CREATOR: Parcelable.Creator<SharedReadableChannel> =
            object : Parcelable.Creator<SharedReadableChannel> {
                override fun createFromParcel(source: Parcel): SharedReadableChannel {
                    val state = readState(source)
                    val memory = ParcelFileDescriptor.CREATOR.createFromParcel(source)
                    val control = try {
                        ParcelFileDescriptor.CREATOR.createFromParcel(source)
                    } catch (t: Throwable) {
                        runQuietly { memory.close() }
                        throw t
                    }
                    return try {
                        SharedReadableChannel(memory, control, state)
                    } catch (t: Throwable) {
                        runQuietly { control.close() }
                        runQuietly { memory.close() }
                        throw t
                    }
                }

                override fun newArray(size: Int): Array<SharedReadableChannel?> = arrayOfNulls(size)
            }
    }
}
