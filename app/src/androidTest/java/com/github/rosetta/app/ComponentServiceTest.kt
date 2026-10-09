package com.github.rosetta.app

import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.workers.ComponentService
import com.github.rosetta.workers.GoferRole
import com.github.rosetta.workers.RoleFactoryRegistry
import com.github.rosetta.workers.RosettaDatabase
import com.github.rosetta.workers.WorkerManager
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerLaunch
import java.io.File
import java.util.UUID
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ComponentServiceTest {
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
        val database = RosettaDatabase.open(context)
        val service = ComponentService()
        val root = withContext(Dispatchers.Main) {
            service.onCreate()
            CoroutineScope(service.lifecycleScope.coroutineContext + Dispatchers.IO)
        }
        val manager = WorkerManager(context, database.workerStore(), root)
        val factory = RoleFactoryRegistry.get(GoferRole.Factory::class.java)
        val launch = WorkerLaunch(
            WorkerId(UUID.randomUUID().toString()),
            factory.key,
            GoferRole.Arguments(WorkerId(UUID.randomUUID().toString())),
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
