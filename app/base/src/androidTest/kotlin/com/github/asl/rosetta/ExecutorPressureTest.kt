package com.github.asl.rosetta

import android.os.DeadObjectException
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.system.Os
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.container.ExecSessionControl
import com.github.asl.parcel.hosted.SentryState
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.process.EmployeeFactoryRegistry
import com.github.asl.process.EmployeeManager
import com.github.asl.process.EmployeeSlots
import com.github.asl.process.EmployeeTree
import com.github.asl.process.SupervisorDatabase
import com.github.asl.proto.hosted.ExecutorPhase
import com.github.asl.proto.hosted.ExecutorUsageSnapshot
import java.io.File
import java.util.UUID
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Full reservation pressure with actual active/idle executors, not 512 live processes. */
class ExecutorPressureTest {
    @Test fun idlePoolRetainsPeakAndReusesEveryOriginalEmployee() = runBlocking(
        Dispatchers.IO,
    ) {
        val fixture = Fixture(this)
        val sessions = mutableListOf<Pair<ExecSessionControl, ParcelFileDescriptor>>()
        try {
            val container = fixture.start()
            // Peak = 7 (1 init + 6 execs) -> adaptive idleTarget = ceil(7/2) = 4 (maxIdleExecutors).
            repeat(6) { sessions += fixture.holdExec(container) }
            val peakRunning = fixture.executors(container, ExecutorPhase.ACTIVE)
            assertEquals(7, peakRunning.size)
            val peakBinders = peakRunning.associate { it.id to fixture.employeeBinder(it.id) }
            sessions.forEach { it.second.close() }
            sessions.forEach { fixture.awaitExit(it.first) }
            sessions.clear()
            fixture.awaitIdle(container, count = 4, active = 1)
            val initEmployee = fixture.executors(container, ExecutorPhase.ACTIVE).single()
            val retainedIdle = fixture.executors(container, ExecutorPhase.IDLE)
            assertEquals(4, retainedIdle.size)
            val retained = (listOf(initEmployee) + retainedIdle)
                .associate { it.id to fixture.employeeBinder(it.id) }
            assertTrue(retained.values.all { it.isBinderAlive })
            assertTrue(
                peakBinders.filterKeys { it !in retained }.values.none { it.isBinderAlive },
            )

            repeat(2) { round ->
                val started = SystemClock.elapsedRealtimeNanos()
                repeat(4) { sessions += fixture.holdExec(container) }
                val running = fixture.executors(container, ExecutorPhase.ACTIVE)
                assertEquals(5, running.size)
                val current = running.associate { it.id to fixture.employeeBinder(it.id) }
                assertEquals(retained, current)
                sessions.forEach { it.second.close() }
                sessions.forEach { fixture.awaitExit(it.first) }
                sessions.clear()
                fixture.awaitIdle(container, count = 4, active = 1)
                assertTrue(retained.values.all { it.isBinderAlive })
                println(
                    "STUB_REUSE round=$round executors=${current.size} idle=4 " +
                        "elapsed_ns=${SystemClock.elapsedRealtimeNanos() - started} " +
                        "pids=${running.map { it.pid }}",
                )
            }
            fixture.delete(container)
            assertTrue(retained.values.none { it.isBinderAlive })
        } finally {
            sessions.forEach { runCatching { it.second.close() }.onFailure {} }
            withContext(NonCancellable) { fixture.close() }
        }
    }

