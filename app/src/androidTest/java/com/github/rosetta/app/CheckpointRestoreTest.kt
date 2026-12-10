package com.github.rosetta.app

import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.sys.core.parcel.SentryState
import com.github.rosetta.worker.parcel.AsyncReply
import java.io.File
import java.io.RandomAccessFile
import java.util.UUID
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** checkpoint/restore through the public container contract used by runsc. */
class CheckpointRestoreTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Test fun restoredGuestContinuesExactlyWhereTheCheckpointStopped() = runBlocking(
        Dispatchers.IO,
    ) {
        val saved = directory()
        val restored = directory()
        val image = directory()
        try {
            UpstreamGuest.withSupervisor(context) { guest ->
                val spec = spec(COUNTER)
                val first = guest.run(spec, saved, deadline(), onStarted = { container ->
                    awaitLine(File(saved, "stdout.log"), "5")
                    AsyncReply.await(container) { checkpoint(image.absolutePath, false, it) }
                })
                // Without leave-running, the saved container exits normally.
                assertEquals(0, first.rc)
                assertNull(first.error)
                assertTrue(File(image, "checkpoint.img").isFile)
                val second = guest.run(spec, restored, deadline(), launch = restoreFrom(image))
                assertEquals(0, second.rc)
                assertNull(second.error)
                assertEquals(EXPECTED, lines(saved) + lines(restored))
            }
        } finally {
            listOf(saved, restored, image).forEach { it.deleteRecursively() }
        }
    }

    @Test fun leaveRunningKeepsTheGuestAndTheImageRestoresTwice() = runBlocking(
        Dispatchers.IO,
    ) {
        val original = directory()
        val image = directory()
        val restored = List(2) { directory() }
        try {
            UpstreamGuest.withSupervisor(context) { guest ->
                val spec = spec(COUNTER)
                var savedAt = emptyList<String>()
                val first = guest.run(spec, original, deadline(), onStarted = { container ->
                    awaitLine(File(original, "stdout.log"), "5")
                    AsyncReply.await(container) { pause(it) }
                    savedAt = lines(original)
                    AsyncReply.await(container) { checkpoint(image.absolutePath, true, it) }
                    assertEquals(SentryState.STATE_PAUSED, container.state().state)
                    AsyncReply.await(container) { resume(it) }
                    assertEquals(SentryState.STATE_RUNNING, container.state().state)
                })
                assertEquals(0, first.rc)
                assertEquals(EXPECTED, lines(original))
                for (directory in restored) {
                    val result = guest.run(spec, directory, deadline(), launch = restoreFrom(image))
                    assertEquals(0, result.rc)
                    val continuation = lines(directory)
                    assertEquals(EXPECTED.drop(savedAt.size), continuation)
                }
            }
        } finally {
            (restored + original + image).forEach { it.deleteRecursively() }
        }
    }

    @Test fun failedImageCommitKeepsTheGuestRunning() = runBlocking(Dispatchers.IO) {
        val original = directory()
        val image = directory()
        val destination = File(image, "checkpoint.img").apply { check(mkdir()) }
        try {
            UpstreamGuest.withSupervisor(context) { guest ->
                val result = guest.run(
                    spec(COUNTER),
                    original,
                    deadline(),
                    onStarted = { container ->
                        awaitLine(File(original, "stdout.log"), "5")
                        val failure = runCatching {
                            AsyncReply.await(container) {
                                checkpoint(image.absolutePath, false, it)
                            }
                        }.exceptionOrNull()
                        assertTrue(
                            "Expected IllegalStateException, got $failure",
                            failure is IllegalStateException,
                        )
                        assertTrue(destination.isDirectory)
                        assertEquals(SentryState.STATE_RUNNING, container.state().state)
                    },
                )
                assertEquals(0, result.rc)
                assertNull(result.error)
                assertEquals(EXPECTED, lines(original))
            }
        } finally {
            listOf(original, image).forEach { it.deleteRecursively() }
        }
    }

    @Test fun truncatedImageStopsTheNewSentryAndAllowsAnotherRestore() = runBlocking(
        Dispatchers.IO,
    ) {
        val original = directory()
        val restored = directory()
        val image = directory()
        val damaged = directory()
        try {
            UpstreamGuest.withSupervisor(context) { guest ->
                val spec = spec(COUNTER)
                val saved = guest.run(spec, original, deadline(), onStarted = { container ->
                    awaitLine(File(original, "stdout.log"), "5")
                    AsyncReply.await(container) { checkpoint(image.absolutePath, false, it) }
                })
                assertEquals(0, saved.rc)
                val truncated = File(image, "checkpoint.img")
                    .copyTo(File(damaged, "checkpoint.img"))
                RandomAccessFile(truncated, "rw").use { it.setLength(it.length() / 2) }
                val container = GuestContainer.create(
                    guest.supervisor,
                    "damaged-${UUID.randomUUID()}",
                    spec,
                )
                try {
                    ParcelFileDescriptor.open(
                        File("/dev/null"),
                        ParcelFileDescriptor.MODE_READ_WRITE,
                    ).use { fd ->
                        val failure = runCatching {
                            AsyncReply.await(container) {
                                restore(damaged.absolutePath, arrayOf(fd, fd, fd), it)
                            }
                        }.exceptionOrNull()
                        assertTrue("Expected failure on truncated image", failure is Exception)
                    }
                    withTimeout(30.seconds) {
                        while (container.state().state != SentryState.STATE_STOPPED ||
                            AsyncReply.await(guest.supervisor) {
                                listWorkers(it)
                            }.items.isNotEmpty()
                        ) {
                            delay(20.milliseconds)
                        }
                    }
                } finally {
                    container.delete()
                }
                val result = guest.run(spec, restored, deadline(), launch = restoreFrom(image))
                assertEquals(0, result.rc)
                assertNull(result.error)
                assertEquals(EXPECTED, lines(original) + lines(restored))
            }
        } finally {
            listOf(original, restored, image, damaged).forEach { it.deleteRecursively() }
        }
    }

    private fun restoreFrom(
        image: File,
    ): suspend (GuestContainer, Array<ParcelFileDescriptor>) -> Unit = { container, stdio ->
        AsyncReply.await(container) { restore(image.absolutePath, stdio, it) }
    }

    private suspend fun awaitLine(file: File, line: String) = withTimeout(30.seconds) {
        while (!file.exists() || line !in file.readLines()) delay(20.milliseconds)
    }

    private fun lines(directory: File) =
        File(directory, "stdout.log").readLines().map(String::trim).filter(String::isNotEmpty)

    private fun deadline() = System.nanoTime() + 60.seconds.inWholeNanoseconds

    private fun directory(): File = File(context.filesDir, "checkpoint-${UUID.randomUUID()}")
        .apply { check(mkdirs()) }

    private fun spec(script: String): String {
        val root = File(context.filesDir, "runsc-integration")
        check(File(root, "bin/busybox").canExecute()) {
            "Provide the ordinary rootfs fixture first"
        }
        return Json.encodeToString(
            OciSpec(
                "1.0.2",
                OciSpec.Root(root.absolutePath),
                OciSpec.Process("/", listOf("/bin/busybox", "sh", "-c", script)),
            ),
        )
    }

    private companion object {
        const val COUNT = 20
        const val COUNTER =
            "i=0; while [ \$i -lt $COUNT ]; do echo \$i; i=\$((i+1)); sleep 0.1; done; echo done"
        val EXPECTED = (0 until COUNT).map(Int::toString) + "done"
    }
}
