package com.github.asl.rosetta

import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Process
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.parcel.process.ProcessState
import com.github.asl.process.EmployeeControlBinder
import com.github.asl.process.EmployeeFactory
import com.github.asl.process.EmployeeFactoryRegistry
import com.github.asl.process.EmployeeManager
import com.github.asl.process.EmployeeSlotHandoff
import com.github.asl.process.SupervisorDatabase
import java.io.File
import java.util.ServiceLoader
import java.util.UUID
import java.util.concurrent.Executor
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class EmployeeFactoryTest {
    @Test
    fun factoriesAreDiscoveredWithoutNativeLoading() {
        val before = File("/proc/self/maps").readText()
        val registry = EmployeeFactoryRegistry.discover()
        val factories = ServiceLoader.load(
            EmployeeFactory::class.java,
            EmployeeFactory::class.java.classLoader,
        ).toList()
        assertEquals(
            setOf(
                EmployeeType("engine"),
                EmployeeType("sentry"),
                EmployeeType("executor"),
                EmployeeType("audio"),
                EmployeeType("bluetooth"),
                EmployeeType("camera"),
                EmployeeType("codec"),
                EmployeeType("graphics"),
                EmployeeType("inference"),
                EmployeeType("tpm"),
            ),
            factories.map { it.type }.toSet(),
        )
        assertEquals(
            factories.associate { it.type to it.javaClass },
            registry.types().associateWith { registry.get(it).javaClass },
        )
        val after = File("/proc/self/maps").readText()
        for (name in listOf(
            "libasl.engine.so",
            "libasl.sentry.so",
            "libasl.executor.so",
            "libasl.audio.so",
            "libasl.bluetooth.so",
            "libasl.camera.so",
            "libasl.codec.so",
            "libasl.graphics.so",
            "libasl.inference.so",
            "libasl.tpm.so",
        )) {
            assertEquals(before.contains(name), after.contains(name))
        }
    }

    @Test
    fun genericEmployeeLifecycleDoesNotRequireABusinessTypeTable() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = TestFixtures.tempDir(app.cacheDir, "generic-employee")
        val context = TestFixtures.DatabaseContext(app, directory)
        val factories = EmployeeFactoryRegistry.discover()
        val database = SupervisorDatabase.open(context)
        val store = database.employeeStore(factories)
        val manager = EmployeeManager(context, store, this)
        val launch = TestFixtures.executorLaunch()
        try {
            manager.reserve(launch, null, null)
            val connected = manager.connect(launch)
            manager.ready(launch.id)
            assertEquals(launch, connected.description.launch)
            assertEquals(Process.myUid(), connected.description.uid)
            val reference = manager.reference(launch.id)
            assertTrue(reference.binder.isBinderAlive)
            val referenceService = EmployeeControlBinder.asClient(reference.binder)
            referenceService.stop(EmployeeId(UUID.randomUUID().toString()))
            assertEquals(
                connected.description,
                referenceService.connect().description,
            )
            manager.stop(launch.id)
            manager.awaitDeath(launch.id)
            assertFalse(reference.binder.isBinderAlive)
            // EmployeeManager records the death; retiring the record is EmployeeTree's decision.
            assertEquals(ProcessState.DEAD, store.get(launch.id)?.state)
        } finally {
            withContext(NonCancellable) { manager.close() }
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun anotherManagerAdoptsTheOriginalEmployeeAndBinder() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = TestFixtures.tempDir(app.cacheDir, "adopt-employee")
        val factories = EmployeeFactoryRegistry.discover()
        val database = SupervisorDatabase.open(TestFixtures.DatabaseContext(app, directory))
        val store = database.employeeStore(factories)
        val original = EmployeeManager(app, store, this)
        val replacement = EmployeeManager(app, store, this)
        val launch = TestFixtures.executorLaunch()
        try {
            original.reserve(launch, null, null)
            val connected = original.connect(launch)
            original.ready(launch.id)
            val reference = original.reference(launch.id)
            replacement.connect(reference.launch, true, reference)
            replacement.ready(reference.id)
            original.close()
            val adopted = replacement.reference(launch.id)
            assertEquals(reference.binder, adopted.binder)
            assertEquals(
                connected.description,
                EmployeeControlBinder.asClient(adopted.binder).connect().description,
            )
            replacement.stop(launch.id)
            replacement.awaitDeath(launch.id)
            assertFalse(reference.binder.isBinderAlive)
            // EmployeeManager records the death; retiring the record is EmployeeTree's decision.
            assertEquals(ProcessState.DEAD, store.get(launch.id)?.state)
        } finally {
            withContext(NonCancellable) {
                original.close()
                replacement.close()
            }
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun lostBindingPublishesFailureBeforeRetiringDependents() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = TestFixtures.tempDir(app.cacheDir, "lost-employee")
        val context = LosingBindingContext(app, directory)
        val factories = EmployeeFactoryRegistry.discover()
        val database = SupervisorDatabase.open(context)
        val store = database.employeeStore(factories)
        val manager = EmployeeManager(
            context,
            store,
            this,
            EmployeeSlotHandoff.inDirectory(File(directory, "slots")),
        )
        val launch = TestFixtures.executorLaunch()
        val retired = CompletableDeferred<Unit>()
        manager.onDeath = { id ->
            val failed = try {
                manager.callEmployee(id) { it.connect() }
                false
            } catch (e: CancellationException) {
                throw e
            } catch (_: Throwable) {
                true
            }
            assertTrue(failed)
            retired.complete(Unit)
        }
        try {
            manager.reserve(launch, null, null)
            withTimeout(5.seconds) {
                val connectFailed = try {
                    manager.connect(launch)
                    false
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Throwable) {
                    true
                }
                assertTrue(connectFailed)
                retired.await()
                manager.awaitDeath(launch.id)
            }
            // EmployeeManager records the death; retiring the record is EmployeeTree's decision.
            assertEquals(ProcessState.DEAD, store.get(launch.id)?.state)
        } finally {
            withContext(NonCancellable) { manager.close() }
            database.close()
            directory.deleteRecursively()
        }
    }

    private class LosingBindingContext(base: Context, directory: File) :
        TestFixtures.DatabaseContext(base, directory) {
        override fun bindService(
            service: Intent,
            flags: Int,
            executor: Executor,
            conn: ServiceConnection,
        ): Boolean {
            executor.execute { conn.onServiceDisconnected(requireNotNull(service.component)) }
            return true
        }
    }
}
