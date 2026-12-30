package com.github.asl.foundation.io

import android.os.Parcel
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.asl.foundation.bindings.NativeSharedReader
import com.github.asl.foundation.bindings.SharedReaderState
import java.io.IOException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.ReadOnlyBufferException
import java.nio.channels.ClosedChannelException
import java.nio.channels.ReadableByteChannel

/**
 * Interruptible NIO [ReadableByteChannel] backed by a Rust shared-memory ring (`memfd`) and
 * `SOCK_SEQPACKET` control socket.
 */
class SharedReadableChannel internal constructor(
    memory: ParcelFileDescriptor,
    control: ParcelFileDescriptor,
    private val initialState: SharedReaderState,
) : SharedByteChannel(memory, control, initialState.slotBytes.toInt()),
    ReadableByteChannel {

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

    init {
        SharedByteChannels.validateReaderState(initialState)
    }

    override val channelLabel: String get() = "SharedReadableChannel"

    @Throws(IOException::class)
    override fun read(dst: ByteBuffer): Int {
        if (dst.isReadOnly) throw ReadOnlyBufferException()
        if (!dst.hasRemaining()) {
            if (!isOpen) throw ClosedChannelException()
            return 0
        }
        return synchronized(ioLock) {
            val handle = ensureAttachedHandle() as NativeSharedReader
            runInterruptibleIo(-1) { readIntoBuffer(handle, dst) }
        }
    }

    override fun openNativeLocked(memoryFd: Int, controlFd: Int): AutoCloseable =
        NativeSharedReader.open(memoryFd, controlFd, initialState)

    override fun writePendingStateLocked(dest: Parcel) = writeState(dest, initialState)

    override fun exportAttachedLocked(
        handle: AutoCloseable,
        takeOwnership: Boolean,
    ): ExportedParcel {
        val exported = (handle as NativeSharedReader).exportForParcel(takeOwnership)
        return ExportedParcel(exported.memoryFd, exported.controlFd) { dest ->
            writeState(dest, exported.state)
        }
    }

    override fun shutdownAttached(handle: AutoCloseable) = (handle as NativeSharedReader).shutdown()

    private fun readIntoBuffer(handle: NativeSharedReader, dst: ByteBuffer): Int {
        if (dst.isDirect) {
            val count = handle.readInto(dst)
            if (count > 0) {
                val view: Buffer = dst
                view.position(view.position() + count)
            }
            return count
        }
        val staging = stagingDirectBuffer()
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
                override fun createFromParcel(source: Parcel): SharedReadableChannel =
                    SharedByteChannels.readParcelChannel(
                        source,
                        ::readState,
                        ::SharedReadableChannel,
                    )

                override fun newArray(size: Int): Array<SharedReadableChannel?> = arrayOfNulls(size)
            }
    }
}
