package com.github.asl.foundation.io

import android.os.Parcel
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
        val cap = pair.capacity.toInt()
        val slot = pair.slotBytes.toInt()
        return Pair(
            SharedReadableChannel(
                ParcelFileDescriptor.adoptFd(pair.readerMemoryFd),
                ParcelFileDescriptor.adoptFd(pair.readerControlFd),
                cap,
                slot,
            ),
            SharedWritableChannel(
                ParcelFileDescriptor.adoptFd(pair.writerMemoryFd),
                ParcelFileDescriptor.adoptFd(pair.writerControlFd),
                cap,
                slot,
            ),
        )
    }

    internal fun validateGeometry(capacity: Int, slotBytes: Int) {
        require(slotBytes in 1..capacity && capacity % slotBytes == 0) {
            "Invalid shared byte channel geometry: capacity=$capacity slotBytes=$slotBytes"
        }
    }

    internal fun validateSlotOffset(capacity: Int, slotBytes: Int, slotOffset: Int): Int {
        validateGeometry(capacity, slotBytes)
        require(slotOffset in 0 until capacity && slotOffset % slotBytes == 0) {
            "Invalid slotOffset=$slotOffset for capacity=$capacity slotBytes=$slotBytes"
        }
        return capacity / slotBytes
    }

    internal fun validateReaderState(state: SharedReaderState) {
        val slotBytes = state.slotBytes.toInt()
        val slotSize = state.slotSize.toInt()
        val consumed = state.consumed.toInt()
        validateSlotOffset(state.capacity.toInt(), slotBytes, state.slotOffset.toInt())
        require(slotSize in 0..slotBytes && consumed in 0..slotSize) {
            "Invalid reader cursor consumed=$consumed slotSize=$slotSize slotBytes=$slotBytes"
        }
        require(!state.finished || consumed == slotSize) {
            "Finished reader cannot retain unread bytes"
        }
    }

    internal fun validateWriterState(state: SharedWriterState) {
        val slotCount = validateSlotOffset(
            state.capacity.toInt(),
            state.slotBytes.toInt(),
            state.slotOffset.toInt(),
        )
        val pending = state.pending.toInt()
        require(pending in 0..slotCount) {
            "Invalid writer pending=$pending for slotCount=$slotCount"
        }
    }

    internal inline fun <S, T> readParcelChannel(
        source: Parcel,
        readState: (Parcel) -> S,
        build: (ParcelFileDescriptor, ParcelFileDescriptor, S) -> T,
    ): T {
        val state = readState(source)
        val memory = ParcelFileDescriptor.CREATOR.createFromParcel(source)
        val control = try {
            ParcelFileDescriptor.CREATOR.createFromParcel(source)
        } catch (t: Throwable) {
            runQuietly { memory.close() }
            throw t
        }
        return try {
            build(memory, control, state)
        } catch (t: Throwable) {
            runQuietly { control.close() }
            runQuietly { memory.close() }
            throw t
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
