package com.github.asl.rosetta

import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.process.Boss
import com.github.asl.sys.core.SentryControlBinder
import com.github.asl.sys.core.parcel.SentryState
import java.io.File
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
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
        UpstreamGuest.withBoss(context) { guest ->
            val containers = mutableListOf<GuestContainer>()
            try {
                val runningID = "wait-α-$token"
                val stoppedID = "wait-\"stopped\"-$token"
                val sentryDeathID = "wait-sentry-death-$token"
                val running = start(
                    guest.boss,
                    runningID,
                    requireNotNull(root),
                    "sleep",
                    "120",
                )
                    .also { containers += it }
                val stopped = start(guest.boss, stoppedID, root, "sh", "-c", "exit 37")
                    .also { containers += it }
                val sentryDeath = start(guest.boss, sentryDeathID, root, "sleep", "120")
                    .also { containers += it }
                val sentryPID = requireNotNull(
                    guest.boss.listEmployees()
                        .single { it.id == sentryDeath.employee }.pid,
                )
                assertEquals(37, awaitStoppedExitCode(guest.boss, stoppedID))
                File(directory, "ready.json").writeText(
                    Json.encodeToString(Containers(runningID, stoppedID, sentryDeathID, sentryPID)),
                )
                withTimeout(120.seconds) {
                    while (!File(directory, "done").exists()) delay(50.milliseconds)
                }
                assertEquals(143, awaitStoppedExitCode(guest.boss, runningID))
                assertEquals(37, awaitStoppedExitCode(guest.boss, stoppedID))
                // Keep unused references alive for finally cleanup without triggering warnings.
                check(running.employee != stopped.employee)
                // The killed Sentry's record stays until it is deleted.
                val deadEmployee = guest.boss.find(sentryDeathID)
                val dead = requireNotNull(deadEmployee)
                assertEquals(null, dead.endpoint)
                assertEquals(137, dead.info.exitCode)
            } finally {
                containers.asReversed().forEach { it.delete() }
                directory.deleteRecursively()
            }
        }
    }

    private suspend fun start(
        boss: Boss,
        id: String,
        root: String,
        vararg arguments: String,
    ): GuestContainer {
        val spec = OciSpec(
            "1.0.2",
            OciSpec.Root(root),
            OciSpec.Process("/", listOf("/bin/busybox") + arguments),
        )
        val container = GuestContainer.create(boss, id, Json.encodeToString(spec))
        var started = false
        try {
            ParcelFileDescriptor.open(File("/dev/null"), ParcelFileDescriptor.MODE_READ_WRITE)
                .use { fd -> container.start(arrayOf(fd, fd, fd)) }
            started = true
            return container
        } finally {
            if (!started) container.delete()
        }
    }

    private suspend fun awaitStoppedExitCode(boss: Boss, id: String): Int =
        withTimeout(30.seconds) {
            var exitCode: Int?
            do {
                val named = checkNotNull(boss.find(id)) { "Container missing: $id" }
                val endpoint = named.endpoint
                exitCode = if (endpoint == null) {
                    named.info.exitCode
                } else {
                    try {
                        SentryControlBinder.asClient(endpoint).state()
                            .takeIf { it.state == SentryState.STATE_STOPPED }?.exitCode
                    } catch (_: android.os.DeadObjectException) {
                        // The boss publishes the exit code after Binder death.
                        null
                    }
                }
                if (exitCode == null) delay(50.milliseconds)
            } while (exitCode == null)
            exitCode
        }

    @Serializable
    private data class Containers(
        val running: String,
        val stopped: String,
        val sentryDeath: String,
        val sentryPid: Int,
    )
}
