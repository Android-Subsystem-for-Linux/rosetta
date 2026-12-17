package com.github.asl.rosetta

import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.os.Process
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.parcel.hosted.ExecutorArguments
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.ProcessState
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.BossDatabase
import com.github.asl.process.EmployeeControlBinder
import com.github.asl.process.EmployeeManager
import com.github.asl.process.TradeFactory
import com.github.asl.process.TradeFactoryRegistry
import com.github.asl.sys.core.ExecutorTrade
import java.io.File
import java.util.ServiceLoader
import java.util.UUID
import java.util.concurrent.Executor
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class TradeFactoryTest {
    @Test
    fun generatedNestedFactoriesAreDiscoveredWithoutNativeLoading() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val before = File("/proc/self/maps").readText()
        val registry = TradeFactoryRegistry.discover(app)
        val factories = ServiceLoader.load(
            TradeFactory::class.java,
            TradeFactory::class.java.classLoader,
        ).toList()
        assertEquals(
            setOf(
                TradeKey("engine"),
                TradeKey("sentry"),
                TradeKey("executor"),
                TradeKey("audio"),
                TradeKey("display"),
            ),
            factories.map { it.key }.toSet(),
        )
        assertEquals(
            factories.associate { it.key to it.javaClass },
            registry.keys().associateWith { registry.get(it).javaClass },
        )
        val after = File("/proc/self/maps").readText()
        for (name in listOf(
            "libgojni.so",
            "libshim.so",
            "libasl_audio.so",
            "libasl_display.so",
        )) {
            assertEquals(before.contains(name), after.contains(name))
        }
    }

    @Test
    fun genericEmployeeLifecycleDoesNotRequireABusinessTradeTable() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "generic-trade-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory)
        val trades = TradeFactoryRegistry.discover(app)
        val database = BossDatabase.open(context)
        val store = database.employeeStore(trades)
        val manager = EmployeeManager(context, store, this)
        val factory = trades.get(ExecutorTrade.Factory::class.java)
        val launch = EmployeeLaunch(
            EmployeeId(UUID.randomUUID().toString()),
            factory.key,
            ExecutorArguments(2),
        )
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
            manager.close()
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun anotherManagerAdoptsTheOriginalEmployeeAndBinder() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "adopt-trade-" + UUID.randomUUID()).apply { mkdirs() }
        val trades = TradeFactoryRegistry.discover(app)
        val database = BossDatabase.open(DatabaseContext(app, directory))
        val store = database.employeeStore(trades)
        val original = EmployeeManager(app, store, this)
        val replacement = EmployeeManager(app, store, this)
        val factory = trades.get(ExecutorTrade.Factory::class.java)
        val launch = EmployeeLaunch(
            EmployeeId(UUID.randomUUID().toString()),
            factory.key,
            ExecutorArguments(2),
        )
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
            original.close()
            replacement.close()
            database.close()
            directory.deleteRecursively()
        }
    }

    @Test
    fun lostBindingPublishesFailureBeforeRetiringDependents() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val directory = File(app.cacheDir, "lost-trade-" + UUID.randomUUID()).apply { mkdirs() }
        val context = DatabaseContext(app, directory, loseBinding = true)
        val trades = TradeFactoryRegistry.discover(app)
        val database = BossDatabase.open(context)
        val store = database.employeeStore(trades)
        val manager = EmployeeManager(context, store, this)
        val factory = trades.get(ExecutorTrade.Factory::class.java)
        val launch = EmployeeLaunch(
            EmployeeId(UUID.randomUUID().toString()),
            factory.key,
            ExecutorArguments(2),
        )
        val retired = CompletableDeferred<Unit>()
        manager.onDeath = { id ->
            assertTrue(runCatching { manager.callEmployee(id) { it.connect() } }.isFailure)
            retired.complete(Unit)
        }
        try {
            manager.reserve(launch, null, null)
            withTimeout(5.seconds) {
                assertTrue(runCatching { manager.connect(launch) }.isFailure)
                retired.await()
                manager.awaitDeath(launch.id)
            }
            // EmployeeManager records the death; retiring the record is EmployeeTree's decision.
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
            flags: Int,
            executor: Executor,
            conn: ServiceConnection,
        ): Boolean {
            if (!loseBinding) return super.bindService(service, flags, executor, conn)
            executor.execute { conn.onServiceDisconnected(requireNotNull(service.component)) }
            return true
        }
    }
}
