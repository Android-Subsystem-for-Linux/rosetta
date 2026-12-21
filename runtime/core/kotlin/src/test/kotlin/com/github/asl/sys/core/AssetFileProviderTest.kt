package com.github.asl.sys.core

import android.system.ErrnoException
import java.io.File
import java.nio.file.Files
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CyclicBarrier
import kotlin.concurrent.thread
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class AssetFileProviderTest {
    @Test
    fun ensureDirectorySucceedsUnderConcurrentCreation() {
        val tempRoot = Files.createTempDirectory("asset-provider-test").toFile()
        try {
            repeat(8) { round ->
                val target = File(tempRoot, "round-$round/nested/fingerprint")
                val threads = 16
                val barrier = CyclicBarrier(threads)
                val failures = CopyOnWriteArrayList<Throwable>()
                val workers = (0 until threads).map {
                    thread {
                        try {
                            barrier.await()
                            AssetFileProvider.ensureDirectory(target)
                        } catch (error: Throwable) {
                            failures.add(error)
                        }
                    }
                }
                workers.forEach { it.join(5_000) }
                assertTrue("concurrent ensureDirectory failed: $failures", failures.isEmpty())
                assertTrue(target.isDirectory)
            }
        } finally {
            tempRoot.deleteRecursively()
        }
    }

    @Test
    fun ensureDirectoryThrowsWhenBlockedByRegularFile() {
        val tempRoot = Files.createTempDirectory("asset-provider-file").toFile()
        try {
            val blocker = File(tempRoot, "not-a-dir").apply { writeText("occupied") }
            assertThrows(ErrnoException::class.java) {
                AssetFileProvider.ensureDirectory(blocker)
            }
        } finally {
            tempRoot.deleteRecursively()
        }
    }
}
