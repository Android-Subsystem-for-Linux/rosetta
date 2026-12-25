package com.github.asl.rosetta

import android.app.ActivityManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import androidx.lifecycle.LifecycleService
import androidx.lifecycle.lifecycleScope
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.ProcessState
import com.github.asl.process.EmployeeFactoryRegistry
import com.github.asl.process.EmployeeManager
import com.github.asl.process.EmployeeSlotHandoff
import com.github.asl.process.SupervisorDatabase
import com.github.asl.sys.sentry.SentryChildBindings
import java.io.File
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.job
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LifecycleServiceTest {
    @Test
    fun executorDeathWaitKeepsItsOriginalImportantBinding() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = TestFixtures.tempDir(app.cacheDir, "executor-death")
        val factories = EmployeeFactoryRegistry.discover()
        val context = RecordingBindingContext(app, directory)
        val database = SupervisorDatabase.open(context)
        val manager = EmployeeManager(context, database.employeeStore(factories), this)
        val children = SentryChildBindings(context, this)
        val launch = TestFixtures.executorLaunch()
        try {
            manager.reserve(launch, null, null)
            manager.connect(launch)
            val reference = manager.reference(launch.id)
            context.original = reference.binder
            children.retainExecutor(reference)
            val entered = CompletableDeferred<Unit>()
            val waiting = async {
                entered.complete(Unit)
                children.awaitExecutorDeath(reference)
            }
            entered.await()
            assertFalse(waiting.isCompleted)
            assertFalse(context.unboundWhileAlive.get())
            manager.stop(launch.id)
            withTimeout(10.seconds) { waiting.await() }
            manager.awaitDeath(launch.id)
            assertFalse(reference.binder.isBinderAlive)
            assertFalse("Sentry unbound its live executor", context.unboundWhileAlive.get())
            // A late duplicate retirement must use the same dead Binder, even
            // after its entry has already been removed by the death callback.
            children.awaitExecutorDeath(reference)
            assertTrue(children.adoptable(emptySet()).isEmpty())
        } finally {
            withContext(NonCancellable) {
                manager.stop(launch.id)
                manager.awaitDeath(launch.id)
                children.close()
                manager.close()
            }
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun destructionCancelsAnUnfinishedEmployeeConnection() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = TestFixtures.tempDir(app.cacheDir, "lifecycle-employee")
        val context = PendingBindingContext(app, directory)
        val database = SupervisorDatabase.open(context)
        val (service, root) = withContext(Dispatchers.Main) {
            val created = LifecycleService()
            created.onCreate()
            created to CoroutineScope(created.lifecycleScope.coroutineContext + Dispatchers.IO)
        }
        val factories = EmployeeFactoryRegistry.discover()
        val manager = EmployeeManager(
            context,
            database.employeeStore(factories),
            root,
            EmployeeSlotHandoff.inDirectory(File(directory, "slots")),
        )
        val launch = TestFixtures.executorLaunch()
        manager.reserve(launch, null, null)
        val pending = async { manager.connect(launch) }
        val destroyed = AtomicBoolean(false)
        try {
            withTimeout(5.seconds) {
                context.bound.await()
                withContext(Dispatchers.Main) {
                    if (destroyed.compareAndSet(false, true)) service.onDestroy()
                }
                // ServiceLifecycleDispatcher posts ON_DESTROY asynchronously onto the main looper.
                withContext(Dispatchers.Main) {}
                assertTrue(
                    runCatching {
                        pending.await()
                    }.exceptionOrNull() is CancellationException,
                )
                manager.close()
            }
            assertTrue(context.unbound)
            assertTrue(coroutineContext.job.isActive)
        } finally {
            if (destroyed.compareAndSet(false, true)) {
                withContext(NonCancellable + Dispatchers.Main) { service.onDestroy() }
            }
            withContext(NonCancellable) {
                pending.cancelAndJoin()
                manager.close()
            }
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun stopRetainsImportantBindingUntilOriginalBinderDies() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = TestFixtures.tempDir(app.cacheDir, "employee-stop")
        val factories = EmployeeFactoryRegistry.discover()
        val context = RecordingBindingContext(app, directory)
        val database = SupervisorDatabase.open(context)
        val store = database.employeeStore(factories)
        val manager = EmployeeManager(context, store, this)
        val births = mutableSetOf<String>()
        val components = mutableSetOf<String>()
        var active: EmployeeId? = null
        try {
            repeat(3) {
                val launch = TestFixtures.executorLaunch()
                val component = manager.reserve(launch, null, null)
                active = launch.id
                val connected = manager.connect(launch)
                val original = manager.reference(launch.id).binder
                context.original = original
                assertTrue(births.add(connected.description.instanceToken))
                components.add(component)
                manager.stop(launch.id)
                manager.awaitDeath(launch.id)
                assertFalse(original.isBinderAlive)
                assertFalse("Unbound a live Employee during stop", context.unboundWhileAlive.get())
                // EmployeeManager records the death; retiring the record is EmployeeTree's decision.
                val dead = store.get(launch.id)
                assertEquals(ProcessState.DEAD, dead?.state)
                assertNull("Released component stayed attached to dead record", dead?.component)
                assertNoReplacement(context, component, connected.description.pid)
                active = null
            }
            assertEquals(
                "Released components stayed occupied",
                emptyList<String>(),
                database.employees().occupiedComponents(),
            )
            assertEquals(
                "Round-robin cursor did not rotate across distinct slots",
                3,
                components.size,
            )
            val reused = store.reserve(
                TestFixtures.executorLaunch(),
                listOf(components.first()),
                null,
                null,
            )
            assertEquals(
                "Released component could not be reserved again",
                components.first(),
                reused,
            )
        } finally {
            withContext(NonCancellable) {
                active?.let { id ->
                    runCatching {
                        manager.stop(id)
                        manager.awaitDeath(id)
                    }.onFailure {}
                }
                manager.close()
            }
            database.close()
            directory.deleteRecursively()
        }
    }

    @Suppress("DEPRECATION") // Flags-based getServiceInfo overload requires API 33+.
    private suspend fun assertNoReplacement(context: Context, component: String, originalPid: Int) {
        val activityManager = context.getSystemService(ActivityManager::class.java)
        val name = ComponentName(context, component)
        val processName = context.packageManager.getServiceInfo(name, 0).processName
        repeat(100) {
            assertTrue(
                "AMS recreated the stopped Employee",
                activityManager.runningAppProcesses.orEmpty().none { proc ->
                    proc.processName == processName && proc.pid != originalPid
                },
            )
            delay(50.milliseconds)
        }
        assertTrue(
            activityManager.runningAppProcesses.orEmpty().none { it.processName == processName },
        )
        assertTrue(
            activityManager.getRunningServices(Int.MAX_VALUE).orEmpty().none { it.service == name },
        )
    }

    private class RecordingBindingContext(base: Context, directory: File) :
        TestFixtures.DatabaseContext(base, directory) {
        @Volatile var original: IBinder? = null
        val unboundWhileAlive = AtomicBoolean(false)

        override fun unbindService(connection: ServiceConnection) {
            if (original?.isBinderAlive == true) unboundWhileAlive.set(true)
            super.unbindService(connection)
        }
    }

    private class PendingBindingContext(base: Context, directory: File) :
        TestFixtures.DatabaseContext(base, directory) {
        val bound = CompletableDeferred<Unit>()
        var unbound = false
            private set

        override fun bindService(
            service: Intent,
            flags: Int,
            executor: Executor,
            conn: ServiceConnection,
        ): Boolean {
            bound.complete(Unit)
            return true
        }

        override fun unbindService(connection: ServiceConnection) {
            unbound = true
        }
    }
}
