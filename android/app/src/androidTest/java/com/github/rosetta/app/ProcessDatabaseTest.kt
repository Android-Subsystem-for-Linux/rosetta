package com.github.rosetta.app

import android.app.ActivityManager
import android.content.ComponentName
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.database.sqlite.SQLiteDatabase
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.arch.ISupervisor
import com.github.rosetta.arch.SupervisorDatabase
import com.github.rosetta.arch.SupervisorService
import com.github.rosetta.arch.WorkerStore
import com.github.rosetta.arch.parcel.ProcessState
import com.github.rosetta.arch.parcel.RoleKey
import com.github.rosetta.arch.parcel.WorkerDescription
import com.github.rosetta.arch.parcel.WorkerId
import com.github.rosetta.arch.parcel.WorkerLaunch
import com.github.rosetta.core.ExecutorRole
import com.github.rosetta.core.ISentryListener
import com.github.rosetta.core.SentryRole
import java.io.File
import java.util.UUID
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ProcessDatabaseTest {
    @Test
    fun birthSnapshotsAndUnifiedComponentOwnershipSurviveReopen() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "worker-db-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory)
        var database = SupervisorDatabase.open(context)
        val owner = WorkerId(UUID.randomUUID().toString())
        val executor = WorkerId(UUID.randomUUID().toString())
        val births = listOf(
            WorkerLaunch(
                owner,
                RoleKey("sentry"),
                SentryRole.Arguments("test", "{\"args\":[\"quote\\\"\",\"snowman\\u2603\"]}"),
            ),
            WorkerLaunch(executor, RoleKey("executor"), ExecutorRole.Arguments(2)),
        )
        try {
            var store = database.workerStore(context)
            val components = listOf("worker0", "worker1", "worker2")
            store.reserve(births[0], components, null, "test")
            store.reserve(births[1], components, owner, "child-test")
            assertEquals(births, store.all().map { it.launch })
            assertJsonEncoding(database, births)
            assertEquals(2, store.all().size)
            assertEquals(executor, store.named("child-test")?.id)
            assertTrue(
                runCatching {
                    store.reserve(
                        WorkerLaunch(
                            WorkerId(UUID.randomUUID().toString()),
                            RoleKey("executor"),
                            ExecutorRole.Arguments(2),
                        ),
                        components,
                        owner,
                        "child-test",
                    )
                }.exceptionOrNull() is WorkerStore.NameTaken,
            )

            val description = WorkerDescription(births[1], "birth", 1234, 10000)
            store.describe(description)
            val executorComponent = requireNotNull(store.get(executor)?.component)
            store.ready(executor, executorComponent)
            database.close()
            database = SupervisorDatabase.open(context)
            store = database.workerStore(context)
            assertEquals(births, store.all().map { it.launch })
            assertEquals(ProcessState.READY, store.get(executor)?.state)
            assertEquals("birth", store.get(executor)?.instanceToken)
            assertEquals(owner, store.get(executor)?.parent)
            assertEquals(owner, store.named("test")?.id)

            store.stopping(executor)
            assertTrue(store.dead(executor, executorComponent))
            store.retire(executor)
            val generic = WorkerLaunch(
                WorkerId(UUID.randomUUID().toString()),
                RoleKey("executor"),
                ExecutorRole.Arguments(2),
            )
            assertEquals("worker2", store.reserve(generic, listOf("worker2"), null, null))
            assertEquals(generic, store.get(generic.id)?.launch)
            assertNull(store.get(generic.id)?.parent)
        } finally {
            database.close()
            directory.deleteRecursively()
        }
    }

    private suspend fun assertJsonEncoding(
        database: SupervisorDatabase,
        births: List<WorkerLaunch>,
    ) {
        val sentry = Json.decodeFromString<SentryRole.Arguments>(
            requireNotNull(database.workers().get(births[0].id)).argumentsJson,
        )
        assertEquals(
            (births[0].arguments as SentryRole.Arguments).specJson,
            sentry.specJson,
        )
        val executor = Json.decodeFromString<ExecutorRole.Arguments>(
            requireNotNull(database.workers().get(births[1].id)).argumentsJson,
        )
        assertEquals(2, executor.nativeThreads)
    }

    @Test
    fun deviceBootRetiresWorkers() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "worker-boot-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory)
        val database = SupervisorDatabase.open(context)
        val owner = WorkerId(UUID.randomUUID().toString())
        try {
            assertEquals(false, database.enterDeviceBoot(10))
            database.workerStore(context).reserve(
                WorkerLaunch(owner, RoleKey("sentry"), SentryRole.Arguments("test", "{}")),
                listOf("worker0"),
                null,
                "test",
            )
            assertEquals(false, database.enterDeviceBoot(10))
            assertNotNull(database.workers().get(owner))
            assertEquals(true, database.enterDeviceBoot(11))
            assertTrue(database.workers().all().isEmpty())
            SQLiteDatabase.openDatabase(
                context.getDatabasePath("supervisor.db").path,
                null,
                SQLiteDatabase.OPEN_READONLY,
            ).use {
                it.rawQuery(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN " +
                        "('file_ownership','file_xattrs','file_links','file_operations'," +
                        "'file_operation_scopes','gofers')",
                    null,
                ).use { cursor ->
                    assertTrue(cursor.moveToFirst())
                    assertEquals(0, cursor.getInt(0))
                }
                it.rawQuery(
                    "SELECT name FROM sqlite_master WHERE type='table' AND name IN " +
                        "('systems','sandboxes','probes')",
                    null,
                ).use { cursor -> assertEquals(0, cursor.count) }
            }
        } finally {
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun preparedRootfsRunsWithDecorfsStorage() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        assertNoGoRuntime(Process.myPid())
        assertRootfsLocationDoesNotPrepareFiles(app)
        val root = RootfsManager.location(app)
        val program = File(root, "bin/busybox")
        check(program.isFile && program.canExecute()) {
            "Provide the rootfs fixture before running this test"
        }
        val original = program.readBytes()
        val hostname = File(root, "etc/hostname").exists()
        val motd = File(root, "etc/motd").exists()
        withSupervisor(app) { supervisor ->
            val supervisorPid = app.getSystemService(ActivityManager::class.java)
                .runningAppProcesses.single {
                    it.processName == app.packageName + ":supervisor"
                }.pid
            assertNoGoRuntime(supervisorPid)
            val id = "decorfs-rootfs-" + UUID.randomUUID()
            val container = GuestContainer.create(supervisor, id, decorFSRootSpec(root))
            try {
                val exit = CompletableDeferred<Int>()
                container.addListener(object : ISentryListener.Stub() {
                    override fun onExit(code: Int) {
                        exit.complete(code)
                    }
                })
                val stdio = mutableListOf<ParcelFileDescriptor>()
                try {
                    repeat(3) {
                        stdio +=
                            ParcelFileDescriptor.open(
                                File("/dev/null"),
                                ParcelFileDescriptor.MODE_READ_WRITE,
                            )
                    }
                    container.start(stdio.toTypedArray())
                } finally {
                    stdio.forEach { it.close() }
                }
                assertEquals(0, withTimeout(60.seconds) { exit.await() })
                assertNotNull(supervisor.find(id))
                assertOnlyContainerWorkers(supervisor)
                assertNoGoRuntime(Process.myPid())
                assertNoGoRuntime(supervisorPid)
            } finally {
                container.delete()
            }
        }
        assertTrue(original.contentEquals(program.readBytes()))
        assertEquals(hostname, File(root, "etc/hostname").exists())
        assertEquals(motd, File(root, "etc/motd").exists())
        assertDecorFSStorage(app)
    }

    private fun decorFSRootSpec(root: File): String = Json.encodeToString(
        OciSpec(
            "1.0.2",
            OciSpec.Root(root.absolutePath),
            OciSpec.Process("/", listOf("/bin/busybox", "true")),
        ),
    )

    private fun assertOnlyContainerWorkers(supervisor: ISupervisor) {
        val workers = supervisor.listWorkers()
        assertTrue(workers.isNotEmpty())
        val roles = setOf(
            RoleKey("sentry"),
            RoleKey("executor"),
            RoleKey("engine"),
            RoleKey("audio"),
        )
        assertTrue(workers.all { it.role in roles })
    }

    private fun assertRootfsLocationDoesNotPrepareFiles(app: Context) {
        val directory = File(app.filesDir, "decorfs-layout-" + UUID.randomUUID())
            .apply { mkdirs() }
        try {
            val location = RootfsManager.location(RootfsContext(app, directory))
            assertFalse(location.exists())
            assertFalse(File(directory, "databases/supervisor.db").exists())
            assertFalse(File(directory, "filesystem").exists())
        } finally {
            directory.deleteRecursively()
        }
    }

    private fun assertDecorFSStorage(app: Context) {
        val state = File(app.dataDir, "filesystem/state")
        assertTrue("Missing decorfs state at ${state.path}", state.isFile)
        SQLiteDatabase.openDatabase(
            app.getDatabasePath("supervisor.db").path,
            null,
            SQLiteDatabase.OPEN_READONLY,
        ).use { database ->
            database.rawQuery(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN " +
                    "('file_ownership','file_xattrs','file_links','file_operations'," +
                    "'file_operation_scopes','gofers')",
                null,
            ).use { cursor ->
                assertTrue(cursor.moveToFirst())
                assertEquals(0, cursor.getInt(0))
            }
        }
    }

    private suspend fun <T> withSupervisor(
        context: Context,
        action: suspend (ISupervisor) -> T,
    ): T {
        val ready = CompletableDeferred<ISupervisor>()
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                ready.complete(ISupervisor.Stub.asInterface(binder))
            }
            override fun onServiceDisconnected(name: ComponentName) = Unit
        }
        check(
            context.bindService(
                Intent(context, SupervisorService::class.java),
                connection,
                Context.BIND_AUTO_CREATE,
            ),
        )
        try {
            val supervisor = withTimeout(30.seconds) { ready.await() }
            supervisor.listWorkers()
            return action(supervisor)
        } finally {
            context.unbindService(connection)
        }
    }

    private fun assertNoGoRuntime(pid: Int) {
        val maps = File("/proc/$pid/maps").readText()
        assertFalse("Go runtime loaded into management/UI PID $pid", maps.contains("libgojni.so"))
    }

    private class RootfsContext(base: Context, private val directory: File) :
        ContextWrapper(base) {
        override fun getApplicationContext(): Context = this
        override fun getDataDir(): File = directory
        override fun getFilesDir(): File = File(directory, "files").apply { mkdirs() }
    }

    private class DatabaseContext(base: Context, private val directory: File) :
        ContextWrapper(base) {
        override fun getApplicationContext(): Context = this
        override fun getDatabasePath(name: String): File = File(directory, name)
    }
}
