package com.github.asl.rosetta

import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class UpstreamGuestTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Test fun stdoutStderrAndExitDrainBeforeContainerDeletion() = runBlocking(Dispatchers.IO) {
        val directory = directory()
        try {
            UpstreamGuest.withSupervisor(context) { guest ->
                val result = guest.run(
                    spec("printf 'output'; printf 'error' >&2; exit 37"),
                    directory,
                    System.nanoTime() + 30.seconds.inWholeNanoseconds,
                )
                assertEquals(37, result.rc)
                assertNull(result.error)
                assertEquals("output", File(directory, "stdout.log").readText())
                assertEquals("error", File(directory, "stderr.log").readText())
                val remaining = guest.supervisor.find(result.containerId)
                assertNull(remaining)
            }
        } finally {
            directory.deleteRecursively()
        }
    }

    @Test fun deadlineFailureCleansContainerAndPipes() = runBlocking(Dispatchers.IO) {
        val directory = directory()
        try {
            UpstreamGuest.withSupervisor(context) { guest ->
                val result = guest.run(
                    spec("/bin/busybox sleep 30"),
                    directory,
                    System.nanoTime() + 4.seconds.inWholeNanoseconds,
                )
                assertEquals(124, result.rc)
                val remaining = guest.supervisor.find(result.containerId)
                assertNull(remaining)
            }
        } finally {
            directory.deleteRecursively()
        }
    }

    @Test fun parentCancellationStopsAnExecutingGuest() = runBlocking(Dispatchers.IO) {
        val directory = directory()
        try {
            UpstreamGuest.withSupervisor(context) { guest ->
                val before = GuestContainer.names(guest.supervisor).toSet()
                coroutineScope {
                    val execution = async {
                        guest.run(
                            spec("printf 'entered'; /bin/busybox sleep 30"),
                            directory,
                            System.nanoTime() + 60.seconds.inWholeNanoseconds,
                        )
                    }
                    try {
                        val output = File(directory, "stdout.log")
                        TestFixtures.awaitCondition(timeout = 15.seconds) {
                            output.exists() && output.readText() == "entered"
                        }
                    } finally {
                        withContext(NonCancellable) {
                            withTimeout(10.seconds) { execution.cancelAndJoin() }
                        }
                    }
                    assertTrue(execution.isCancelled)
                }
                assertEquals(before, GuestContainer.names(guest.supervisor).toSet())
            }
        } finally {
            directory.deleteRecursively()
        }
    }

    @Test fun successfulExitMarkerCannotHideAnAssertion() {
        val exited = UpstreamGuest.Result(0, "[ RUN      ] Sample.Case\n", null, "id", emptyMap())
        assertEquals(listOf("Sample.Case"), exited.exitCompleted)
        val failed = UpstreamGuest.Result(
            0,
            "[ RUN      ] Sample.Case\ntest.cc:42: Failure\n",
            null,
            "id",
            emptyMap(),
        )
        assertTrue(failed.completed.isEmpty())
    }

    private fun directory(): File = TestFixtures.tempDir(context.filesDir, "guest-runner")

    private fun spec(script: String): String = TestFixtures.runscShellSpec(context, script)
}
