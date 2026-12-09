package com.github.rosetta.app

import android.app.ActivityManager
import android.content.ComponentName
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.sys.core.ExecutorRole
import com.github.rosetta.sys.core.ISentryListener
import com.github.rosetta.sys.core.SentryRole
import com.github.rosetta.worker.ISupervisor
import com.github.rosetta.worker.RoleFactoryRegistry
import com.github.rosetta.worker.SupervisorDatabase
import com.github.rosetta.worker.SupervisorService
import com.github.rosetta.worker.WorkerStore
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.ProcessState
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.WorkerDescription
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerLaunch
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
        val roles = RoleFactoryRegistry.discover(app)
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
            var store = database.workerStore(roles)
            val components = listOf("worker0", "worker1", "worker2")
            store.reserve(births[0], components, null, "test")
            store.reserve(births[1], components, owner, "child-test")
            assertEquals(births, store.all().map { it.launch })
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
            store = database.workerStore(roles)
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

    @Test
    fun deviceBootRetiresWorkers() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "worker-boot-" + UUID.randomUUID()).apply { mkdirs() }
        val roles = RoleFactoryRegistry.discover(app)
        val context = DatabaseContext(app, directory)
        val database = SupervisorDatabase.open(context)
        val owner = WorkerId(UUID.randomUUID().toString())
        try {
            assertEquals(false, database.enterDeviceBoot(10))
            database.workerStore(roles).reserve(
                WorkerLaunch(owner, RoleKey("sentry"), SentryRole.Arguments("test", "{}")),
                listOf("worker0"),
                null,
                "test",
            )
            assertEquals(false, database.enterDeviceBoot(10))
            assertNotNull(database.workers().get(owner))
            assertEquals(true, database.enterDeviceBoot(11))
            assertTrue(database.workers().all().isEmpty())
        } finally {
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun preparedRootfsRunsWithDecorfsStorage() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        assertNoGoRuntime(Process.myPid())
        val root = RootfsManager.location(app)
        check(File(root, "bin/busybox").canExecute()) {
            "Provide the rootfs fixture before running this test"
        }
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
                    AsyncReply.await(container) { start(stdio.toTypedArray(), it) }
                } finally {
                    stdio.forEach { it.close() }
                }
                assertEquals(0, withTimeout(60.seconds) { exit.await() })
                val found = AsyncReply.awaitOrNull(supervisor) { find(id, it) }
                assertNotNull(found)
                assertNoGoRuntime(Process.myPid())
                assertNoGoRuntime(supervisorPid)
            } finally {
                container.delete()
            }
        }
        val state = File(app.dataDir, "filesystem/state")
        assertTrue("Missing decorfs state at ${state.path}", state.isFile)
    }

    private fun decorFSRootSpec(root: File): String = Json.encodeToString(
        OciSpec(
            "1.0.2",
            OciSpec.Root(root.absolutePath),
            OciSpec.Process("/", listOf("/bin/busybox", "true")),
        ),
    )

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
            AsyncReply.await(supervisor) { listWorkers(it) }
            return action(supervisor)
        } finally {
            context.unbindService(connection)
        }
    }

    private fun assertNoGoRuntime(pid: Int) {
        val maps = File("/proc/$pid/maps").readText()
        assertFalse("Go runtime loaded into management/UI PID $pid", maps.contains("libgojni.so"))
    }

    private class DatabaseContext(base: Context, private val directory: File) :
        ContextWrapper(base) {
        override fun getApplicationContext(): Context = this

        override fun getDatabasePath(name: String): File = File(directory, name)
    }
}
