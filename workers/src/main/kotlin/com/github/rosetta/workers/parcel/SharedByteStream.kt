package com.github.rosetta.workers.parcel

import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.rosetta.proto.hosted.StreamControl
import java.io.Closeable
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.OutputStream
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.channels.Channels
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runInterruptible
import kotlinx.parcelize.IgnoredOnParcel
import kotlinx.parcelize.Parcelize

/** A single reader endpoint. Transfer it before the first read and close it after use. */
@Parcelize
class SharedByteStream internal constructor(
    private val memory: ParcelFileDescriptor,
    private val control: ParcelFileDescriptor,
    private val capacity: Int,
    private val slotBytes: Int,
) : Parcelable,
    Closeable {
    init {
        require(slotBytes > 0 && capacity >= slotBytes && capacity % slotBytes == 0)
    }

    @IgnoredOnParcel
    private val reader = lazy { Reader() }

    /** Advances destination by the bytes read. A successful end of stream returns -1. */
    suspend fun read(destination: ByteBuffer): Int {
        if (!destination.hasRemaining()) return 0
        return runInterruptible(Dispatchers.IO) { reader.value.read(destination) }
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
        control.use {
            memory.use {
                if (reader.isInitialized()) reader.value.close()
            }
        }
    }

    private inner class Reader : Closeable {
        private val data = FileInputStream(memory.fileDescriptor).channel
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
                data.read(destination, (slotOffset + consumed).toLong())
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

        override fun close() {
            input.use { output.use { data.close() } }
        }
    }

    private companion object {
        val CONSUMED: StreamControl = StreamControl.newBuilder().setConsumed(true).build()
    }
}
