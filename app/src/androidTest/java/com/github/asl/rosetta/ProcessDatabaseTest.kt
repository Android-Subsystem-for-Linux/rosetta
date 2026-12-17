package com.github.asl.rosetta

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
import com.github.asl.process.Boss
import com.github.asl.process.BossBinder
import com.github.asl.process.BossDatabase
import com.github.asl.process.BossService
import com.github.asl.process.EmployeeStore
import com.github.asl.process.TradeFactoryRegistry
import com.github.asl.process.parcel.EmployeeDescription
import com.github.asl.process.parcel.EmployeeId
import com.github.asl.process.parcel.EmployeeLaunch
import com.github.asl.process.parcel.ProcessState
import com.github.asl.process.parcel.TradeKey
import com.github.asl.sys.core.ExecutorTrade
import com.github.asl.sys.core.SentryListener
import com.github.asl.sys.core.SentryTrade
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
        val directory = File(app.cacheDir, "employee-db-" + UUID.randomUUID()).apply { mkdirs() }
        val trades = TradeFactoryRegistry.discover(app)
        val context = DatabaseContext(app, directory)
        var database = BossDatabase.open(context)
        val owner = EmployeeId(UUID.randomUUID().toString())
        val executor = EmployeeId(UUID.randomUUID().toString())
        val births = listOf(
            EmployeeLaunch(
                owner,
                TradeKey("sentry"),
                SentryTrade.Arguments("test", "{\"args\":[\"quote\\\"\",\"snowman\\u2603\"]}"),
            ),
            EmployeeLaunch(executor, TradeKey("executor"), ExecutorTrade.Arguments(2)),
        )
        try {
            var store = database.employeeStore(trades)
            val components = listOf("employee0", "employee1", "employee2")
            store.reserve(births[0], components, null, "test")
            store.reserve(births[1], components, owner, "child-test")
            assertEquals(births, store.all().map { it.launch })
            assertEquals(executor, store.named("child-test")?.id)
            assertTrue(
                runCatching {
                    store.reserve(
                        EmployeeLaunch(
                            EmployeeId(UUID.randomUUID().toString()),
                            TradeKey("executor"),
                            ExecutorTrade.Arguments(2),
                        ),
                        components,
                        owner,
                        "child-test",
                    )
                }.exceptionOrNull() is EmployeeStore.NameTaken,
            )

            val description = EmployeeDescription(births[1], "birth", 1234, 10000)
            store.describe(description)
            val executorComponent = requireNotNull(store.get(executor)?.component)
            store.ready(executor, executorComponent)
            database.close()
            database = BossDatabase.open(context)
            store = database.employeeStore(trades)
            assertEquals(births, store.all().map { it.launch })
            assertEquals(ProcessState.READY, store.get(executor)?.state)
            assertEquals("birth", store.get(executor)?.instanceToken)
            assertEquals(owner, store.get(executor)?.parent)
            assertEquals(owner, store.named("test")?.id)

            store.stopping(executor)
            assertTrue(store.dead(executor, executorComponent))
            store.retire(executor)
            val generic = EmployeeLaunch(
                EmployeeId(UUID.randomUUID().toString()),
                TradeKey("executor"),
                ExecutorTrade.Arguments(2),
            )
            assertEquals("employee2", store.reserve(generic, listOf("employee2"), null, null))
            assertEquals(generic, store.get(generic.id)?.launch)
            assertNull(store.get(generic.id)?.parent)
        } finally {
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun deviceBootRetiresEmployees() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "employee-boot-" + UUID.randomUUID()).apply { mkdirs() }
        val trades = TradeFactoryRegistry.discover(app)
        val context = DatabaseContext(app, directory)
        val database = BossDatabase.open(context)
        val owner = EmployeeId(UUID.randomUUID().toString())
        try {
            assertEquals(false, database.enterDeviceBoot(10))
            database.employeeStore(trades).reserve(
                EmployeeLaunch(owner, TradeKey("sentry"), SentryTrade.Arguments("test", "{}")),
                listOf("employee0"),
                null,
                "test",
            )
            assertEquals(false, database.enterDeviceBoot(10))
            assertNotNull(database.employees().get(owner))
            assertEquals(true, database.enterDeviceBoot(11))
            assertTrue(database.employees().all().isEmpty())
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
        withBoss(app) { boss ->
            val bossPid = app.getSystemService(ActivityManager::class.java)
                .runningAppProcesses.single {
                    it.processName == app.packageName + ":boss"
                }.pid
            assertNoGoRuntime(bossPid)
            val id = "decorfs-rootfs-" + UUID.randomUUID()
            val container = GuestContainer.create(boss, id, decorFSRootSpec(root))
            try {
                val exit = CompletableDeferred<Int>()
                container.addListener(object : SentryListener {
                    override fun onExit(code: Int) {
                        exit.complete(code)
                    }
                })
                val stdio = mutableListOf<ParcelFileDescriptor?>()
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
                    stdio.forEach { it?.close() }
                }
                assertEquals(0, withTimeout(60.seconds) { exit.await() })
                val found = boss.find(id)
                assertNotNull(found)
                assertNoGoRuntime(Process.myPid())
                assertNoGoRuntime(bossPid)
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

    private suspend fun <T> withBoss(context: Context, action: suspend (Boss) -> T): T {
        val ready = CompletableDeferred<Boss>()
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                ready.complete(BossBinder.asClient(binder))
            }

            override fun onServiceDisconnected(name: ComponentName) = Unit
        }
        check(
            context.bindService(
                Intent(context, BossService::class.java),
                connection,
                Context.BIND_AUTO_CREATE,
            ),
        )
        try {
            val boss = withTimeout(30.seconds) { ready.await() }
            boss.listEmployees()
            return action(boss)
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
