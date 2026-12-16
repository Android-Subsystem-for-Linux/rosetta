package com.github.rosetta.worker.parcel

import android.os.ParcelFileDescriptor
import android.os.Parcelable
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import com.github.rosetta.proto.hosted.StreamControl
import com.google.protobuf.Empty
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
    private val reader = lazy { Reader() }

    /** Advances destination by the bytes read. A successful end of stream returns -1. */
    suspend fun read(destination: ByteBuffer): Int {
        if (!destination.hasRemaining()) return 0
        return readMutex.withLock {
            synchronized(closeLock) {
                if (closed.get()) throw IOException("Shared byte stream is closed")
                activeReads++
            }
            try {
                runInterruptible(Dispatchers.IO) { reader.value.read(destination) }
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

    private fun closeDescriptors() {
        runCatching { control.close() }.onFailure {}
        runCatching { memory.close() }.onFailure {}
    }

    private inner class Reader {
        // ParcelFileDescriptor owns both FDs; control keeps interruptible blocking reads while
        // data uses stateless Os.pread so cancelling one read never permanently closes `memory`.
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
            val state: Buffer = destination
            val count = minOf(destination.remaining(), slotSize - consumed)
            val oldLimit = state.limit()
            state.limit(state.position() + count)
            val received = try {
                preadSlice(destination, (slotOffset + consumed).toLong())
            } finally {
                state.limit(oldLimit)
            }
            if (received <= 0) throw IOException("Shared byte stream slot at $slotOffset is short")
            consumed += received
            if (consumed == slotSize) {
                CONSUMED.writeDelimitedTo(output)
                slotOffset = (slotOffset + slotBytes) % capacity
            }
            return received
        }

        private fun preadSlice(destination: ByteBuffer, offset: Long): Int {
            while (true) {
                try {
                    return Os.pread(memory.fileDescriptor, destination, offset)
                } catch (e: ErrnoException) {
                    if (e.errno == OsConstants.EINTR && !closed.get()) continue
                    throw IOException("Shared byte stream pread failed at $offset", e)
                }
            }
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
