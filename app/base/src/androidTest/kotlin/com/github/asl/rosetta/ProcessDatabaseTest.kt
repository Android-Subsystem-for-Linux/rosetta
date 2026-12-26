package com.github.asl.rosetta

import android.app.ActivityManager
import android.os.Process
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.parcel.hosted.ExecutorArguments
import com.github.asl.parcel.hosted.SentryArguments
import com.github.asl.parcel.process.EmployeeDescription
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.parcel.process.ProcessState
import com.github.asl.process.EmployeeFactoryRegistry
import com.github.asl.process.EmployeeStore
import com.github.asl.process.SupervisorDatabase
import java.io.File
import java.util.UUID
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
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
        val directory = TestFixtures.tempDir(app.cacheDir, "employee-db")
        val factories = EmployeeFactoryRegistry.discover()
        val context = TestFixtures.DatabaseContext(app, directory)
        var database = SupervisorDatabase.open(context)
        val owner = EmployeeId(UUID.randomUUID().toString())
        val executor = EmployeeId(UUID.randomUUID().toString())
        val births = listOf(
            EmployeeLaunch(
                owner,
                EmployeeType("sentry"),
                SentryArguments("test", "{\"args\":[\"quote\\\"\",\"snowman\\u2603\"]}"),
            ),
            EmployeeLaunch(executor, EmployeeType("executor"), ExecutorArguments(2)),
        )
        try {
            var store = database.employeeStore(factories)
            val components = listOf("employee0", "employee1", "employee2")
            store.reserve(births[0], components, null, "test")
            store.reserve(births[1], components, owner, "child-test")
            assertEquals(births, store.all().map { it.launch })
            assertEquals(executor, store.named("child-test")?.id)
            assertTrue(
                runCatching {
                    store.reserve(TestFixtures.executorLaunch(), components, owner, "child-test")
                }.exceptionOrNull() is EmployeeStore.NameTaken,
            )

            val description = EmployeeDescription(births[1], "birth", 1234, 10000)
            store.describe(description)
            val executorComponent = requireNotNull(requireNotNull(store.get(executor)).component)
            store.ready(executor, executorComponent)
            database.close()
            database = SupervisorDatabase.open(context)
            store = database.employeeStore(factories)
            assertEquals(births, store.all().map { it.launch })
            assertEquals(ProcessState.READY, store.get(executor)?.state)
            assertEquals("birth", store.get(executor)?.instanceToken)
            assertEquals(owner, store.get(executor)?.parent)
            assertEquals(owner, store.named("test")?.id)

            store.stopping(executor)
            assertTrue(store.dead(executor, executorComponent))
            store.retire(executor)
            val generic = TestFixtures.executorLaunch()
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
        val directory = TestFixtures.tempDir(app.cacheDir, "employee-boot")
        val factories = EmployeeFactoryRegistry.discover()
        val context = TestFixtures.DatabaseContext(app, directory)
        val database = SupervisorDatabase.open(context)
        val owner = EmployeeId(UUID.randomUUID().toString())
        try {
            assertEquals(false, database.enterDeviceBoot(10))
            database.employeeStore(factories).reserve(
                EmployeeLaunch(owner, EmployeeType("sentry"), SentryArguments("test", "{}")),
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
        UpstreamGuest.withSupervisor(app) { guest ->
            val supervisor = guest.supervisor
            supervisor.listEmployees()
            val supervisorPid = app.getSystemService(ActivityManager::class.java)
                .runningAppProcesses.single {
                    it.processName == app.packageName + ":supervisor"
                }.pid
            assertNoGoRuntime(supervisorPid)
            val id = "decorfs-rootfs-" + UUID.randomUUID()
            val spec = TestFixtures.ociSpec(root, listOf("/bin/busybox", "true"))
            val container = GuestContainer.create(supervisor, id, spec)
            try {
                val exitCode = TestFixtures.awaitExit(container, timeout = 60.seconds) {
                    container.startWithDevNull()
                }
                assertEquals(0, exitCode)
                val found = supervisor.find(id)
                assertNotNull(found)
                assertNoGoRuntime(Process.myPid())
                assertNoGoRuntime(supervisorPid)
            } finally {
                withContext(NonCancellable) { container.delete() }
            }
        }
        val state = File(app.dataDir, "decorfs/state")
        assertTrue("Missing decorfs state at ${state.path}", state.isFile)
    }

    private fun assertNoGoRuntime(pid: Int) {
        val maps = File("/proc/$pid/maps").readText()
        assertFalse(
            "Engine Go runtime loaded into management/UI PID $pid",
            maps.contains("libasl.engine.so"),
        )
        assertFalse(
            "Sentry Go runtime loaded into management/UI PID $pid",
            maps.contains("libasl.sentry.so"),
        )
        assertFalse(
            "WebUI Go runtime loaded into management/UI PID $pid",
            maps.contains("libasl.webui.so"),
        )
    }
}
