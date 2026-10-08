package com.github.rosetta.processes

import android.content.Context
import android.os.Build
import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import androidx.annotation.RequiresApi
import com.sun.jna.Library
import com.sun.jna.Native
import java.io.File
import java.io.IOException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** Anonymous ordinary files and the shared, short-lived named-creation lock. */
class MemoryFiles(context: Context) {
    private val cacheRoot = context.cacheDir
    private val memoryRoot = File(cacheRoot, "memory")
    private val lockFile = File(
        requireNotNull(context.getDatabasePath("rosetta.db").parentFile),
        "memory-file.lock",
    )

    suspend fun createProbeFile(): ParcelFileDescriptor = withContext(Dispatchers.IO) {
        val anonymous = try {
            open(cacheRoot, O_TMPFILE or OsConstants.O_RDWR or OsConstants.O_EXCL)
        } catch (error: ErrnoException) {
            if (!anonymousFileUnsupported(error)) throw error
            null
        }
        if (anonymous != null) {
            try {
                // API26 bionic open ignores mode unless O_CREAT is present.
                Os.fchmod(anonymous.fileDescriptor, OWNER_READ_WRITE)
                return@withContext anonymous
            } catch (error: ErrnoException) {
                anonymous.close()
                throw error
            }
        }
        withCreationLock {
            removeResiduals()
            val file = File.createTempFile(PROBE_PREFIX, PROBE_SUFFIX, cacheRoot)
            val descriptor = open(file, OsConstants.O_RDWR)
            try {
                Os.fchmod(descriptor.fileDescriptor, OWNER_READ_WRITE)
                unlink(file)
                descriptor
            } catch (error: ErrnoException) {
                descriptor.close()
                throw error
            }
        }
    }

    suspend fun cleanResiduals() = withContext(Dispatchers.IO) {
        // Avoid loading JNA when there is no named residue. Re-scan under lock.
        if (residuals().isNotEmpty()) withCreationLock { removeResiduals() }
    }

    private fun anonymousFileUnsupported(error: ErrnoException): Boolean =
        error.errno == OsConstants.EOPNOTSUPP || error.errno == OsConstants.EINVAL ||
            (
                (error.errno == OsConstants.EISDIR || error.errno == OsConstants.ENOENT) &&
                    cacheRoot.isDirectory
                )

    private fun open(file: File, flags: Int): ParcelFileDescriptor {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            return openWithSdk(file, flags)
        }
        // Earlier PFD.dup clears CLOEXEC; libc.open + adoptFd needs no duplicate.
        val fd = libc.open(file.path, flags or O_CLOEXEC, OWNER_READ_WRITE)
        if (fd < 0) throw ErrnoException("open", Native.getLastError())
        return ParcelFileDescriptor.adoptFd(fd)
    }

    @RequiresApi(Build.VERSION_CODES.Q)
    private fun openWithSdk(file: File, flags: Int): ParcelFileDescriptor {
        // PFD.dup preserves CLOEXEC from API29 with this app's target SDK.
        val source = Os.open(file.path, flags or OsConstants.O_CLOEXEC, OWNER_READ_WRITE)
        val duplicate = try {
            ParcelFileDescriptor.dup(source)
        } catch (error: IOException) {
            closeSourceAfterFailure(source, error)
            throw error
        }
        try {
            Os.close(source)
        } catch (error: ErrnoException) {
            duplicate.close()
            throw error
        }
        return duplicate
    }

    private fun closeSourceAfterFailure(source: java.io.FileDescriptor, error: IOException) {
        try {
            Os.close(source)
        } catch (failure: ErrnoException) {
            error.addSuppressed(failure)
        }
    }

    private fun <T> withCreationLock(action: () -> T): T =
        open(lockFile, OsConstants.O_CREAT or OsConstants.O_RDWR or OsConstants.O_NOFOLLOW).use {
            while (libc.flock(it.fd, LOCK_EX) != 0) {
                val error = Native.getLastError()
                if (error != OsConstants.EINTR) throw ErrnoException("flock", error)
            }
            action() // Closing the only lock FD also releases flock on failure.
        }

    private fun residuals(): List<File> = listOf(memoryRoot, cacheRoot).flatMap { directory ->
        val exists = try {
            Os.stat(directory.path)
            true
        } catch (error: ErrnoException) {
            if (error.errno != OsConstants.ENOENT) throw error
            false
        }
        if (!exists) {
            emptyList()
        } else {
            val files = directory.listFiles() ?: throw IOException("Cannot list $directory")
            files.filter { file ->
                if (directory == memoryRoot) {
                    MEMORY_PREFIXES.any { file.name.startsWith(it) }
                } else {
                    file.name.startsWith(PROBE_PREFIX) && file.name.endsWith(PROBE_SUFFIX)
                }
            }
        }
    }

    private fun removeResiduals() {
        for (file in residuals()) {
            try {
                unlink(file)
            } catch (error: ErrnoException) {
                if (error.errno != OsConstants.ENOENT) throw error
            }
        }
    }

    private interface LibC : Library {
        fun open(path: String, flags: Int, mode: Int): Int
        fun flock(fd: Int, operation: Int): Int
        fun unlink(path: String): Int
    }

    private fun unlink(file: File) {
        if (libc.unlink(file.path) != 0) throw ErrnoException("unlink", Native.getLastError())
    }

    private companion object {
        // NDK arm64 asm/fcntl.h + asm-generic/fcntl.h; absent from public OsConstants.
        const val O_TMPFILE = 0x404000
        const val O_CLOEXEC = 0x80000
        const val OWNER_READ_WRITE = 0x180 // 0600
        const val LOCK_EX = 2
        const val PROBE_PREFIX = "shared-probe-"
        const val PROBE_SUFFIX = ".tmp"
        val MEMORY_PREFIXES = listOf(".rosetta-sentry-memory-", ".systrap-memory-")
        val libc: LibC by lazy { Native.load("c", LibC::class.java) }
    }
}
