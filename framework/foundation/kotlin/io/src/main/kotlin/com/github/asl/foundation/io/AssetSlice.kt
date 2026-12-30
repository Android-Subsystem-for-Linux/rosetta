package com.github.asl.foundation.io

import android.os.ParcelFileDescriptor
import java.io.Closeable
import java.io.IOException

/**
 * Read-only byte slice `[offset .. offset + length)` backed by [fd].
 *
 * Ownership follows [fd]: callers must [close] the slice when done, or call [dup] to obtain an
 * independent closeable descriptor sharing the same underlying open file description.
 */
class AssetSlice(val fd: ParcelFileDescriptor, val offset: Long, val length: Long) : Closeable {
    init {
        require(offset >= 0L) { "Negative AssetSlice offset: $offset" }
        require(length >= 0L) { "Negative AssetSlice length: $length" }
    }

    /** Returns an independent `dup()` of this slice safe for callers to close. */
    @Throws(IOException::class)
    fun dup(): AssetSlice = AssetSlice(fd.dup(), offset, length)

    override fun close() {
        fd.close()
    }
}

internal inline fun runQuietly(block: () -> Unit) {
    try {
        block()
    } catch (_: IOException) {
        // Best-effort descriptor cleanup.
    }
}
