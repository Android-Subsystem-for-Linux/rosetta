package com.github.rosetta.app

import android.app.Application
import android.os.ParcelFileDescriptor
import android.os.Process
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.proto.hosted.ExecOverrides
import com.github.rosetta.proto.hosted.ExecRequest
import com.github.rosetta.proto.hosted.ExecutorPhase
import com.github.rosetta.proto.hosted.ExecutorUsageSnapshot
import com.github.rosetta.sys.core.ExecSessionControl
import com.github.rosetta.sys.core.ExecSessionListener
import com.github.rosetta.sys.core.parcel.SentryState
import com.github.rosetta.worker.Supervisor
import com.github.rosetta.worker.parcel.WorkerInfo
import java.io.File
import java.util.UUID
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** Exercises cross-process Sentry ↔ Executor NDK Binder control RPCs on real Worker processes. */
class ExecutorControlBinderTest {
    @Test
    fun setProcessNameSyncsExecutorCommAndResetsToSwapperWhenIdle() = runBlocking(Dispatchers.IO) {
        withContainer { supervisor, container, _ ->
            val initExecutor = awaitExecutors(supervisor, container, ExecutorPhase.ACTIVE).single()
            val initPid = requireNotNull(initExecutor.pid)
            awaitComm(initPid, "busybox")

            assertEquals(0, execAndWait(container, "/bin/busybox", "true"))
            val idle = awaitExecutors(supervisor, container, ExecutorPhase.IDLE).single()
            val idlePid = requireNotNull(idle.pid)
            awaitComm(idlePid, "swapper")
        }
    }

    @Test
    fun filesUpdatedDeliversMultipleMappedFilesAcrossExecs() = runBlocking(Dispatchers.IO) {
        withContainer { _, container, root ->
            val staging = File(root, "tmp/binder-files-${UUID.randomUUID()}").apply { mkdirs() }
            try {
                repeat(12) { index ->
                    File(staging, "item-$index.txt").writeText("payload-$index")
                }
                val dir = "/tmp/${staging.name}"
                val script =
                    "for i in \$(/bin/busybox seq 0 11); do " +
                        "/bin/busybox cat $dir/item-\$i.txt >/dev/null || exit 1; " +
                        "done"
                repeat(3) {
                    assertEquals(0, execAndWait(container, "/bin/busybox", "sh", "-c", script))
                }
                assertEquals(SentryState.STATE_RUNNING, container.state().state)
            } finally {
                staging.deleteRecursively()
            }
        }
    }

    @Test
    fun activeExecutorKillTriggersBinderDeathAndContainerRecovers() = runBlocking(Dispatchers.IO) {
        withContainer { supervisor, container, _ ->
            val beforeActive = awaitExecutors(supervisor, container, ExecutorPhase.ACTIVE)
                .map { it.id }
                .toSet()
            val pipe = ParcelFileDescriptor.createPipe()
            try {
                val session = pipe[0].use { input ->
                    openDevNull().use { output ->
                        container.exec(
                            container.id,
                            execRequest("/bin/busybox", "cat").toByteArray(),
                            arrayOf(input, output, output),
                        )
                    }
                }
                val exited = CompletableDeferred<Int>()
                session.addListener(
                    object : ExecSessionListener {
                        override fun onExit(code: Int) {
                            exited.complete(code)
                        }
                    },
                )
                val victim = withTimeout(TIMEOUT) {
                    var found: WorkerInfo? = null
                    while (found == null) {
                        found = executorsByPhase(supervisor, container, ExecutorPhase.ACTIVE)
                            .firstOrNull { it.id !in beforeActive && it.pid != null }
                        if (found == null) delay(POLL_INTERVAL)
                    }
                    found
                }
                Process.killProcess(requireNotNull(victim.pid))
                val exitCode = withTimeout(TIMEOUT) { exited.await() }
                assertNotEquals(0, exitCode)
                assertEquals(SentryState.STATE_RUNNING, container.state().state)
                assertEquals(0, execAndWait(container, "/bin/busybox", "true"))
                assertTrue(
                    supervisor.listWorkers().none { it.id == victim.id && it.pid == victim.pid },
                )
            } finally {
                pipe.forEach { runCatching { it.close() }.onFailure {} }
            }
        }
    }

