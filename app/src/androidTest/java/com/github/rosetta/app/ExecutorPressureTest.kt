package com.github.rosetta.app

import android.content.Context
import android.content.ContextWrapper
import android.os.DeadObjectException
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.system.Os
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.proto.hosted.ExecOverrides
import com.github.rosetta.proto.hosted.ExecRequest
import com.github.rosetta.proto.hosted.ExecutorPhase
import com.github.rosetta.proto.hosted.ExecutorUsageSnapshot
import com.github.rosetta.sys.core.ExecutorRole
import com.github.rosetta.sys.core.IExecSession
import com.github.rosetta.sys.core.IExecSessionListener
import com.github.rosetta.sys.core.ISentry
import com.github.rosetta.sys.core.SentryRole
import com.github.rosetta.sys.core.parcel.Envelope
import com.github.rosetta.sys.core.parcel.SentryState
import com.github.rosetta.worker.RoleFactoryRegistry
import com.github.rosetta.worker.SupervisorDatabase
import com.github.rosetta.worker.WorkerManager
import com.github.rosetta.worker.WorkerServiceGroup
import com.github.rosetta.worker.WorkerTree
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerInfo
import com.github.rosetta.worker.parcel.WorkerLaunch
import com.github.rosetta.worker.parcel.WorkerRequest
import java.io.File
import java.util.UUID
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Full reservation pressure with actual active/idle executors, not 512 live processes. */
class ExecutorPressureTest {
    @Test fun idlePoolRetainsPeakAndReusesEveryOriginalWorker() = runBlocking(
        Dispatchers.IO,
    ) {
        val fixture = Fixture(this)
        val sessions = mutableListOf<Pair<IExecSession, ParcelFileDescriptor>>()
        try {
            val container = fixture.start()
            // Peak = 7 (1 init + 6 execs) -> adaptive idleTarget = ceil(7/2) = 4 (maxIdleExecutors).
            repeat(6) { sessions += fixture.holdExec(container) }
            val peakRunning = fixture.executors(container, ExecutorPhase.ACTIVE)
            assertEquals(7, peakRunning.size)
            val peakBinders = peakRunning.associate { it.id to fixture.workerBinder(it.id) }
            sessions.forEach { it.second.close() }
            sessions.forEach { fixture.awaitExit(it.first) }
            sessions.clear()
            fixture.awaitIdle(container, count = 4, active = 1)
            val initWorker = fixture.executors(container, ExecutorPhase.ACTIVE).single()
            val retainedIdle = fixture.executors(container, ExecutorPhase.IDLE)
            assertEquals(4, retainedIdle.size)
            val retained = (listOf(initWorker) + retainedIdle)
                .associate { it.id to fixture.workerBinder(it.id) }
            assertTrue(retained.values.all { it.isBinderAlive })
            assertTrue(
                peakBinders.filterKeys { it !in retained }.values.none { it.isBinderAlive },
            )

            repeat(2) { round ->
                val started = SystemClock.elapsedRealtimeNanos()
                repeat(4) { sessions += fixture.holdExec(container) }
                val running = fixture.executors(container, ExecutorPhase.ACTIVE)
                assertEquals(5, running.size)
                val current = running.associate { it.id to fixture.workerBinder(it.id) }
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
            fixture.close()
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
            fixture.close()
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
            val original = fixture.workerBinder(idle.id)
            fixture.tree.stop(idle.id)
            assertFalse("Stop returned before original executor death", original.isBinderAlive)
            fixture.exec(container)
            fixture.awaitIdle(container)
            assertEquals(SentryState.STATE_RUNNING, fixture.call { container.state().state })
            assertTrue(fixture.tree.list().none { it.id == idle.id })
        } finally {
            fixture.close()
        }
    }

    @Test fun failedInitReleasesChildrenAndAllowsANewContainer() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture(this)
        try {
            val container = fixture.start(run = false, command = listOf("/missing-init"))
            assertTrue(runCatching { fixture.run(container) }.isFailure)
            fixture.awaitStopped(container)
            assertTrue(fixture.tree.list().none { it.parent == container.worker })
            fixture.delete(container)
            val replacement = fixture.start()
            fixture.exec(replacement)
        } finally {
            fixture.close()
        }
    }

