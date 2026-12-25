package com.github.asl.rosetta

import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.container.SentryControlBinder
import com.github.asl.parcel.hosted.SentryState
import com.github.asl.process.Supervisor
import java.io.File
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assume.assumeTrue
import org.junit.Test

/** Retains real containers while the host TestAndroidWait exercises independent CLI clients. */
class RunscWaitTest {
    @Test fun retainedContainersSupportIndependentWaiters() = runBlocking(Dispatchers.IO) {
        val arguments = InstrumentationRegistry.getArguments()
        val token = arguments.getString("runsc_wait_token")
        val root = arguments.getString("runsc_wait_root")
        assumeTrue("Requires the host TestAndroidWait driver", token != null && root != null)
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(context.cacheDir, "runsc-wait-$token").apply { check(mkdir()) }
        UpstreamGuest.withSupervisor(context) { guest ->
            val containers = mutableListOf<GuestContainer>()
            try {
                val runningID = "wait-α-$token"
                val stoppedID = "wait-\"stopped\"-$token"
                val sentryDeathID = "wait-sentry-death-$token"
                val running = start(
                    guest.supervisor,
                    runningID,
                    requireNotNull(root),
                    "sleep",
                    "120",
                )
                    .also { containers += it }
                val stopped = start(guest.supervisor, stoppedID, root, "sh", "-c", "exit 37")
                    .also { containers += it }
                val sentryDeath = start(guest.supervisor, sentryDeathID, root, "sleep", "120")
                    .also { containers += it }
                val sentryPID = requireNotNull(
                    guest.supervisor.listEmployees()
                        .single { it.id == sentryDeath.employee }.pid,
                )
                assertEquals(37, awaitStoppedExitCode(guest.supervisor, stoppedID))
                File(directory, "ready.json").writeText(
                    Json.encodeToString(Containers(runningID, stoppedID, sentryDeathID, sentryPID)),
                )
                TestFixtures.awaitCondition(timeout = 120.seconds, interval = 50.milliseconds) {
                    File(directory, "done").exists()
                }
                assertEquals(143, awaitStoppedExitCode(guest.supervisor, runningID))
                assertEquals(37, awaitStoppedExitCode(guest.supervisor, stoppedID))
                // Keep unused references alive for finally cleanup without triggering warnings.
                check(running.employee != stopped.employee)
                // The killed Sentry's record stays until it is deleted.
                val deadEmployee = guest.supervisor.find(sentryDeathID)
                val dead = requireNotNull(deadEmployee)
                assertEquals(null, dead.endpoint)
                assertEquals(137, dead.info.exitCode)
            } finally {
                withContext(NonCancellable) {
                    containers.asReversed().forEach { it.delete() }
                }
                directory.deleteRecursively()
            }
        }
    }

    private suspend fun start(
        supervisor: Supervisor,
        id: String,
        root: String,
        vararg arguments: String,
    ): GuestContainer {
        val spec = TestFixtures.ociSpec(File(root), listOf("/bin/busybox") + arguments)
        val container = GuestContainer.create(supervisor, id, spec)
        var started = false
        try {
            container.startWithDevNull()
            started = true
            return container
        } finally {
            if (!started) withContext(NonCancellable) { container.delete() }
        }
    }

    private suspend fun awaitStoppedExitCode(supervisor: Supervisor, id: String): Int =
        TestFixtures.awaitUntil(interval = 50.milliseconds) {
            val named = checkNotNull(supervisor.find(id)) { "Container missing: $id" }
            val endpoint = named.endpoint
            if (endpoint == null) {
                named.info.exitCode
            } else {
                try {
                    SentryControlBinder.asClient(endpoint).state()
                        .takeIf { it.state == SentryState.STATE_STOPPED }?.exitCode
                } catch (_: android.os.DeadObjectException) {
                    // The supervisor publishes the exit code after Binder death.
                    null
                }
            }
        }

    @Serializable
    private data class Containers(
        val running: String,
        val stopped: String,
        val sentryDeath: String,
        val sentryPid: Int,
    )
}
