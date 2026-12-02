package com.github.rosetta.app

import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.os.Process
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.arch.ExtensionFactory
import com.github.rosetta.arch.ExtensionFactoryRegistry
import com.github.rosetta.arch.ExtensionKey
import com.github.rosetta.arch.RoleFactory
import com.github.rosetta.arch.RoleFactoryRegistry
import com.github.rosetta.arch.SupervisorDatabase
import com.github.rosetta.arch.WorkerManager
import com.github.rosetta.arch.parcel.ProcessState
import com.github.rosetta.arch.parcel.RoleKey
import com.github.rosetta.arch.parcel.WorkerId
import com.github.rosetta.arch.parcel.WorkerLaunch
import com.github.rosetta.core.ExecutorRole
import java.io.File
import java.util.ServiceLoader
import java.util.UUID
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RoleFactoryTest {
    @Test
    fun generatedNestedFactoriesAreDiscoveredWithoutNativeLoading() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val before = File("/proc/self/maps").readText()
        val registry = RoleFactoryRegistry.getInstance(app)
        val factories = ServiceLoader.load(
            RoleFactory::class.java,
            RoleFactory::class.java.classLoader,
        ).toList()
        assertEquals(
            setOf(RoleKey("engine"), RoleKey("sentry"), RoleKey("executor")),
            factories.map { it.key }.toSet(),
        )
        assertEquals(3, factories.size)
        assertTrue(factories.all { it.javaClass.enclosingClass != null })
        assertEquals(
            factories.associate { it.key to it.javaClass },
            registry.keys().associateWith { registry.get(it).javaClass },
        )
        val extensions = ExtensionFactoryRegistry.getInstance(app)
        val extensionFactories = ServiceLoader.load(
            ExtensionFactory::class.java,
            ExtensionFactory::class.java.classLoader,
        ).toList()
        assertEquals(setOf(ExtensionKey("audio")), extensionFactories.map { it.key }.toSet())
        assertTrue(extensionFactories.all { it.javaClass.enclosingClass != null })
        assertEquals(
            extensionFactories.associate { it.key to it.javaClass },
            extensions.keys().associateWith { extensions.get(it).javaClass },
        )
        val after = File("/proc/self/maps").readText()
        for (name in listOf("libgojni.so", "libshim.so", "librosetta_audio.so")) {
            assertEquals(before.contains(name), after.contains(name))
        }
    }

    @Test
    fun genericWorkerLifecycleDoesNotRequireABusinessRoleTable() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "generic-role-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory)
        val database = SupervisorDatabase.open(context)
        val store = database.workerStore(context)
        val manager = WorkerManager(context, store, this)
        val factory = RoleFactoryRegistry.getInstance(app).get(ExecutorRole.Factory::class.java)
        val launch = WorkerLaunch(
            WorkerId(UUID.randomUUID().toString()),
            factory.key,
            ExecutorRole.Arguments(2),
        )
        try {
            manager.reserve(launch, null, null)
            val connected = manager.connect(launch)
            manager.ready(launch.id)
            assertEquals(launch, connected.description.launch)
            assertEquals(Process.myUid(), connected.description.uid)
            val reference = manager.reference(launch.id)
            assertTrue(reference.binder.isBinderAlive)
            reference.service.stop(WorkerId(UUID.randomUUID().toString()))
            assertEquals(connected.description, reference.service.connect().description)
            manager.stop(launch.id)
            manager.awaitDeath(launch.id)
            assertFalse(reference.binder.isBinderAlive)
            // WorkerManager records the death; retiring the record is WorkerTree's decision.
            assertEquals(ProcessState.DEAD, store.get(launch.id)?.state)
        } finally {
            manager.close()
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun anotherManagerAdoptsTheOriginalWorkerAndBinder() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "adopt-role-" + UUID.randomUUID()).apply { mkdirs() }
        val database = SupervisorDatabase.open(DatabaseContext(app, directory))
        val store = database.workerStore(app)
        val original = WorkerManager(app, store, this)
        val replacement = WorkerManager(app, store, this)
        val factory = RoleFactoryRegistry.getInstance(app).get(ExecutorRole.Factory::class.java)
        val launch = WorkerLaunch(
            WorkerId(UUID.randomUUID().toString()),
            factory.key,
            ExecutorRole.Arguments(2),
        )
        try {
            original.reserve(launch, null, null)
            val connected = original.connect(launch)
            original.ready(launch.id)
            val reference = original.reference(launch.id)
            replacement.adopt(reference)
            original.close()
            val adopted = replacement.reference(launch.id)
            assertEquals(reference.binder, adopted.binder)
            assertEquals(connected.description, adopted.service.connect().description)
            replacement.stop(launch.id)
            replacement.awaitDeath(launch.id)
            assertFalse(reference.binder.isBinderAlive)
            // WorkerManager records the death; retiring the record is WorkerTree's decision.
            assertEquals(ProcessState.DEAD, store.get(launch.id)?.state)
        } finally {
            original.close()
            replacement.close()
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun lostBindingPublishesFailureBeforeRetiringDependents() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "lost-role-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory, loseBinding = true)
        val database = SupervisorDatabase.open(context)
        val store = database.workerStore(context)
        val manager = WorkerManager(context, store, this)
        val factory = RoleFactoryRegistry.getInstance(app).get(ExecutorRole.Factory::class.java)
        val launch = WorkerLaunch(
            WorkerId(UUID.randomUUID().toString()),
            factory.key,
            ExecutorRole.Arguments(2),
        )
        val retired = CompletableDeferred<Unit>()
        manager.onDeath = { id ->
            assertTrue(runCatching { manager.callWorker(id) { it.asBinder() } }.isFailure)
            retired.complete(Unit)
        }
        try {
            manager.reserve(launch, null, null)
            withTimeout(5.seconds) {
                assertTrue(runCatching { manager.connect(launch) }.isFailure)
                retired.await()
                manager.awaitDeath(launch.id)
            }
            // WorkerManager records the death; retiring the record is WorkerTree's decision.
            assertEquals(ProcessState.DEAD, store.get(launch.id)?.state)
        } finally {
            manager.close()
            database.close()
            directory.deleteRecursively()
        }
    }

    private class DatabaseContext(
        base: Context,
        private val directory: File,
        private val loseBinding: Boolean = false,
    ) : ContextWrapper(base) {
        override fun getApplicationContext(): Context = this
        override fun getDatabasePath(name: String): File = File(directory, name)
        override fun bindService(
            service: Intent,
            connection: ServiceConnection,
            flags: Int,
        ): Boolean {
            if (!loseBinding) return super.bindService(service, connection, flags)
            connection.onServiceDisconnected(requireNotNull(service.component))
            return true
        }
    }
}
