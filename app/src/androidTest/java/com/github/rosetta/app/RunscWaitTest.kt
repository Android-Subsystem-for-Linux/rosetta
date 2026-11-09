package com.github.rosetta.app

import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.workers.IContainer
import com.github.rosetta.workers.IContainerListener
import com.github.rosetta.workers.ISupervisor
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ContainerParams
import java.io.File
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.Serializable
import kotlinx.serialization.encodeToString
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
            val containers = mutableListOf<IContainer>()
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
                val sentryID = sentryDeath.state().sentryId
                val sentryPID = requireNotNull(
                    guest.supervisor.listWorkers().single { it.id == sentryID }.pid,
                )
                val exit = CompletableDeferred<Int>()
                val listener = object : IContainerListener.Stub() {
                    override fun onExit(code: Int) {
                        exit.complete(code)
                    }
                }
                try {
                    stopped.addListener(listener)
                    assertEquals(37, withTimeout(30.seconds) { exit.await() })
                } finally {
                    stopped.removeListener(listener)
                }
                File(directory, "ready.json").writeText(
                    Json.encodeToString(Containers(runningID, stoppedID, sentryDeathID, sentryPID)),
                )
                withTimeout(120.seconds) {
                    while (!File(directory, "done").exists()) delay(50.milliseconds)
                }
                assertEquals(ContainerInfo.STATE_STOPPED, running.state().state)
                assertEquals(143, running.state().exitCode)
                assertEquals(37, stopped.state().exitCode)
                assertEquals(ContainerInfo.STATE_STOPPED, sentryDeath.state().state)
                assertEquals(137, sentryDeath.state().exitCode)
            } finally {
                containers.asReversed().forEach { it.delete() }
                directory.deleteRecursively()
            }
        }
    }

    private fun start(
        supervisor: ISupervisor,
        id: String,
        root: String,
        vararg arguments: String,
    ): IContainer {
        val spec = Spec("1.0.2", Root(root), Process("/", listOf("/bin/busybox") + arguments))
        val container = supervisor.createContainer(ContainerParams(id, Json.encodeToString(spec)))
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

    @Serializable
    private data class Containers(
        val running: String,
        val stopped: String,
        val sentryDeath: String,
        val sentryPid: Int,
    )

    @Serializable
    private data class Spec(val ociVersion: String, val root: Root, val process: Process)

    @Serializable
    private data class Root(val path: String)

    @Serializable
    private data class Process(val cwd: String, val args: List<String>)
}
