package com.github.rosetta.app

import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.sys.core.ISentry
import com.github.rosetta.sys.core.parcel.SentryState
import com.github.rosetta.worker.ISupervisor
import com.github.rosetta.worker.parcel.AsyncReply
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
                    AsyncReply.await(guest.supervisor) { listWorkers(it) }.items
                        .single { it.id == sentryDeath.worker }.pid,
                )
                assertEquals(37, awaitStoppedExitCode(guest.supervisor, stoppedID))
                File(directory, "ready.json").writeText(
                    Json.encodeToString(Containers(runningID, stoppedID, sentryDeathID, sentryPID)),
                )
                withTimeout(120.seconds) {
                    while (!File(directory, "done").exists()) delay(50.milliseconds)
                }
                assertEquals(143, awaitStoppedExitCode(guest.supervisor, runningID))
                assertEquals(37, awaitStoppedExitCode(guest.supervisor, stoppedID))
                // Keep unused references alive for finally cleanup without triggering warnings.
                check(running.worker != stopped.worker)
                // The killed Sentry's record stays until it is deleted.
                val deadWorker = AsyncReply.awaitOrNull(guest.supervisor) {
                    find(sentryDeathID, it)
                }
                val dead = requireNotNull(deadWorker)
                assertEquals(null, dead.endpoint)
                assertEquals(137, dead.info.exitCode)
            } finally {
                containers.asReversed().forEach { it.delete() }
                directory.deleteRecursively()
            }
        }
    }

    private suspend fun start(
        supervisor: ISupervisor,
        id: String,
        root: String,
        vararg arguments: String,
    ): GuestContainer {
        val spec = OciSpec(
            "1.0.2",
            OciSpec.Root(root),
            OciSpec.Process("/", listOf("/bin/busybox") + arguments),
        )
        val container = GuestContainer.create(supervisor, id, Json.encodeToString(spec))
        var started = false
        try {
            ParcelFileDescriptor.open(File("/dev/null"), ParcelFileDescriptor.MODE_READ_WRITE)
                .use { fd -> AsyncReply.await(container) { start(arrayOf(fd, fd, fd), it) } }
            started = true
            return container
        } finally {
            if (!started) container.delete()
        }
    }

    private suspend fun awaitStoppedExitCode(supervisor: ISupervisor, id: String): Int =
        withTimeout<Int>(30.seconds) {
            while (true) {
                val found = AsyncReply.awaitOrNull(supervisor) { find(id, it) }
                val named = checkNotNull(found) { "Container missing: $id" }
                val endpoint = named.endpoint
                if (endpoint == null) {
                    named.info.exitCode?.let { return@withTimeout it }
                } else {
                    val state = runCatching { ISentry.Stub.asInterface(endpoint).state() }
                        .getOrNull()
                    if (state != null && state.state == SentryState.STATE_STOPPED) {
                        return@withTimeout state.exitCode
                    }
                }
                delay(50.milliseconds)
            }
            error("unreachable")
        }

    @Serializable
    private data class Containers(
        val running: String,
        val stopped: String,
        val sentryDeath: String,
        val sentryPid: Int,
    )
}
