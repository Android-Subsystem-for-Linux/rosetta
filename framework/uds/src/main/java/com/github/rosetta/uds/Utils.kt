package com.github.rosetta.uds

import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import java.io.FileDescriptor
import java.io.IOException

internal fun unsupported(): Nothing = throw IOException("AF_UNIX 无 host:port 语义")

internal inline fun runQuietly(block: () -> Unit) {
    try {
        block()
    } catch (_: IOException) {
        // Best-effort socket cleanup or option propagation.
    }
}

// ── Os 直达工具 ──

internal fun FileDescriptor.setSockOpt(opt: Int, value: Int) {
    try {
        Os.setsockoptInt(this, OsConstants.SOL_SOCKET, opt, value)
    } catch (e: ErrnoException) {
        throw IOException(e.message, e)
    }
}

internal fun FileDescriptor.listen(backlog: Int) {
    try {
        Os.listen(this, backlog)
    } catch (e: ErrnoException) {
        throw IOException(e.message, e)
    }
}
