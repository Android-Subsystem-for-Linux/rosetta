package com.github.asl.rosetta

import android.app.Application
import android.os.Process
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.container.ExecSessionListener
import com.github.asl.parcel.hosted.SentryState
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.process.Supervisor
import com.github.asl.proto.hosted.ExecutorPhase
import java.io.File
import java.util.UUID
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** Exercises cross-process Sentry ↔ Executor NDK Binder control RPCs on real Employee processes. */
class ExecutorControlBinderTest {
    @Test
    fun setProcessNameSyncsExecutorCommAndResetsToSwapperWhenIdle() = runBlocking(Dispatchers.IO) {
        withContainer { supervisor, container, _ ->
            val initExecutor = awaitExecutors(supervisor, container, ExecutorPhase.ACTIVE).single()
            val initPid = requireNotNull(initExecutor.pid)
            awaitComm(initPid, "busybox")

            assertEquals(0, container.execAndWait("/bin/busybox", "true"))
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
                    assertEquals(0, container.execAndWait("/bin/busybox", "sh", "-c", script))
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
            val (session, writeEnd) = container.holdCatExec()
            try {
                val exited = CompletableDeferred<Int>()
                session.addListener(
                    object : ExecSessionListener {
                        override fun onExit(code: Int) {
                            exited.complete(code)
                        }
                    },
                )
                val victim = TestFixtures.awaitUntil {
                    TestFixtures.executorsByPhase(
                        container,
                        supervisor.listEmployees(),
                        ExecutorPhase.ACTIVE,
                    ).firstOrNull { it.id !in beforeActive && it.pid != null }
                }
                Process.killProcess(requireNotNull(victim.pid))
                val exitCode = withTimeout(TestFixtures.DEFAULT_TIMEOUT) { exited.await() }
                assertNotEquals(0, exitCode)
                assertEquals(SentryState.STATE_RUNNING, container.state().state)
                assertEquals(0, container.execAndWait("/bin/busybox", "true"))
                assertTrue(
                    supervisor.listEmployees().none { it.id == victim.id && it.pid == victim.pid },
                )
            } finally {
                runCatching { writeEnd.close() }.onFailure {}
            }
        }
    }

    private suspend fun withContainer(block: suspend (Supervisor, GuestContainer, File) -> Unit) {
        val instrumentation = InstrumentationRegistry.getInstrumentation()
        val app = instrumentation.targetContext.applicationContext as Application
        val root = RootfsManager.prepareExample(app, instrumentation.context.assets)
        UpstreamGuest.withSupervisor(app) { guest ->
            val id = "executor-binder-${UUID.randomUUID()}"
            val spec = TestFixtures.ociSpec(
                root = root,
                args = listOf("/bin/busybox", "sleep", "300"),
                mounts = listOf(
                    OciSpec.Mount("/proc", "proc"),
                    OciSpec.Mount("/dev", "devtmpfs"),
                ),
            )
            val container = GuestContainer.create(guest.supervisor, id, spec)
            try {
                container.startWithDevNull()
                assertEquals(SentryState.STATE_RUNNING, container.state().state)
                block(guest.supervisor, container, root)
            } finally {
                withContext(NonCancellable) {
                    runCatching { container.delete() }.onFailure {}
                }
            }
        }
    }

    private suspend fun awaitExecutors(
        supervisor: Supervisor,
        container: GuestContainer,
        phase: ExecutorPhase,
    ): List<EmployeeInfo> = TestFixtures.awaitUntil {
        TestFixtures.executorsByPhase(container, supervisor.listEmployees(), phase)
            .takeIf { it.isNotEmpty() }
    }

    private suspend fun awaitComm(pid: Int, expected: String) {
        val commFile = File("/proc/$pid/comm")
        TestFixtures.awaitCondition {
            runCatching { commFile.readText().trim() }.getOrNull() == expected
        }
    }
}
