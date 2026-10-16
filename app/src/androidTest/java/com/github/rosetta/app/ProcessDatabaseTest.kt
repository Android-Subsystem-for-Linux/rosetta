package com.github.rosetta.app

import android.app.ActivityManager
import android.content.ComponentName
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.database.sqlite.SQLiteConstraintException
import android.database.sqlite.SQLiteDatabase
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.workers.ExecutorRole
import com.github.rosetta.workers.GoferRole
import com.github.rosetta.workers.IContainerListener
import com.github.rosetta.workers.ISupervisor
import com.github.rosetta.workers.RosettaDatabase
import com.github.rosetta.workers.SentryRole
import com.github.rosetta.workers.SupervisorService
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.parcel.ProcessState
import com.github.rosetta.workers.parcel.RoleKey
import com.github.rosetta.workers.parcel.WorkerDescription
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerLaunch
import java.io.File
import java.util.UUID
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class ProcessDatabaseTest {
    @Test
    fun birthSnapshotsAndUnifiedComponentOwnershipSurviveReopen() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "worker-db-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory)
        var database = RosettaDatabase.open(context)
        val owner = WorkerId(UUID.randomUUID().toString())
        val gofer = WorkerId(UUID.randomUUID().toString())
        val executor = WorkerId(UUID.randomUUID().toString())
        val births = listOf(
            WorkerLaunch(
                owner,
                RoleKey("sentry"),
                SentryRole.Arguments("test", "{\"args\":[\"quote\\\"\",\"snowman\\u2603\"]}"),
            ),
            WorkerLaunch(gofer, RoleKey("gofer"), GoferRole.Arguments(owner)),
            WorkerLaunch(executor, RoleKey("executor"), ExecutorRole.Arguments(owner, 2)),
        )
        try {
            var store = database.workerStore()
            database.transaction {
                database.containers().insert(RosettaDatabase.ContainerRow("test", "{}"))
                births.forEach { store.reserve(it, listOf("worker0", "worker1", "worker2")) }
                database.sentries().insert(RosettaDatabase.SentryRow(owner, "test"))
                database.gofers().insert(RosettaDatabase.GoferRow(gofer, owner))
                database.executors().insert(RosettaDatabase.ExecutorRow(executor, owner))
            }
            assertEquals(births, store.all().map { it.launch })
            assertJsonEncoding(database, births)
            rejectSecondGofer(database, owner)
            assertEquals(3, store.all().size)

            val description = WorkerDescription(births[2], "birth", 1234, 10000)
            store.describe(description)
            store.ready(executor, "worker2")
            database.close()
            database = RosettaDatabase.open(context)
            store = database.workerStore()
            assertEquals(births, store.all().map { it.launch })
            assertEquals(ProcessState.READY, store.get(executor)?.state)
            assertEquals("birth", store.get(executor)?.instanceToken)
            assertEquals(owner, database.executors().get(executor)?.ownerSentryId)

            store.stopping(executor)
            assertTrue(store.dead(executor, "worker2"))
            store.retire(executor)
            val generic = WorkerLaunch(
                WorkerId(UUID.randomUUID().toString()),
                RoleKey("gofer"),
                GoferRole.Arguments(owner),
            )
            assertEquals("worker2", store.reserve(generic, listOf("worker2")))
            assertEquals(generic, store.get(generic.id)?.launch)
            assertNull(database.gofers().get(generic.id))
            assertNull(database.executors().get(generic.id))
        } finally {
            database.close()
            directory.deleteRecursively()
        }
    }

    private suspend fun assertJsonEncoding(database: RosettaDatabase, births: List<WorkerLaunch>) {
        val sentryJson =
            JSONObject(requireNotNull(database.workers().get(births[0].id)).argumentsJson)
        assertEquals(
            (births[0].arguments as SentryRole.Arguments).specJson,
            sentryJson.getString("specJson"),
        )
        val executorJson =
            JSONObject(requireNotNull(database.workers().get(births[2].id)).argumentsJson)
        assertEquals(2, executorJson.getInt("nativeThreads"))
        assertEquals(
            births[0].id.value,
            executorJson.getJSONObject("ownerSentryId").getString("value"),
        )
    }

    private suspend fun rejectSecondGofer(database: RosettaDatabase, owner: WorkerId) {
        try {
            database.transaction {
                val duplicate = WorkerLaunch(
                    WorkerId(UUID.randomUUID().toString()),
                    RoleKey("gofer"),
                    GoferRole.Arguments(owner),
                )
                database.workerStore().reserve(duplicate, listOf("worker3"))
                database.gofers().insert(RosettaDatabase.GoferRow(duplicate.id, owner))
            }
            fail("Second gofer unexpectedly accepted")
        } catch (_: SQLiteConstraintException) {
            // The public birth row must roll back with the conflicting gofer relationship.
        }
    }

    @Test
    fun deviceBootRetiresWorkersWithoutErasingBusinessData() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "worker-boot-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory)
        val database = RosettaDatabase.open(context)
        val owner = WorkerId(UUID.randomUUID().toString())
        try {
            assertEquals(false, database.enterDeviceBoot(10))
            database.transaction {
                database.containers().insert(RosettaDatabase.ContainerRow("test", "{}"))
                database.workerStore().reserve(
                    WorkerLaunch(owner, RoleKey("sentry"), SentryRole.Arguments("test", "{}")),
                    listOf("worker0"),
                )
                database.sentries().insert(RosettaDatabase.SentryRow(owner, "test"))
            }
            assertEquals(false, database.enterDeviceBoot(10))
            assertNotNull(database.workers().get(owner))
            assertEquals(true, database.enterDeviceBoot(11))
            assertTrue(database.workers().all().isEmpty())
            assertNull(database.sentries().get(owner))
            assertEquals(ContainerInfo.STATE_STOPPED, database.containers().get("test")?.status)
            assertEquals(-1, database.containers().get("test")?.exitCode)
            SQLiteDatabase.openDatabase(
                context.getDatabasePath("supervisor.db").path,
                null,
                SQLiteDatabase.OPEN_READONLY,
            ).use {
                it.rawQuery(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN " +
                        "('file_ownership','file_xattrs','file_links','file_operations','file_operation_scopes')",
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
    fun preparedRootfsRunsWithoutProgramInstallationAndLeavesNoPendingOperations() =
        runBlocking(Dispatchers.IO) {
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
                val id = "filebackend-rootfs-" + UUID.randomUUID()
                val spec = JSONObject()
                    .put("ociVersion", "1.0.2")
                    .put("root", JSONObject().put("path", root.absolutePath))
                    .put(
                        "process",
                        JSONObject().put("cwd", "/")
                            .put("args", JSONArray(listOf("/bin/busybox", "true"))),
                    )
                val container = supervisor.createContainer(ContainerParams(id, spec.toString()))
                val database = RosettaDatabase.open(app)
                try {
                    val exit = CompletableDeferred<Int>()
                    container.addListener(object : IContainerListener.Stub() {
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
                    assertNotNull(database.containers().get(id))
                    assertNoGoRuntime(Process.myPid())
                    assertNoGoRuntime(supervisorPid)
                } finally {
                    database.close()
                    container.delete()
                }
            }
            assertTrue(original.contentEquals(program.readBytes()))
            assertEquals(hostname, File(root, "etc/hostname").exists())
            assertEquals(motd, File(root, "etc/motd").exists())
            assertFileBackendDatabases(app)
        }

    private fun assertRootfsLocationDoesNotPrepareFiles(app: Context) {
        val directory = File(app.filesDir, "filebackend-layout-" + UUID.randomUUID())
            .apply { mkdirs() }
        try {
            val location = RootfsManager.location(RootfsContext(app, directory))
            assertFalse(location.exists())
            assertFalse(File(directory, "databases/supervisor.db").exists())
            assertFalse(File(directory, "databases/filesystem.db").exists())
        } finally {
            directory.deleteRecursively()
        }
    }

    private fun assertFileBackendDatabases(app: Context) {
        SQLiteDatabase.openDatabase(
            app.getDatabasePath("filesystem.db").path,
            null,
            SQLiteDatabase.OPEN_READONLY,
        ).use { database ->
            database.rawQuery(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN " +
                    "('file_ownership','file_xattrs','file_links','file_operations','file_operation_scopes')",
                null,
            ).use { cursor ->
                assertTrue(cursor.moveToFirst())
                assertEquals(5, cursor.getInt(0))
            }
            database.rawQuery(
                "SELECT (SELECT COUNT(*) FROM file_operations) + (SELECT COUNT(*) FROM file_operation_scopes)",
                null,
            ).use { cursor ->
                assertTrue(cursor.moveToFirst())
                assertEquals(0, cursor.getInt(0))
            }
        }
        SQLiteDatabase.openDatabase(
            app.getDatabasePath("supervisor.db").path,
            null,
            SQLiteDatabase.OPEN_READONLY,
        ).use { database ->
            database.rawQuery(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN " +
                    "('file_ownership','file_xattrs','file_links','file_operations','file_operation_scopes')",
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
            supervisor.listContainers()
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
