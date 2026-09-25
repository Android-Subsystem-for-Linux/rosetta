package com.github.rosetta.uds

import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import java.io.FileDescriptor
import java.io.IOException


internal fun unsupported(): Nothing =
    throw IOException("AF_UNIX 无 host:port 语义")

// ── Os 直达工具 ──

internal fun FileDescriptor.setSockOpt(opt: Int, value: Int) {
    try {
        Os.setsockoptInt(this, OsConstants.SOL_SOCKET, opt, value)
    } catch (e: ErrnoException) {
        e.rethrowAsIOExceptionCompat()
    }
}

internal fun FileDescriptor.listen(backlog: Int) {
    try {
        Os.listen(this, backlog)
    } catch (e: ErrnoException) {
        e.rethrowAsIOExceptionCompat()
    }
}

internal fun ErrnoException.rethrowAsIOExceptionCompat(): Nothing {
    val newException = IOException(message)
    newException.initCause(this)
    throw newException
}