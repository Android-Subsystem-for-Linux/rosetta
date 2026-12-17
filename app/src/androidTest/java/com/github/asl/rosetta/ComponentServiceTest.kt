package com.github.asl.rosetta

import android.app.ActivityManager
import android.content.ComponentName
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import androidx.lifecycle.lifecycleScope
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.foundation.ComponentService
import com.github.asl.parcel.hosted.ExecutorArguments
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.ProcessState
import com.github.asl.process.BossDatabase
import com.github.asl.process.EmployeeManager
import com.github.asl.process.TradeFactoryRegistry
import com.github.asl.sys.core.ExecutorTrade
import com.github.asl.sys.core.SentryChildBindings
import java.io.File
import java.util.UUID
import java.util.concurrent.Executor
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.job
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ComponentServiceTest {
    @Test
    fun executorDeathWaitKeepsItsOriginalImportantBinding() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "executor-death-" + UUID.randomUUID()).apply { mkdirs() }
        val trades = TradeFactoryRegistry.discover(app)
        val context = RecordingBindingContext(app, directory)
        val database = BossDatabase.open(context)
        val manager = EmployeeManager(context, database.employeeStore(trades), this)
        val children = SentryChildBindings(context, this)
        val factory = trades.get(ExecutorTrade.Factory::class.java)
        val launch = EmployeeLaunch(
            EmployeeId(UUID.randomUUID().toString()),
            factory.key,
            ExecutorArguments(2),
        )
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
            manager.stop(launch.id)
            manager.awaitDeath(launch.id)
            children.close()
            manager.close()
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun destructionCancelsAnUnfinishedEmployeeConnection() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "lifecycle-trade-" + UUID.randomUUID()).apply {
            mkdirs()
        }
        val context = PendingBindingContext(app, directory)
        val database = BossDatabase.open(context)
        val service = ComponentService()
        val root = withContext(Dispatchers.Main) {
            service.onCreate()
            CoroutineScope(service.lifecycleScope.coroutineContext + Dispatchers.IO)
        }
        val trades = TradeFactoryRegistry.discover(app)
        val manager = EmployeeManager(context, database.employeeStore(trades), root)
        val factory = trades.get(ExecutorTrade.Factory::class.java)
        val launch = EmployeeLaunch(
            EmployeeId(UUID.randomUUID().toString()),
            factory.key,
            ExecutorArguments(2),
        )
        manager.reserve(launch, null, null)
        val pending = async { manager.connect(launch) }
        try {
            withTimeout(5.seconds) {
                context.bound.await()
                withContext(Dispatchers.Main) { service.onDestroy() }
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
            withContext(Dispatchers.Main) { service.onDestroy() }
            pending.cancelAndJoin()
            manager.close()
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun stopRetainsImportantBindingUntilOriginalBinderDies() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "employee-stop-" + UUID.randomUUID()).apply { mkdirs() }
        val trades = TradeFactoryRegistry.discover(app)
        val context = RecordingBindingContext(app, directory)
        val database = BossDatabase.open(context)
        val store = database.employeeStore(trades)
        val manager = EmployeeManager(context, store, this)
        val factory = trades.get(ExecutorTrade.Factory::class.java)
        val births = mutableSetOf<String>()
        val components = mutableSetOf<String>()
        var active: EmployeeId? = null
        try {
            repeat(3) {
                val launch = EmployeeLaunch(
                    EmployeeId(UUID.randomUUID().toString()),
                    factory.key,
                    ExecutorArguments(2),
                )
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
                assertEquals(ProcessState.DEAD, store.get(launch.id)?.state)
                assertNoReplacement(context, component, connected.description.pid)
                active = null
            }
            assertEquals("Released component was not reused", 1, components.size)
        } finally {
            active?.let { id ->
                runCatching {
                    manager.stop(id)
                    manager.awaitDeath(id)
                }.onFailure {}
            }
            manager.close()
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
                activityManager.runningAppProcesses.orEmpty().none {
                    it.processName == processName && it.pid != originalPid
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

    private class RecordingBindingContext(base: Context, private val directory: File) :
        ContextWrapper(base) {
        @Volatile var original: IBinder? = null
        val unboundWhileAlive = AtomicBoolean(false)

        override fun getApplicationContext(): Context = this

        override fun getDatabasePath(name: String): File = File(directory, name)

        override fun unbindService(connection: ServiceConnection) {
            if (original?.isBinderAlive == true) unboundWhileAlive.set(true)
            super.unbindService(connection)
        }
    }

    private class PendingBindingContext(base: Context, private val directory: File) :
        ContextWrapper(base) {
        val bound = CompletableDeferred<Unit>()
        var unbound = false
            private set

        override fun getApplicationContext(): Context = this

        override fun getDatabasePath(name: String): File = File(directory, name)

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
