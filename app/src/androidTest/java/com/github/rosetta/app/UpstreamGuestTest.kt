package com.github.rosetta.app

import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.util.UUID
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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
                assertNull(guest.supervisor.getContainer(result.containerId))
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
                assertNull(guest.supervisor.getContainer(result.containerId))
                assertFalse(
                    guest.supervisor.listWorkers().any {
                        it.containerId ==
                            result.containerId
                    },
                )
            }
        } finally {
            directory.deleteRecursively()
        }
    }

    @Test fun parentCancellationStopsAnExecutingGuest() = runBlocking(Dispatchers.IO) {
        val directory = directory()
        try {
            UpstreamGuest.withSupervisor(context) { guest ->
                val before = guest.supervisor.listContainers().map { it.containerId }.toSet()
                val execution = async {
                    guest.run(
                        spec("printf 'entered'; /bin/busybox sleep 30"),
                        directory,
                        System.nanoTime() + 60.seconds.inWholeNanoseconds,
                    )
                }
                try {
                    withTimeout(15.seconds) {
                        val output = File(directory, "stdout.log")
                        while (!output.exists() ||
                            output.readText() != "entered"
                        ) {
                            delay(20.milliseconds)
                        }
                    }
                } finally {
                    withTimeout(10.seconds) { execution.cancelAndJoin() }
                }
                assertTrue(execution.isCancelled)
                assertEquals(
                    before,
                    guest.supervisor.listContainers().map {
                        it.containerId
                    }.toSet(),
                )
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

    private fun directory(): File = File(context.filesDir, "guest-runner-${UUID.randomUUID()}")
        .apply { check(mkdirs()) }

    private fun spec(script: String): JSONObject {
        val root = File(context.filesDir, "runsc-integration")
        check(File(root, "bin/busybox").canExecute()) {
            "Provide the ordinary rootfs fixture first"
        }
        return JSONObject().put("ociVersion", "1.0.2")
            .put("root", JSONObject().put("path", root.absolutePath))
            .put(
                "process",
                JSONObject().put("cwd", "/")
                    .put("args", JSONArray(listOf("/bin/busybox", "sh", "-c", script))),
            )
    }
}
