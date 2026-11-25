package com.github.rosetta.app

import android.content.Context
import android.content.ContextWrapper
import android.database.sqlite.SQLiteDatabase
import android.database.sqlite.SQLiteException
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.system.Os
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.core.ExecutorRole
import com.github.rosetta.core.IContainer
import com.github.rosetta.core.IExecSession
import com.github.rosetta.core.IExecSessionListener
import com.github.rosetta.core.SupervisorCoordinator
import com.github.rosetta.core.SupervisorDatabase
import com.github.rosetta.core.WorkerManager
import com.github.rosetta.core.WorkerServiceGroup
import com.github.rosetta.core.parcel.ContainerInfo
import com.github.rosetta.core.parcel.ContainerParams
import com.github.rosetta.core.parcel.Envelope
import com.github.rosetta.core.parcel.ExecutorUsage
import com.github.rosetta.core.parcel.RoleKey
import com.github.rosetta.core.parcel.WorkerId
import com.github.rosetta.core.parcel.WorkerLaunch
import com.github.rosetta.proto.hosted.ExecOverrides
import com.github.rosetta.proto.hosted.ExecRequest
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
            val owner = requireNotNull(fixture.call { container.state().info.sentryId })
            var original = emptyMap<WorkerId, IBinder>()
            repeat(3) { round ->
                val started = SystemClock.elapsedRealtimeNanos()
                repeat(6) { sessions += fixture.holdExec(container) }
                val running = fixture.coordinator.listWorkers().filter {
                    it.ownerSentryId == owner && it.usage == ExecutorUsage.ACTIVE
                }
                assertEquals(7, running.size)
                val current = running.associate { it.id to fixture.workerBinder(it.id) }
                if (round == 0) original = current else assertEquals(original, current)
                sessions.forEach { it.second.close() }
                sessions.forEach { fixture.awaitExit(it.first) }
                sessions.clear()
                fixture.awaitIdle(owner, count = 6, active = 1)
                assertTrue(original.values.all { it.isBinderAlive })
                println(
                    "STUB_REUSE round=$round executors=${current.size} idle=6 " +
                        "elapsed_ns=${SystemClock.elapsedRealtimeNanos() - started} " +
                        "pids=${running.map { it.pid }}",
                )
            }
            fixture.delete(container)
            assertTrue(original.values.none { it.isBinderAlive })
        } finally {
            sessions.forEach { runCatching { it.second.close() } }
            fixture.close()
        }
    }

    @Test fun failedExecPreservesKernelAndAllowsRetry() = runBlocking(Dispatchers.IO) {
        val fixture = Fixture(this)
        try {
            val container = fixture.start()
            val owner = requireNotNull(fixture.call { container.state().info.sentryId })
            fixture.rejectExec(container)
            fixture.exec(container)
            fixture.awaitIdle(owner)
            assertEquals(ContainerInfo.STATE_RUNNING, fixture.call { container.state().info.state })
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
            val owner = requireNotNull(fixture.call { container.state().info.sentryId })
            fixture.exec(container)
            fixture.awaitIdle(owner)
            val idle = fixture.coordinator.listWorkers().single {
                it.ownerSentryId == owner && it.usage == ExecutorUsage.IDLE
            }
            val original = fixture.workerBinder(idle.id)
            fixture.coordinator.stopWorker(idle.id)
            assertFalse("Stop returned before original executor death", original.isBinderAlive)
            fixture.exec(container)
            fixture.awaitIdle(owner)
            assertEquals(owner, fixture.call { container.state().info.sentryId })
            assertEquals(ContainerInfo.STATE_RUNNING, fixture.call { container.state().info.state })
            assertTrue(fixture.coordinator.listWorkers().none { it.id == idle.id })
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
            assertTrue(fixture.coordinator.listWorkers().isEmpty())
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
            val owner = requireNotNull(fixture.call { first.state().info.sentryId })
            repeat(6) { sessions += fixture.holdExec(first) }
            sessions.forEach { it.second.close() }
            sessions.forEach { fixture.awaitExit(it.first) }
            sessions.clear()
            fixture.awaitIdle(owner, count = 6, active = 1)
            val before = fixture.coordinator.listWorkers().filter { it.ownerSentryId == owner }
            val active = before.single { it.usage == ExecutorUsage.ACTIVE }
            val idle = before.filter { it.usage == ExecutorUsage.IDLE }
            assertEquals(6, idle.size)
            val original = idle.associate { it.id to fixture.workerBinder(it.id) }
            fixture.fillReservations(owner)

            val second = fixture.start(run = false)
            val secondOwner = requireNotNull(fixture.call { second.state().info.sentryId })
            assertTrue(fixture.storeRecord(secondOwner).component in idle.map { it.component })
            fixture.run(second)
            val after = fixture.coordinator.listWorkers()
            idle.forEach { assertNull(fixture.database.workers().get(it.id)) }
            assertTrue(original.values.none { it.isBinderAlive })
            assertEquals(ExecutorUsage.ACTIVE, after.single { it.id == active.id }.usage)
            val replacement = after.single {
                it.ownerSentryId == secondOwner && it.usage == ExecutorUsage.ACTIVE
            }
            assertTrue(replacement.id !in original)
            assertTrue(replacement.component != null)
            assertEquals(ContainerInfo.STATE_RUNNING, fixture.call { first.state().info.state })
            fixture.call { first.pause() }
            fixture.call { first.resume() }

            fixture.delete(second)
            fixture.exec(first)
            fixture.awaitIdle(owner)
            assertEquals(
                ExecutorUsage.ACTIVE,
                fixture.coordinator.listWorkers().single { it.id == active.id }.usage,
            )
        } finally {
            sessions.forEach { runCatching { it.second.close() } }
            fixture.close()
        }
    }

    @Test fun sharedCodeCacheSurvivesContainerDeletionAndPlatformClear() = runBlocking(
        Dispatchers.IO,
    ) {
        val fixture = Fixture(this)
        try {
            fixture.clearPersistentCache()
            assertTrue(fixture.platformCache.deleteRecursively())
            val first = fixture.start()
            val original = awaitPublishedCache(fixture.cacheDatabase)
            val second = fixture.start()
            fixture.exec(second)
            fixture.delete(first)
            assertTrue("Container deletion removed shared cache", original.isFile)
            assertTrue(fixture.platformCache.deleteRecursively())
            fixture.exec(second)
            assertEquals(ContainerInfo.STATE_RUNNING, fixture.call { second.state().info.state })
            val replacement = fixture.start()
            awaitPublishedCache(fixture.cacheDatabase)
            fixture.exec(replacement)
        } finally {
            fixture.close()
        }
    }

    private suspend fun awaitPublishedCache(file: File): File = withTimeout(10.seconds) {
        while (!hasPublishedPackage(file)) delay(20.milliseconds)
        file
    }

    private fun hasPublishedPackage(file: File): Boolean {
        if (!file.isFile) return false
        return try {
            SQLiteDatabase.openDatabase(
                file.path,
                null,
                SQLiteDatabase.OPEN_READONLY,
            ).use { database ->
                database.rawQuery(
                    "SELECT 1 FROM packages WHERE length(payload) > 0 LIMIT 1",
                    null,
                ).use {
                    it.moveToFirst()
                }
            }
        } catch (_: SQLiteException) {
            // The first writer may still be creating the Room schema.
            false
        }
    }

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
            assertTrue(fixture.coordinator.listWorkers().isEmpty())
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
        val cacheDatabase = app.getDatabasePath("cache.db")
        val platformCache = app.codeCacheDir
        private val directory = File(app.cacheDir, "executor-pressure-" + UUID.randomUUID()).apply {
            mkdirs()
        }
        private val context = DatabaseContext(app, directory)
        val database = SupervisorDatabase.open(context)
        private val store = database.workerStore(context)
        private val workers = WorkerManager(context, store, scope)
        val coordinator = SupervisorCoordinator(context, workers, database, scope)
        private val containers = mutableListOf<IContainer>()
        private val reservations = mutableListOf<Pair<WorkerId, String>>()

        fun clearPersistentCache() {
            listOf(
                cacheDatabase,
                File(cacheDatabase.path + "-wal"),
                File(cacheDatabase.path + "-shm"),
            ).forEach { it.deleteRecursively() }
            check(!cacheDatabase.exists())
        }

        suspend fun start(
            run: Boolean = true,
            command: List<String> = listOf("/bin/busybox", "sleep", "300"),
            capabilities: List<String> = emptyList(),
        ): IContainer {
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
            val container = coordinator.createContainer(
                ContainerParams("pressure-" + UUID.randomUUID(), Json.encodeToString(spec)),
            )
            containers.add(container)
            if (run) run(container)
            return container
        }

        suspend fun run(container: IContainer) {
            call {
                ParcelFileDescriptor.open(File("/dev/null"), ParcelFileDescriptor.MODE_READ_WRITE)
                    .use { fd -> container.start(arrayOf(fd, fd, fd)) }
            }
            assertEquals(ContainerInfo.STATE_RUNNING, call { container.state().info.state })
        }

        suspend fun storeRecord(id: WorkerId) = requireNotNull(store.get(id))

        suspend fun workerBinder(id: WorkerId) = workers.reference(id).binder

        suspend fun rejectExec(container: IContainer) {
            val result = runCatching {
                call {
                    val request = execRequest("/missing-exec")
                    ParcelFileDescriptor.open(
                        File("/dev/null"),
                        ParcelFileDescriptor.MODE_READ_WRITE,
                    )
                        .use { fd -> container.exec(request, arrayOf(fd, fd, fd)) }
                }
            }
            assertTrue(
                "Missing executable must return a business error",
                result.exceptionOrNull() is IllegalStateException,
            )
            assertEquals(ContainerInfo.STATE_RUNNING, call { container.state().info.state })
        }

        suspend fun awaitStopped(container: IContainer) {
            withTimeout(30.seconds) {
                while (call { container.state().info.state } != ContainerInfo.STATE_STOPPED ||
                    coordinator.listWorkers().isNotEmpty()
                ) {
                    delay(20.milliseconds)
                }
            }
        }

        suspend fun exec(
            container: IContainer,
            argv: Array<String> = arrayOf("/bin/busybox", "true"),
        ) {
            val session = call {
                ParcelFileDescriptor.open(File("/dev/null"), ParcelFileDescriptor.MODE_READ_WRITE)
                    .use { fd ->
                        container.exec(execRequest(*argv), arrayOf(fd, fd, fd))
                    }
            }
            awaitExit(session)
        }

        suspend fun holdExec(container: IContainer): Pair<IExecSession, ParcelFileDescriptor> {
            val pipe = ParcelFileDescriptor.createPipe()
            try {
                val session = call {
                    pipe[0].use { input ->
                        ParcelFileDescriptor.open(
                            File("/dev/null"),
                            ParcelFileDescriptor.MODE_READ_WRITE,
                        )
                            .use { output ->
                                container.exec(
                                    execRequest("/bin/busybox", "cat"),
                                    arrayOf(input, output, output),
                                )
                            }
                    }
                }
                return session to pipe[1]
            } catch (failure: Exception) {
                pipe.forEach { runCatching { it.close() } }
                throw failure
            }
        }

        private fun execRequest(vararg argv: String) = Envelope(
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

        suspend fun awaitIdle(owner: WorkerId, count: Int = 1, active: Int? = null) = withTimeout(
            TEST_TIMEOUT,
        ) {
            while (true) {
                val executors = coordinator.listWorkers().filter {
                    it.ownerSentryId == owner && it.role == RoleKey("executor")
                }
                val activeReady = active?.let { expected ->
                    executors.size == count + expected &&
                        executors.count { it.usage == ExecutorUsage.ACTIVE } == expected
                } ?: true
                val cleanupPending = executors.any {
                    it.usage == ExecutorUsage.CLEANING || it.usage == ExecutorUsage.RETIRING
                }
                if (executors.count { it.usage == ExecutorUsage.IDLE } == count &&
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
                            ExecutorRole.Arguments(owner, NATIVE_THREADS),
                        ),
                        listOf(component),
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

        suspend fun delete(container: IContainer) {
            call { container.delete() }
            containers.remove(container)
        }

        suspend fun <T> call(action: () -> T): T {
            val completion = CompletableDeferred<T>()
            Thread {
                try {
                    completion.complete(action())
                } catch (failure: Exception) {
                    completion.completeExceptionally(failure)
                }
            }.start()
            return withTimeout(TEST_TIMEOUT) { completion.await() }
        }

        suspend fun close() {
            try {
                // Only test-created, unlaunched reservations are removed directly.
                releaseReservations(reservations.size)
                containers.toList().asReversed().forEach { delete(it) }
                assertTrue(database.workers().all().isEmpty())
            } finally {
                workers.close()
                coordinator.close()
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
    }
}
