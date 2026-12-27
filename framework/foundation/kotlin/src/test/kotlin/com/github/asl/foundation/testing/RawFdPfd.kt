package com.github.asl.foundation.testing

import android.os.ParcelFileDescriptor
import com.sun.jna.LastErrorException
import com.sun.jna.Library
import com.sun.jna.Native
import java.nio.file.Path

/** Host JVM [ParcelFileDescriptor] test wrapper backed directly by POSIX `open`/`close`. */
class RawFdPfd(private var rawFd: Int) : ParcelFileDescriptor(null) {
    override fun getFd(): Int {
        check(rawFd >= 0) { "RawFdPfd already closed or detached" }
        return rawFd
    }

    override fun detachFd(): Int {
        check(rawFd >= 0) { "RawFdPfd already closed or detached" }
        val out = rawFd
        rawFd = -1
        return out
    }

    override fun close() {
        val fd = rawFd
        if (fd >= 0) {
            rawFd = -1
            try {
                posix.close(fd)
            } catch (error: LastErrorException) {
                System.err.println("RawFdPfd: close(fd=$fd) failed: ${error.message}")
            }
        }
    }

    private interface Posix : Library {
        @Throws(LastErrorException::class)
        fun open(path: String, flags: Int, mode: Int): Int

        @Throws(LastErrorException::class)
        fun close(fd: Int): Int
    }

    companion object {
        private const val O_RDONLY = 0
        private val posix: Posix = Native.load("c", Posix::class.java)

        fun openReadOnly(path: Path): RawFdPfd = RawFdPfd(posix.open(path.toString(), O_RDONLY, 0))
    }
}
