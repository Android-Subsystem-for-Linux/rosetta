package com.github.asl.foundation

import android.os.ParcelFileDescriptor
import com.github.asl.foundation.bindings.SharedReaderState
import com.github.asl.foundation.bindings.SharedWriterState
import com.github.asl.foundation.bindings.StreamException
import com.github.asl.foundation.bindings.openSharedByteStreamPair
import java.io.IOException

/** Factory and shared helpers for [SharedReadableChannel] and [SharedWritableChannel]. */
object SharedByteChannels {
    const val DEFAULT_SLOT_BYTES: Int = 16 * 1024
    const val DEFAULT_CAPACITY: Int = 8 * DEFAULT_SLOT_BYTES

    /** Creates a connected `(reader, writer)` pair backed by an anonymous memfd ring. */
    @JvmStatic
    @JvmOverloads
    @Throws(IOException::class)
    fun openPair(
        capacity: Int = DEFAULT_CAPACITY,
        slotBytes: Int = DEFAULT_SLOT_BYTES,
    ): Pair<SharedReadableChannel, SharedWritableChannel> {
        validateGeometry(capacity, slotBytes)
        val pair = try {
            openSharedByteStreamPair(capacity.toUInt(), slotBytes.toUInt())
        } catch (e: StreamException) {
            throw toIoException(e)
        }
        val readerMem = ParcelFileDescriptor.adoptFd(pair.readerMemoryFd)
        val readerCtrl = ParcelFileDescriptor.adoptFd(pair.readerControlFd)
        val writerMem = ParcelFileDescriptor.adoptFd(pair.writerMemoryFd)
        val writerCtrl = ParcelFileDescriptor.adoptFd(pair.writerControlFd)
        return Pair(
            SharedReadableChannel(
                readerMem,
                readerCtrl,
                pair.capacity.toInt(),
                pair.slotBytes.toInt(),
            ),
            SharedWritableChannel(
                writerMem,
                writerCtrl,
                pair.capacity.toInt(),
                pair.slotBytes.toInt(),
            ),
        )
    }

    internal fun validateGeometry(capacity: Int, slotBytes: Int) {
        require(slotBytes in 1..capacity && capacity % slotBytes == 0) {
            "Invalid shared byte channel geometry: capacity=$capacity slotBytes=$slotBytes"
        }
    }

    internal fun validateReaderState(state: SharedReaderState) {
        val capacity = state.capacity.toInt()
        val slotBytes = state.slotBytes.toInt()
        val slotOffset = state.slotOffset.toInt()
        val slotSize = state.slotSize.toInt()
        val consumed = state.consumed.toInt()
        validateGeometry(capacity, slotBytes)
        require(slotOffset in 0 until capacity && slotOffset % slotBytes == 0) {
            "Invalid reader slotOffset=$slotOffset for capacity=$capacity slotBytes=$slotBytes"
        }
        require(slotSize in 0..slotBytes && consumed in 0..slotSize) {
            "Invalid reader cursor consumed=$consumed slotSize=$slotSize slotBytes=$slotBytes"
        }
        require(!state.finished || consumed == slotSize) {
            "Finished reader cannot retain unread bytes"
        }
    }

    internal fun validateWriterState(state: SharedWriterState) {
        val capacity = state.capacity.toInt()
        val slotBytes = state.slotBytes.toInt()
        val slotOffset = state.slotOffset.toInt()
        val pending = state.pending.toInt()
        validateGeometry(capacity, slotBytes)
        val slotCount = capacity / slotBytes
        require(slotOffset in 0 until capacity && slotOffset % slotBytes == 0) {
            "Invalid writer slotOffset=$slotOffset for capacity=$capacity slotBytes=$slotBytes"
        }
        require(pending in 0..slotCount) {
            "Invalid writer pending=$pending for slotCount=$slotCount"
        }
    }

    internal fun toIoException(error: StreamException): IOException = when (error) {
        is StreamException.Remote -> IOException(error.detail)
        is StreamException.BrokenPipe -> IOException(error.detail, error)
        is StreamException.Protocol -> IOException(error.detail, error)
        is StreamException.Io -> IOException(error.detail, error)
        is StreamException.InvalidState -> IOException(error.detail, error)
        is StreamException.Busy -> IOException(error.message, error)
        is StreamException.Closed -> IOException(error.message, error)
    }
}
