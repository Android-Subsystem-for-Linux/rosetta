package com.github.asl.foundation.io

import android.os.Parcel
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import android.util.Log
import com.github.asl.foundation.bindings.NativeSharedWriter
import com.github.asl.foundation.bindings.SharedWriterState
import com.github.asl.foundation.bindings.StreamException
import com.github.asl.foundation.bindings.sendSharedStreamFinished
import java.io.IOException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.channels.ClosedChannelException
import java.nio.channels.WritableByteChannel

/**
 * Interruptible NIO [WritableByteChannel] backed by a Rust shared-memory ring (`memfd`) and
 * `SOCK_SEQPACKET` control socket.
 *
 * Normal [WritableByteChannel.close] publishes a clean EOF terminal frame unless [finish] was already called or this
 * handle was handed off via [writeToParcel]. Call [finish] with a non-null message to propagate an
 * explicit producer error to the consumer.
 */
class SharedWritableChannel internal constructor(
    memory: ParcelFileDescriptor,
    control: ParcelFileDescriptor,
    private var pendingState: SharedWriterState,
) : SharedByteChannel(memory, control, pendingState.slotBytes.toInt()),
    WritableByteChannel {

    constructor(
        memory: ParcelFileDescriptor,
        control: ParcelFileDescriptor,
        capacity: Int = SharedByteChannels.DEFAULT_CAPACITY,
        slotBytes: Int = SharedByteChannels.DEFAULT_SLOT_BYTES,
    ) : this(
        memory = memory,
        control = control,
        pendingState = SharedWriterState(
            capacity = capacity.toUInt(),
            slotBytes = slotBytes.toUInt(),
            slotOffset = 0u,
            pending = 0u,
            finished = false,
        ),
    )

    @Volatile
    private var handedOff = false

    init {
        SharedByteChannels.validateWriterState(pendingState)
    }

    override val channelLabel: String get() = "SharedWritableChannel"

    @Throws(IOException::class)
    override fun write(src: ByteBuffer): Int {
        if (!src.hasRemaining()) {
            if (!isOpen) throw ClosedChannelException()
            return 0
        }
        return synchronized(ioLock) {
            val handle = ensureAttachedHandle() as NativeSharedWriter
            runInterruptibleIo(0) { writeFromBuffer(handle, src) }
        }
    }

    /**
     * Publishes the terminal frame (`error == null` or empty for normal EOF, non-empty to fail the
     * consumer's read with an [IOException]). Idempotent once finished.
     */
    @Throws(IOException::class)
    fun finish(error: String? = null) {
        synchronized(ioLock) {
            val handledPending = synchronized(lifecycleLock) {
                if (!isOpen || isLifecycleClosedLocked()) throw ClosedChannelException()
                handedOff = false
                val pendingCtrl = pendingControlLocked() ?: return@synchronized false
                if (!pendingState.finished) {
                    try {
                        sendSharedStreamFinished(pendingCtrl.fd, error)
                    } catch (e: StreamException) {
                        throw SharedByteChannels.toIoException(e)
                    }
                    pendingState = pendingState.copy(finished = true)
                }
                true
            }
            if (handledPending) return
            val handle = ensureAttachedHandle() as NativeSharedWriter
            runInterruptibleIo(Unit) { handle.finish(error) }
        }
    }

    override fun openNativeLocked(memoryFd: Int, controlFd: Int): AutoCloseable =
        NativeSharedWriter.open(memoryFd, controlFd, pendingState)

    override fun writePendingStateLocked(dest: Parcel) = writeState(dest, pendingState)

    override fun exportAttachedLocked(
        handle: AutoCloseable,
        takeOwnership: Boolean,
    ): ExportedParcel {
        val exported = (handle as NativeSharedWriter).exportForParcel(takeOwnership)
        return ExportedParcel(exported.memoryFd, exported.controlFd) { dest ->
            writeState(dest, exported.state)
        }
    }

    override fun onActiveIoLocked() {
        handedOff = false
    }

    override fun onHandedOffLocked() {
        handedOff = true
    }

    override fun onClosePending(control: ParcelFileDescriptor) {
        if (!pendingState.finished && !handedOff) {
            try {
                sendSharedStreamFinished(control.fd, null)
            } catch (_: StreamException.BrokenPipe) {
                // Peer already closed the control socket.
            } catch (error: StreamException) {
                Log.w("SharedWritableChannel", "Failed sending stream finish on close", error)
            }
        }
    }

    override fun shutdownAttached(handle: AutoCloseable) =
        (handle as NativeSharedWriter).shutdown(sendEof = !handedOff)

    private fun writeFromBuffer(handle: NativeSharedWriter, src: ByteBuffer): Int {
        if (src.isDirect) {
            val written = handle.writeFrom(src).toInt()
            if (written > 0) {
                val view: Buffer = src
                view.position(view.position() + written)
            }
            return written
        }
        val staging = stagingDirectBuffer()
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
                override fun createFromParcel(source: Parcel): SharedWritableChannel =
                    SharedByteChannels.readParcelChannel(
                        source,
                        ::readState,
                        ::SharedWritableChannel,
                    )

                override fun newArray(size: Int): Array<SharedWritableChannel?> = arrayOfNulls(size)
            }
    }
}
