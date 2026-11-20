package com.github.rosetta.app

import android.app.ActivityManager
import android.content.ComponentName
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.proto.hosted.ExecutorReady as ReadyMetadata
import com.github.rosetta.workers.ComponentService
import com.github.rosetta.workers.ExecutorRole
import com.github.rosetta.workers.RoleFactoryRegistry
import com.github.rosetta.workers.SentryChildBindings
import com.github.rosetta.workers.SupervisorDatabase
import com.github.rosetta.workers.WorkerManager
import com.github.rosetta.workers.parcel.ExecutorBinding
import com.github.rosetta.workers.parcel.ExecutorReady
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerLaunch
import java.io.File
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ComponentServiceTest {
    @Test
    fun executorDeathWaitKeepsItsOriginalImportantBinding() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "executor-death-" + UUID.randomUUID()).apply { mkdirs() }
        val context = RecordingBindingContext(app, directory)
        val database = SupervisorDatabase.open(context)
        val manager = WorkerManager(context, database.workerStore(context), this)
        val children = SentryChildBindings(context, this)
        val factory = RoleFactoryRegistry.getInstance(app).get(ExecutorRole.Factory::class.java)
        val launch = WorkerLaunch(
            WorkerId(UUID.randomUUID().toString()),
            factory.key,
            ExecutorRole.Arguments(WorkerId(UUID.randomUUID().toString()), 2),
        )
        try {
            manager.reserve(launch)
            val connected = manager.connect(launch)
            val reference = manager.reference(launch.id)
            context.original = reference.binder
            val value = ExecutorBinding(
                reference,
                factory.asInterface(connected.roleEndpoint),
                ExecutorReady(ReadyMetadata.getDefaultInstance()),
            )
            children.retainExecutor(value)
            val entered = CompletableDeferred<Unit>()
            val waiting = async {
                entered.complete(Unit)
                children.awaitExecutorDeath(value)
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
            children.awaitExecutorDeath(value)
            assertTrue(children.snapshot(emptyMap()).executors.isEmpty())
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
    fun destructionCancelsAllCoroutineDescendants() = runBlocking(Dispatchers.IO) {
        val service = ComponentService()
        val root = withContext(Dispatchers.Main) {
            service.onCreate()
            service.lifecycleScope
        }
        val entered = CompletableDeferred<Unit>()
        val child = root.launch(Dispatchers.IO) {
            coroutineScope {
                launch {
                    entered.complete(Unit)
                    awaitCancellation()
                }
            }
        }
        try {
            withTimeout(5.seconds) {
                entered.await()
                withContext(Dispatchers.Main) {
                    service.onDestroy()
                    assertEquals(Lifecycle.State.DESTROYED, service.lifecycle.currentState)
                }
                child.join()
                root.coroutineContext.job.join()
            }
            assertTrue(child.isCancelled)
            assertTrue(root.coroutineContext.job.isCancelled)
        } finally {
            withContext(Dispatchers.Main) { service.onDestroy() }
            child.cancelAndJoin()
        }
    }

    @Test
    fun destructionCancelsAnUnfinishedWorkerConnection() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "lifecycle-role-" + UUID.randomUUID()).apply { mkdirs() }
        val context = PendingBindingContext(app, directory)
        val database = SupervisorDatabase.open(context)
        val service = ComponentService()
        val root = withContext(Dispatchers.Main) {
            service.onCreate()
            CoroutineScope(service.lifecycleScope.coroutineContext + Dispatchers.IO)
        }
        val manager = WorkerManager(context, database.workerStore(context), root)
        val factory = RoleFactoryRegistry.getInstance(app).get(ExecutorRole.Factory::class.java)
        val launch = WorkerLaunch(
            WorkerId(UUID.randomUUID().toString()),
            factory.key,
            ExecutorRole.Arguments(WorkerId(UUID.randomUUID().toString()), 2),
        )
        manager.reserve(launch)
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
        val directory = File(app.cacheDir, "worker-stop-" + UUID.randomUUID()).apply { mkdirs() }
        val context = RecordingBindingContext(app, directory)
        val database = SupervisorDatabase.open(context)
        val store = database.workerStore(context)
        val manager = WorkerManager(context, store, this)
        val factory = RoleFactoryRegistry.getInstance(app).get(ExecutorRole.Factory::class.java)
        val births = mutableSetOf<String>()
        val components = mutableSetOf<String>()
        var active: WorkerId? = null
        try {
            repeat(3) {
                val launch = WorkerLaunch(
                    WorkerId(UUID.randomUUID().toString()),
                    factory.key,
                    ExecutorRole.Arguments(WorkerId(UUID.randomUUID().toString()), 2),
                )
                val component = manager.reserve(launch)
                active = launch.id
                val connected = manager.connect(launch)
                val original = manager.reference(launch.id).binder
                context.original = original
                assertTrue(births.add(connected.description.instanceToken))
                components.add(component)
                manager.stop(launch.id)
                manager.awaitDeath(launch.id)
                assertFalse(original.isBinderAlive)
                assertFalse("Unbound a live Worker during stop", context.unboundWhileAlive.get())
                assertNull(store.get(launch.id))
                assertNoReplacement(context, component, connected.description.pid)
                active = null
            }
            assertEquals("Released component was not reused", 1, components.size)
        } finally {
            active?.let { id ->
                runCatching {
                    manager.stop(id)
                    manager.awaitDeath(id)
                }
            }
            manager.close()
            database.close()
            directory.deleteRecursively()
        }
    }

    @Suppress("DEPRECATION") // Public own-Service queries work on API26; flags objects need API33.
    private suspend fun assertNoReplacement(context: Context, component: String, originalPid: Int) {
        val activityManager = context.getSystemService(ActivityManager::class.java)
        val name = ComponentName(context, component)
        val processName = context.packageManager.getServiceInfo(name, 0).processName
        repeat(100) {
            assertTrue(
                "AMS recreated the stopped Worker",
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
            connection: ServiceConnection,
            flags: Int,
        ): Boolean {
            bound.complete(Unit)
            return true
        }

        override fun unbindService(connection: ServiceConnection) {
            unbound = true
        }
    }
}
