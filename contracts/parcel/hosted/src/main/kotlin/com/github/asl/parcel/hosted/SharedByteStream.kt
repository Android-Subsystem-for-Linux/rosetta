package com.github.asl.parcel.hosted

import android.os.ParcelFileDescriptor
import android.os.Parcelable
import android.system.Os
import android.system.OsConstants
import com.github.asl.compat.jna.LibC
import com.github.asl.proto.hosted.StreamControl
import com.google.protobuf.Empty
import com.sun.jna.Pointer
import java.io.Closeable
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.OutputStream
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.channels.Channels
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.parcelize.IgnoredOnParcel
import kotlinx.parcelize.Parcelize

/** A single reader endpoint. Transfer it before the first read and close it after use. */
@Parcelize
class SharedByteStream(
    private val memory: ParcelFileDescriptor,
    private val control: ParcelFileDescriptor,
    private val capacity: Int,
    private val slotBytes: Int,
) : Parcelable,
    Closeable {
    init {
        require(slotBytes in 1..capacity && capacity % slotBytes == 0)
    }

    @IgnoredOnParcel
    private val readMutex = Mutex()

    @IgnoredOnParcel
    private val closeLock = Any()

    @IgnoredOnParcel
    private val closed = AtomicBoolean(false)

    @IgnoredOnParcel
    private var activeReads = 0

    @IgnoredOnParcel
    private var mappedAddress: Pointer? = null

    @IgnoredOnParcel
    private var reader: Reader? = null

    /** Advances destination by the bytes read. A successful end of stream returns -1. */
    suspend fun read(destination: ByteBuffer): Int {
        if (!destination.hasRemaining()) return 0
        return readMutex.withLock {
            synchronized(closeLock) {
                if (closed.get()) throw IOException("Shared byte stream is closed")
                activeReads++
            }
            try {
                runInterruptible(Dispatchers.IO) { getOrCreateReader().read(destination) }
            } finally {
                val closeNow = synchronized(closeLock) {
                    activeReads--
                    activeReads == 0 && closed.get()
                }
                if (closeNow) closeDescriptors()
            }
        }
    }

    suspend fun copyTo(output: OutputStream): Long {
        val data = ByteArray(slotBytes)
        val buffer = ByteBuffer.wrap(data)
        val state: Buffer = buffer
        var total = 0L
        while (true) {
            state.clear()
            val count = read(buffer)
            if (count < 0) return total
            runInterruptible(Dispatchers.IO) { output.write(data, 0, count) }
            total += count
        }
    }

    override fun close() {
        val closeNow = synchronized(closeLock) {
            if (!closed.compareAndSet(false, true)) return
            if (activeReads == 0) {
                true
            } else {
                // Wake any blocked control-socket read without closing the FD number yet.
                runCatching {
                    Os.shutdown(control.fileDescriptor, OsConstants.SHUT_RDWR)
                }.onFailure {}
                false
            }
        }
        if (closeNow) closeDescriptors()
    }

    private fun getOrCreateReader(): Reader {
        reader?.let { return it }
        val address = LibC.mmap(
            length = capacity.toLong(),
            prot = LibC.PROT_READ,
            flags = LibC.MAP_SHARED,
            fd = memory.fd,
            offset = 0L,
        )
        val created = try {
            Reader(address.getByteBuffer(0L, capacity.toLong()).asReadOnlyBuffer())
        } catch (t: Throwable) {
            runCatching { LibC.munmap(address, capacity.toLong()) }.onFailure {}
            throw t
        }
        mappedAddress = address
        reader = created
        return created
    }

    private fun closeDescriptors() {
        val address = mappedAddress
        mappedAddress = null
        reader = null
        if (address != null) {
            runCatching { LibC.munmap(address, capacity.toLong()) }.onFailure {}
        }
        runCatching { control.close() }.onFailure {}
        runCatching { memory.close() }.onFailure {}
    }

    private inner class Reader(
        // Read-only view of the mmap'd ring; never exposed outside SharedByteStream and
        // cleared before LibC.munmap runs in closeDescriptors() once activeReads == 0.
        private val mappedBuffer: ByteBuffer,
    ) {
        // ParcelFileDescriptor owns both FDs; control keeps interruptible blocking reads while
        // memory stays mmap'd read-only so cancelling one read never invalidates `memory`.
        private val input = Channels.newInputStream(FileInputStream(control.fileDescriptor).channel)
            .buffered()
        private val output =
            Channels.newOutputStream(FileOutputStream(control.fileDescriptor).channel)
        private var slotOffset = 0
        private var slotSize = 0
        private var consumed = 0
        private var finished = false

        fun read(destination: ByteBuffer): Int {
            if (finished) return -1
            if (consumed == slotSize && !nextSlot()) return -1
            val count = minOf(destination.remaining(), slotSize - consumed)
            val start = slotOffset + consumed
            val source: Buffer = mappedBuffer
            source.clear()
            source.position(start)
            source.limit(start + count)
            destination.put(mappedBuffer)
            consumed += count
            if (consumed == slotSize) {
                CONSUMED.writeDelimitedTo(output)
                slotOffset = (slotOffset + slotBytes) % capacity
            }
            return count
        }

        private fun nextSlot(): Boolean {
            val frame = StreamControl.parseDelimitedFrom(input)
                ?: throw IOException("Shared byte stream closed before its terminal frame")
            when (frame.kindCase) {
                StreamControl.KindCase.READY_BYTES -> {
                    slotSize = frame.readyBytes
                    if (slotSize !in 1..slotBytes) {
                        throw IOException("Invalid shared byte stream slot size $slotSize")
                    }
                    consumed = 0
                    return true
                }

                StreamControl.KindCase.FINISHED -> {
                    if (frame.finished.isNotEmpty()) throw IOException(frame.finished)
                    finished = true
                    return false
                }

                else -> throw IOException("Unexpected shared byte stream frame ${frame.kindCase}")
            }
        }
    }

    private companion object {
        val CONSUMED: StreamControl =
            StreamControl.newBuilder().setConsumed(Empty.getDefaultInstance()).build()
    }
}