    private suspend fun withContainer(block: suspend (Supervisor, GuestContainer, File) -> Unit) {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val app = instrumentation.targetContext.applicationContext as Application
        val root = RootfsManager.prepareExample(app, instrumentation.context.assets)
        UpstreamGuest.withSupervisor(app) { guest ->
            val id = "executor-binder-${UUID.randomUUID()}"
            val spec = OciSpec(
                ociVersion = "1.0.2",
                root = OciSpec.Root(root.absolutePath),
                process = OciSpec.Process(
                    cwd = "/",
                    args = listOf("/bin/busybox", "sleep", "300"),
                ),
                mounts = listOf(
                    OciSpec.Mount("/proc", "proc"),
                    OciSpec.Mount("/dev", "devtmpfs"),
                ),
            )
            val container = GuestContainer.create(guest.supervisor, id, Json.encodeToString(spec))
            try {
                openDevNull().use { fd -> container.start(arrayOf(fd, fd, fd)) }
                assertEquals(SentryState.STATE_RUNNING, container.state().state)
                block(guest.supervisor, container, root)
            } finally {
                runCatching { container.delete() }.onFailure {}
            }
        }
    }

    private suspend fun execAndWait(container: GuestContainer, vararg argv: String): Int {
        val session = openDevNull().use { fd ->
            container.exec(container.id, execRequest(*argv).toByteArray(), arrayOf(fd, fd, fd))
        }
        return awaitExit(session)
    }

    private suspend fun awaitExit(session: ExecSessionControl): Int {
        val exited = CompletableDeferred<Int>()
        session.addListener(
            object : ExecSessionListener {
                override fun onExit(code: Int) {
                    exited.complete(code)
                }
            },
        )
        return withTimeout(TIMEOUT) { exited.await() }
    }

    private suspend fun executorsByPhase(
        supervisor: Supervisor,
        container: GuestContainer,
        phase: ExecutorPhase,
    ): List<WorkerInfo> {
        val phases = ExecutorUsageSnapshot.parseFrom(container.executorUsage())
            .executorsList
            .associate { it.workerId to it.phase }
        return supervisor.listWorkers().filter {
            it.parent == container.worker && phases[it.id.value] == phase
        }
    }

    private suspend fun awaitExecutors(
        supervisor: Supervisor,
        container: GuestContainer,
        phase: ExecutorPhase,
    ): List<WorkerInfo> = withTimeout(TIMEOUT) {
        var matched = emptyList<WorkerInfo>()
        while (matched.isEmpty()) {
            matched = executorsByPhase(supervisor, container, phase)
            if (matched.isEmpty()) delay(POLL_INTERVAL)
        }
        matched
    }

    private suspend fun awaitComm(pid: Int, expected: String) = withTimeout(TIMEOUT) {
        val commFile = File("/proc/$pid/comm")
        while (true) {
            val current = runCatching { commFile.readText().trim() }.getOrNull()
            if (current == expected) return@withTimeout
            delay(POLL_INTERVAL)
        }
    }

    private fun execRequest(vararg argv: String): ExecRequest = ExecRequest.newBuilder()
        .setOverrides(ExecOverrides.newBuilder().addAllArgv(argv.asList()))
        .build()

    private fun openDevNull(): ParcelFileDescriptor =
        ParcelFileDescriptor.open(File("/dev/null"), ParcelFileDescriptor.MODE_READ_WRITE)

    private companion object {
        val TIMEOUT = 30.seconds
        val POLL_INTERVAL = 20.milliseconds
    }
}