    @Test fun reservationPressureRetiresOnlyIdleAndKeepsPoolUsable() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture(this)
        val sessions = mutableListOf<Pair<IExecSession, ParcelFileDescriptor>>()
        try {
            val first = fixture.start()
            val owner = first.worker
            repeat(6) { sessions += fixture.holdExec(first) }
            sessions.forEach { it.second.close() }
            sessions.forEach { fixture.awaitExit(it.first) }
            sessions.clear()
            fixture.awaitIdle(first, count = 4, active = 1)
            val active = fixture.executors(first, ExecutorPhase.ACTIVE).single()
            val idle = fixture.executors(first, ExecutorPhase.IDLE)
            assertEquals(4, idle.size)
            val original = idle.associate { it.id to fixture.workerBinder(it.id) }
            fixture.fillReservations(owner)

            val second = fixture.start(run = false)
            assertTrue(fixture.storeRecord(second.worker).component in idle.map { it.component })
            fixture.run(second)
            idle.forEach { assertNull(fixture.database.workers().get(it.id)) }
            assertTrue(original.values.none { it.isBinderAlive })
            assertEquals(
                listOf(active.id),
                fixture.executors(first, ExecutorPhase.ACTIVE).map { it.id },
            )
            val replacement = fixture.executors(second, ExecutorPhase.ACTIVE).single()
            assertTrue(replacement.id !in original)
            assertTrue(replacement.component != null)
            assertEquals(SentryState.STATE_RUNNING, fixture.call { first.state().state })
            fixture.call { AsyncReply.await(first) { pause(it) } }
            fixture.call { AsyncReply.await(first) { resume(it) } }

            fixture.delete(second)
            fixture.exec(first)
            fixture.awaitIdle(first)
            assertEquals(
                listOf(active.id),
                fixture.executors(first, ExecutorPhase.ACTIVE).map { it.id },
            )
        } finally {
            sessions.forEach { runCatching { it.second.close() }.onFailure {} }
            fixture.close()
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
            fixture.close()
        }
    }

    private suspend fun awaitPublishedCache(directory: File): File = withTimeout(10.seconds) {
        var published: File? = null
        while (published == null) {
            published = directory.walk().firstOrNull { isPublished(it) }
            if (published == null) delay(20.milliseconds)
        }
        published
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
            withTimeout(TEST_TIMEOUT) {
                while (!ready.isFile) delay(POLL_INTERVAL)
            }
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
            fixture.close()
            ready.delete()
            file.delete()
        }
    }

    private class Fixture(scope: CoroutineScope) {
        private val app = InstrumentationRegistry.getInstrumentation().targetContext
        val platformCache = app.codeCacheDir
        private val directory = File(app.cacheDir, "executor-pressure-" + UUID.randomUUID()).apply {
            mkdirs()
        }
        private val roles = RoleFactoryRegistry.discover(app)
        private val context = DatabaseContext(app, directory)
        val database = SupervisorDatabase.open(context)
        private val store = database.workerStore(roles)
        private val workers = WorkerManager(context, store, scope, roles)
        val tree = WorkerTree(context, workers, database, scope, roles)
        private val containers = mutableListOf<Container>()

        /** A test container: a named top-level Sentry of this fixture's tree. */
        class Container(val id: String, val worker: WorkerId, sentry: ISentry) : ISentry by sentry

        private val reservations = mutableListOf<Pair<WorkerId, String>>()

        suspend fun start(
            run: Boolean = true,
            command: List<String> = listOf("/bin/busybox", "sleep", "300"),
            capabilities: List<String> = emptyList(),
        ): Container {
            val root = File(app.filesDir, "upstream-rootfs-arm64")
            check(File(root, "bin/busybox").isFile) { "Prepare the upstream ARM64 rootfs first" }
            val spec = OciSpec(
                ociVersion = "1.0.2",
                root = OciSpec.Root(root.absolutePath),
                process = OciSpec.Process(
                    cwd = "/",
                    args = command,
                    env = listOf("TEST_TMPDIR=/tmp"),
                    capabilities = if (capabilities.isEmpty()) {
                        null
                    } else {
                        OciSpec.Capabilities(
                            bounding = capabilities,
                            effective = capabilities,
                            permitted = capabilities,
                        )
                    },
                ),
                mounts = listOf(
                    OciSpec.Mount("/proc", "proc"),
                    OciSpec.Mount("/tmp", "tmpfs"),
                    OciSpec.Mount("/dev", "devtmpfs"),
                ),
            )
            val id = "pressure-" + UUID.randomUUID()
            val arguments = SentryRole.Arguments(id, Json.encodeToString(spec))
            val spawned = tree.spawn(WorkerRequest(SENTRY, arguments, id), null)
            val container = Container(id, spawned.id, ISentry.Stub.asInterface(spawned.endpoint))
            containers.add(container)
            call { AsyncReply.await(container) { initialize(it) } }
            if (run) run(container)
            return container
        }

        suspend fun run(container: Container) {
            call {
                ParcelFileDescriptor.open(File("/dev/null"), ParcelFileDescriptor.MODE_READ_WRITE)
                    .use { fd -> AsyncReply.await(container) { start(arrayOf(fd, fd, fd), it) } }
            }
            assertEquals(SentryState.STATE_RUNNING, call { container.state().state })
        }

        /** The container's executors in phase, by the Sentry's own report. */
        suspend fun executors(container: Container, phase: ExecutorPhase): List<WorkerInfo> {
            val phases = call { container.executorUsage() }
                .parse(ExecutorUsageSnapshot.parser()).executorsList
                .associate { it.workerId to it.phase }
            return tree.list().filter {
                it.parent == container.worker && phases[it.id.value] == phase
            }
        }

        suspend fun storeRecord(id: WorkerId) = requireNotNull(store.get(id))

        suspend fun workerBinder(id: WorkerId) = workers.reference(id).binder

        suspend fun rejectExec(container: Container) {
            val result = runCatching {
                call {
                    val request = execRequest("/missing-exec")
                    ParcelFileDescriptor.open(
                        File("/dev/null"),
                        ParcelFileDescriptor.MODE_READ_WRITE,
                    )
                        .use { fd ->
                            AsyncReply.await(container, IExecSession.Stub::asInterface) {
                                exec(container.id, request, arrayOf(fd, fd, fd), it)
                            }
                        }
                }
            }
            assertTrue(
                "Missing executable must return a business error",
                result.exceptionOrNull() is IllegalStateException,
            )
            assertEquals(SentryState.STATE_RUNNING, call { container.state().state })
        }

        /** Until init stopped, or the Sentry died, and no executor is left. */
        suspend fun awaitStopped(container: Container) {
            withTimeout(30.seconds) {
                while (true) {
                    val named = tree.find(container.id)
                    val stopped = named?.endpoint == null ||
                        try {
                            call { container.state().state } == SentryState.STATE_STOPPED
                        } catch (_: DeadObjectException) {
                            true
                        }
                    if (stopped && tree.list().none { it.parent == container.worker }) break
                    delay(20.milliseconds)
                }
            }
        }

        suspend fun exec(
            container: Container,
            argv: Array<String> = arrayOf("/bin/busybox", "true"),
        ) {
            val session = call {
                ParcelFileDescriptor.open(File("/dev/null"), ParcelFileDescriptor.MODE_READ_WRITE)
                    .use { fd ->
                        AsyncReply.await(container, IExecSession.Stub::asInterface) {
                            exec(container.id, execRequest(*argv), arrayOf(fd, fd, fd), it)
                        }
                    }
            }
            awaitExit(session)
        }

        suspend fun holdExec(container: Container): Pair<IExecSession, ParcelFileDescriptor> {
            val pipe = ParcelFileDescriptor.createPipe()
            try {
                val session = call {
                    pipe[0].use { input ->
                        ParcelFileDescriptor.open(
                            File("/dev/null"),
                            ParcelFileDescriptor.MODE_READ_WRITE,
                        )
                            .use { output ->
                                AsyncReply.await(container, IExecSession.Stub::asInterface) {
                                    exec(
                                        container.id,
                                        execRequest("/bin/busybox", "cat"),
                                        arrayOf(input, output, output),
                                        it,
                                    )
                                }
                            }
                    }
                }
                return session to pipe[1]
            } catch (failure: Exception) {
                pipe.forEach { runCatching { it.close() }.onFailure {} }
                throw failure
            }
        }

        private fun execRequest(vararg argv: String) = Envelope.of(
            ExecRequest.newBuilder()
                .setOverrides(ExecOverrides.newBuilder().addAllArgv(argv.asList()))
                .build(),
        )

        suspend fun awaitExit(session: IExecSession) {
            val exited = CompletableDeferred<Int>()
            call {
                session.addListener(object : IExecSessionListener.Stub() {
                    override fun onExit(code: Int) {
                        exited.complete(code)
                    }
                })
            }
            assertEquals(0, withTimeout(TEST_TIMEOUT) { exited.await() })
        }

        suspend fun awaitIdle(container: Container, count: Int = 1, active: Int? = null) =
            withTimeout(TEST_TIMEOUT) {
                while (true) {
                    val phases = call { container.executorUsage() }
                        .parse(ExecutorUsageSnapshot.parser()).executorsList
                        .map { it.phase }
                    val activeReady = active?.let { expected ->
                        phases.size == count + expected &&
                            phases.count { it == ExecutorPhase.ACTIVE } == expected
                    } ?: true
                    val cleanupPending = phases.any {
                        it == ExecutorPhase.CLEANING || it == ExecutorPhase.RETIRING
                    }
                    if (phases.count { it == ExecutorPhase.IDLE } == count &&
                        activeReady && !cleanupPending
                    ) {
                        return@withTimeout
                    }
                    delay(POLL_INTERVAL)
                }
            }

        suspend fun fillReservations(owner: WorkerId) {
            val occupied = database.workers().all().mapNotNull { it.component }.toSet()
            database.transaction {
                for (index in 0 until WorkerServiceGroup.Count) {
                    val component = WorkerServiceGroup.of(index).name
                    if (component in occupied) continue
                    val id = WorkerId(UUID.randomUUID().toString())
                    store.reserve(
                        WorkerLaunch(
                            id,
                            RoleKey("executor"),
                            ExecutorRole.Arguments(NATIVE_THREADS),
                        ),
                        listOf(component),
                        owner,
                        null,
                    )
                    reservations.add(id to component)
                }
            }
            assertEquals(WorkerServiceGroup.Count, database.workers().all().size)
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

        suspend fun delete(container: Container) {
            tree.stop(container.worker)
            containers.remove(container)
        }

        suspend fun <T> call(action: suspend () -> T): T = withTimeout(TEST_TIMEOUT) { action() }

        suspend fun close() {
            try {
                // Only test-created, unlaunched reservations are removed directly.
                releaseReservations(reservations.size)
                containers.toList().asReversed().forEach { delete(it) }
                assertTrue(database.workers().all().isEmpty())
            } finally {
                workers.close()
                tree.close()
                directory.deleteRecursively()
            }
        }
    }

    private class DatabaseContext(base: Context, private val directory: File) :
        ContextWrapper(base) {
        override fun getApplicationContext(): Context = this

        override fun getDataDir(): File = directory

        override fun getCacheDir(): File = File(directory, "cache").apply { mkdirs() }

        override fun getDatabasePath(name: String): File = File(directory, "databases").apply {
            mkdirs()
        }.resolve(name)
    }

    private companion object {
        val TEST_TIMEOUT = 30.seconds
        val POLL_INTERVAL = 20.milliseconds
        const val NATIVE_THREADS = 2
        val SENTRY = SentryRole.Factory().key
    }
}