    @Test fun failedExecPreservesKernelAndAllowsRetry() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture(this)
        try {
            val container = fixture.start()
            fixture.rejectExec(container)
            fixture.exec(container)
            fixture.awaitIdle(container)
            assertEquals(SentryState.STATE_RUNNING, fixture.call { container.state().state })
        } finally {
            withContext(NonCancellable) { fixture.close() }
        }
    }

    @Test fun stoppedIdleExecutorIsReplacedWithoutStoppingItsSentry() = runBlocking(
        Dispatchers.IO,
    ) {
        val fixture = Fixture(this)
        try {
            val container = fixture.start()
            fixture.exec(container)
            fixture.awaitIdle(container)
            val idle = fixture.executors(container, ExecutorPhase.IDLE).single()
            val original = fixture.employeeBinder(idle.id)
            fixture.tree.stop(idle.id)
            assertFalse("Stop returned before original executor death", original.isBinderAlive)
            fixture.exec(container)
            fixture.awaitIdle(container)
            assertEquals(SentryState.STATE_RUNNING, fixture.call { container.state().state })
            assertTrue(fixture.tree.list().none { it.id == idle.id })
        } finally {
            withContext(NonCancellable) { fixture.close() }
        }
    }

    @Test fun failedInitReleasesChildrenAndAllowsANewContainer() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture(this)
        try {
            val container = fixture.start(run = false, command = listOf("/missing-init"))
            val failed = try {
                fixture.run(container)
                false
            } catch (e: CancellationException) {
                throw e
            } catch (_: Throwable) {
                true
            }
            assertTrue(failed)
            fixture.awaitStopped(container)
            assertTrue(fixture.tree.list().none { it.parent == container.employee })
            fixture.delete(container)
            val replacement = fixture.start()
            fixture.exec(replacement)
        } finally {
            withContext(NonCancellable) { fixture.close() }
        }
    }

    @Test fun reservationPressureRetiresOnlyIdleAndKeepsPoolUsable() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture(this)
        val sessions = mutableListOf<Pair<ExecSessionControl, ParcelFileDescriptor>>()
        try {
            val first = fixture.start()
            val owner = first.employee
            repeat(6) { sessions += fixture.holdExec(first) }
            sessions.forEach { it.second.close() }
            sessions.forEach { fixture.awaitExit(it.first) }
            sessions.clear()
            fixture.awaitIdle(first, count = 4, active = 1)
            val active = fixture.executors(first, ExecutorPhase.ACTIVE).single()
            val idle = fixture.executors(first, ExecutorPhase.IDLE)
            assertEquals(4, idle.size)
            val original = idle.associate { it.id to fixture.employeeBinder(it.id) }
            fixture.fillReservations(owner)

            val second = fixture.start(run = false)
            assertTrue(fixture.storeRecord(second.employee).component in idle.map { it.component })
            fixture.run(second)
            idle.forEach { assertNull(fixture.database.employees().get(it.id)) }
            assertTrue(original.values.none { it.isBinderAlive })
            assertEquals(
                listOf(active.id),
                fixture.executors(first, ExecutorPhase.ACTIVE).map { it.id },
            )
            val replacement = fixture.executors(second, ExecutorPhase.ACTIVE).single()
            assertTrue(replacement.id !in original)
            assertTrue(replacement.component != null)
            assertEquals(SentryState.STATE_RUNNING, fixture.call { first.state().state })
            fixture.call { first.pause() }
            fixture.call { first.resume() }

            fixture.delete(second)
            fixture.exec(first)
            fixture.awaitIdle(first)
            assertEquals(
                listOf(active.id),
                fixture.executors(first, ExecutorPhase.ACTIVE).map { it.id },
            )
        } finally {
            sessions.forEach { runCatching { it.second.close() }.onFailure {} }
            withContext(NonCancellable) { fixture.close() }
        }
    }

    @Test fun sharedCodeCacheSurvivesContainerDeletionAndPlatformClear() = runBlocking(
        Dispatchers.IO,
    ) {
        val fixture = Fixture(this)
        try {
            assertTrue(fixture.platformCache.deleteRecursively())
            val first = fixture.start()
            val original = awaitPublishedCache(fixture.platformCache)
            val second = fixture.start()
            fixture.exec(second)
            fixture.delete(first)
            assertTrue("Container deletion removed shared cache", original.isFile)
            assertTrue(fixture.platformCache.deleteRecursively())
            fixture.exec(second)
            assertEquals(SentryState.STATE_RUNNING, fixture.call { second.state().state })
            val replacement = fixture.start()
            awaitPublishedCache(fixture.platformCache)
            fixture.exec(replacement)
        } finally {
            withContext(NonCancellable) { fixture.close() }
        }
    }

    private suspend fun awaitPublishedCache(directory: File): File =
        TestFixtures.awaitUntil(timeout = 10.seconds) {
            directory.walk().firstOrNull { isPublished(it) }
        }

    private fun isPublished(file: File) = file.name.endsWith(".data") && file.length() > 0

    @Test fun hostOwnershipIsSharedAndSurvivesContainerDeletion() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val name = "shared-inode-${UUID.randomUUID()}"
        val file = File(app.filesDir, "upstream-rootfs-arm64/$name").apply { writeText("original") }
        val original = Os.stat(file.absolutePath)
        val ready = File(file.parentFile, "$name.ready")
        val fixture = Fixture(this)
        try {
            val second = fixture.start()
            val first = fixture.start(
                command = listOf(
                    "/bin/busybox",
                    "sh",
                    "-c",
                    "/bin/busybox chown 42:43 /$name && " +
                        "/bin/busybox touch /$name.ready && exec /bin/busybox sleep 300",
                ),
                capabilities = listOf("CAP_CHOWN"),
            )
            TestFixtures.awaitCondition(timeout = TEST_TIMEOUT) { ready.isFile }
            val check = arrayOf(
                "/bin/busybox",
                "sh",
                "-c",
                "test \"\$(/bin/busybox stat -c '%u:%g' /$name)\" = 42:43",
            )
            fixture.exec(second, check)
            fixture.delete(first)
            fixture.delete(second)
            assertTrue(fixture.tree.list().isEmpty())
            val later = fixture.start()
            fixture.exec(later, check)
            val current = Os.stat(file.absolutePath)
            assertEquals(original.st_ino, current.st_ino)
            assertEquals(original.st_uid, current.st_uid)
            assertEquals(original.st_gid, current.st_gid)
        } finally {
            withContext(NonCancellable) { fixture.close() }
            ready.delete()
            file.delete()
        }
    }

    private class Fixture(scope: CoroutineScope) {
        private val app = InstrumentationRegistry.getInstrumentation().targetContext
        val platformCache: File = app.codeCacheDir
        private val directory = TestFixtures.tempDir(app.cacheDir, "executor-pressure")
        private val factories = EmployeeFactoryRegistry.discover()
        private val context = TestFixtures.DatabaseContext(app, directory, isolateAppDirs = true)
        val database = SupervisorDatabase.open(context)
        private val store = database.employeeStore(factories)
        private val employees = EmployeeManager(context, store, scope)
        val tree = EmployeeTree(employees, database, scope, factories)
        private val containers = mutableListOf<GuestContainer>()
        private val reservations = mutableListOf<Pair<EmployeeId, String>>()

        suspend fun start(
            run: Boolean = true,
            command: List<String> = listOf("/bin/busybox", "sleep", "300"),
            capabilities: List<String> = emptyList(),
        ): GuestContainer {
            val root = File(app.filesDir, "upstream-rootfs-arm64")
            check(File(root, "bin/busybox").isFile) { "Prepare the upstream ARM64 rootfs first" }
            val spec = TestFixtures.ociSpec(
                root = root,
                args = command,
                env = listOf("TEST_TMPDIR=/tmp"),
                mounts = listOf(
                    OciSpec.Mount("/proc", "proc"),
                    OciSpec.Mount("/tmp", "tmpfs"),
                    OciSpec.Mount("/dev", "devtmpfs"),
                ),
                capabilities = capabilities,
            )
            val id = "pressure-" + UUID.randomUUID()
            val container = call { GuestContainer.create(tree, id, spec) }
            containers.add(container)
            if (run) run(container)
            return container
        }

        suspend fun run(container: GuestContainer) {
            call { container.startWithDevNull() }
            assertEquals(SentryState.STATE_RUNNING, call { container.state().state })
        }

        /** The container's executors in phase, by the Sentry's own report. */
        suspend fun executors(container: GuestContainer, phase: ExecutorPhase): List<EmployeeInfo> =
            call { TestFixtures.executorsByPhase(container, tree.list(), phase) }

        suspend fun storeRecord(id: EmployeeId) = requireNotNull(store.get(id))

        suspend fun employeeBinder(id: EmployeeId) = employees.reference(id).binder

        suspend fun rejectExec(container: GuestContainer) {
            val result = runCatching { call { container.execWithDevNull("/missing-exec") } }
            assertTrue(
                "Missing executable must return a business error",
                result.exceptionOrNull() is IllegalStateException,
            )
            assertEquals(SentryState.STATE_RUNNING, call { container.state().state })
        }

        /** Until init stopped, or the Sentry died, and no executor is left. */
        suspend fun awaitStopped(container: GuestContainer) {
            TestFixtures.awaitCondition(timeout = TEST_TIMEOUT) {
                val named = tree.find(container.id)
                val stopped = named?.endpoint == null ||
                    try {
                        call { container.state().state } == SentryState.STATE_STOPPED
                    } catch (_: DeadObjectException) {
                        true
                    }
                stopped && tree.list().none { it.parent == container.employee }
            }
        }

        suspend fun exec(
            container: GuestContainer,
            argv: Array<String> = arrayOf("/bin/busybox", "true"),
        ) {
            assertEquals(0, call { container.execAndWait(*argv, timeout = TEST_TIMEOUT) })
        }

        suspend fun holdExec(
            container: GuestContainer,
        ): Pair<ExecSessionControl, ParcelFileDescriptor> = call { container.holdCatExec() }

        suspend fun awaitExit(session: ExecSessionControl) {
            assertEquals(0, TestFixtures.awaitExit(session, TEST_TIMEOUT))
        }

        suspend fun awaitIdle(container: GuestContainer, count: Int = 1, active: Int? = null) {
            TestFixtures.awaitCondition(timeout = TEST_TIMEOUT) {
                val phases = call { ExecutorUsageSnapshot.parseFrom(container.executorUsage()) }
                    .executorsList
                    .map { it.phase }
                val activeReady = active?.let { expected ->
                    phases.size == count + expected &&
                        phases.count { it == ExecutorPhase.ACTIVE } == expected
                } ?: true
                val cleanupPending = phases.any {
                    it == ExecutorPhase.CLEANING || it == ExecutorPhase.RETIRING
                }
                phases.count { it == ExecutorPhase.IDLE } == count && activeReady && !cleanupPending
            }
        }

        suspend fun fillReservations(owner: EmployeeId) {
            val occupied = database.employees().all().mapNotNull { it.component }.toSet()
            database.transaction {
                for (index in 0 until EmployeeSlots.COUNT) {
                    val component = EmployeeSlots.componentName(index)
                    if (component in occupied) continue
                    val launch = TestFixtures.executorLaunch(NATIVE_THREADS)
                    store.reserve(launch, listOf(component), owner, null)
                    reservations.add(launch.id to component)
                }
            }
            assertEquals(EmployeeSlots.COUNT, database.employees().all().size)
        }

        suspend fun releaseReservations(count: Int) {
            database.transaction {
                repeat(count) {
                    val (id, component) = reservations.removeAt(0)
                    assertTrue(store.dead(id, component))
                    store.retire(id)
                }
            }
        }

        suspend fun delete(container: GuestContainer) {
            container.delete()
            containers.remove(container)
        }

        suspend fun <T> call(action: suspend () -> T): T = withTimeout(TEST_TIMEOUT) { action() }

        suspend fun close() {
            try {
                // Only test-created, unlaunched reservations are removed directly.
                releaseReservations(reservations.size)
                containers.toList().asReversed().forEach { delete(it) }
                assertTrue(database.employees().all().isEmpty())
            } finally {
                withContext(NonCancellable) { employees.close() }
                tree.close()
                directory.deleteRecursively()
            }
        }
    }

    private companion object {
        val TEST_TIMEOUT = 30.seconds
        const val NATIVE_THREADS = 2
    }
}
