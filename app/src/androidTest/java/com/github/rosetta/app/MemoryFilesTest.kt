package com.github.rosetta.app

import android.content.Context
import android.content.ContextWrapper
import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.processes.MemoryFiles
import com.sun.jna.Library
import com.sun.jna.Native
import java.io.File
import java.util.UUID
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

/** Exercises the common flock boundary with real descriptors in the app domain. */
class MemoryFilesTest {
    private class MemoryContext(base: Context, val root: File) : ContextWrapper(base) {
        override fun getCacheDir(): File = File(root, "cache").apply { mkdirs() }
        override fun getDatabasePath(name: String): File = File(root, name)
    }

    private interface LibC : Library {
        fun flock(fd: Int, operation: Int): Int
        fun fcntl(fd: Int, operation: Int, argument: Int): Int
    }

    @Test fun cleanupWaitsForCreatorAndPreservesAnonymousReferences() = runBlocking(
        Dispatchers.IO,
    ) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "memory-files-" + UUID.randomUUID()).apply {
            mkdirs()
        }
        val context = MemoryContext(app, directory)
        val memory = File(context.cacheDir, "memory").apply { mkdirs() }
        val owner = File(memory, ".systrap-memory-active").apply { createNewFile() }
        val probe = File(context.cacheDir, "shared-probe-orphan.tmp").apply { createNewFile() }
        val unrelated = File(context.cacheDir, "different-cache").apply { writeText("keep") }
        val lockFile = File(directory, "memory-file.lock")
        val files = MemoryFiles(context)
        try {
            files.createProbeFile().use { live ->
                assertEquals(0L, Os.fstat(live.fileDescriptor).st_nlink)
                assertEquals(
                    OWNER_READ_WRITE,
                    Os.fstat(live.fileDescriptor).st_mode and MODE_BITS,
                )
                val libc = Native.load("c", LibC::class.java)
                assertTrue(
                    libc.fcntl(live.fd, OsConstants.F_GETFD, 0) and OsConstants.FD_CLOEXEC != 0,
                )
                Os.ftruncate(live.fileDescriptor, PAGE_BYTES)
                val bytes = byteArrayOf(1, 2, 3)
                assertEquals(
                    bytes.size,
                    Os.pwrite(live.fileDescriptor, bytes, 0, bytes.size, 0),
                )
                ParcelFileDescriptor.open(
                    lockFile,
                    ParcelFileDescriptor.MODE_CREATE or ParcelFileDescriptor.MODE_READ_WRITE,
                ).use { lock ->
                    assertEquals(0, libc.flock(lock.fd, LOCK_EX))
                    val cleaning = async { files.cleanResiduals() }
                    try {
                        delay(100)
                        assertFalse(cleaning.isCompleted)
                        assertTrue(owner.exists())
                    } finally {
                        assertEquals(0, libc.flock(lock.fd, LOCK_UN))
                    }
                    withTimeout(TIMEOUT_MS) { cleaning.await() }
                }
                assertFalse(owner.exists())
                assertFalse(probe.exists())
                assertEquals("keep", unrelated.readText())
                assertTrue(lockFile.exists())
                val copy = ByteArray(bytes.size)
                assertEquals(copy.size, Os.pread(live.fileDescriptor, copy, 0, copy.size, 0))
                assertTrue(bytes.contentEquals(copy))
            }
        } finally {
            directory.deleteRecursively()
        }
    }

    @Test fun failedCleanupIsReportedAndDoesNotRecurseIntoOtherContent() = runBlocking(
        Dispatchers.IO,
    ) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "memory-files-" + UUID.randomUUID()).apply {
            mkdirs()
        }
        val context = MemoryContext(app, directory)
        val memory = File(context.cacheDir, "memory").apply { mkdirs() }
        val blocked = File(memory, ".systrap-memory-directory").apply { mkdirs() }
        val child = File(blocked, "keep").apply { writeText("keep") }
        try {
            try {
                MemoryFiles(context).cleanResiduals()
                fail("A failed unlink must reach the caller")
            } catch (failure: ErrnoException) {
                assertEquals(OsConstants.EISDIR, failure.errno)
            }
            assertEquals("keep", child.readText())
        } finally {
            directory.deleteRecursively()
        }
    }

    private companion object {
        const val LOCK_EX = 2
        const val LOCK_UN = 8
        const val PAGE_BYTES = 4096L
        const val TIMEOUT_MS = 10_000L
        const val OWNER_READ_WRITE = 0x180
        const val MODE_BITS = 0x1ff
    }
}
