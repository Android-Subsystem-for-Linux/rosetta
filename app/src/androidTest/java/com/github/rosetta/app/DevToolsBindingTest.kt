package com.github.rosetta.app

import android.content.ComponentName
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.ProviderInfo
import android.net.Uri
import android.os.Binder
import android.os.DeadObjectException
import android.os.Looper
import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.devtools.DevToolsProvider
import com.github.rosetta.devtools.DevToolsRole
import com.github.rosetta.devtools.IDevTools
import com.github.rosetta.devtools.RunscEdgeProto
import com.github.rosetta.worker.ISupervisor
import com.github.rosetta.worker.SupervisorService
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.NamedWorker
import com.github.rosetta.worker.parcel.ProcessState
import com.github.rosetta.worker.parcel.SpawnedWorker
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerInfo
import com.github.rosetta.worker.parcel.WorkerLaunch
import com.github.rosetta.worker.parcel.WorkerRef
import com.github.rosetta.worker.parcel.WorkerRequest
import java.io.FileNotFoundException
import java.util.UUID
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Drives the public [DevToolsProvider] entry with deterministic SDK callbacks and fake Workers. */
class DevToolsBindingTest {
    @Test
    fun sharedBindingReconnectionAndWorkerRecovery() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val authority = "${app.packageName}.devtools"
        val providers = mutableListOf<DevToolsProvider>()
        suspend fun provider(context: BindingContext): DevToolsProvider =
            withContext(Dispatchers.Main) {
                DevToolsProvider().also {
                    it.attachInfo(context, ProviderInfo())
                    providers += it
                }
            }
        try {
            val shared = BindingContext(app)
            val edge = provider(shared)
            verifyAttachInputs(edge, authority)
            verifySharedBinding(edge, shared, authority)
            verifyDeadWorkerRecovery(edge, shared, authority)
            verifyRejectedAndTerminalBindings(app, authority, ::provider)
        } finally {
            withContext(NonCancellable + Dispatchers.Main) { providers.forEach { it.shutdown() } }
        }
    }

    // The host tree holds the single Fat APE CLI binary, so only /host/devtools may be addressed.
    @Test
    fun hostDownloadRejectsPathsOutsideTheHostTree() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val authority = "${app.packageName}.devtools"
        val provider = withContext(Dispatchers.Main) {
            DevToolsProvider().also { it.attachInfo(app, ProviderInfo()) }
        }
        try {
            val valid = Uri.Builder().scheme("content").authority(authority).path("/host/devtools")
                .build()
            val header = ByteArray(6)
            ParcelFileDescriptor.AutoCloseInputStream(provider.openFile(valid, "r")).use {
                assertEquals(header.size, it.read(header))
            }
            assertEquals("MZqFpD", header.decodeToString())

            for (path in listOf("/host/../devtools", "/host/devtools/extra")) {
                val uri = Uri.Builder().scheme("content").authority(authority).path(path).build()
                val failure = runCatching { provider.openFile(uri, "r") }.exceptionOrNull()
                assertTrue(
                    "$path was accepted: ${failure ?: "no error"}",
                    failure is IllegalArgumentException || failure is FileNotFoundException,
                )
            }
        } finally {
            withContext(NonCancellable + Dispatchers.Main) { provider.shutdown() }
        }
    }

    private fun verifyAttachInputs(provider: DevToolsProvider, authority: String) {
        for (path in listOf("/attach/65536/bad-port", "/attach/1234/token/extra")) {
            val uri = Uri.Builder().scheme("content").authority(authority).path(path).build()
            val reply = readAttachResult(provider.openFile(uri, "r"))
            assertFalse("accepted $uri", reply.hasAccepted())
            assertTrue("expected error for $uri", reply.hasError())
        }
    }

    private suspend fun verifySharedBinding(
        edge: DevToolsProvider,
        shared: BindingContext,
        authority: String,
    ) = coroutineScope {
        // Cold path: no onServiceConnected within probeTimeout -> returns need_supervisor while
        // keeping the single ServiceConnection registered for AMS delivery.
        val cold = attach(edge, authority, 1001, "cold")
        assertTrue("expected need_supervisor, got $cold", cold.hasNeedSupervisor())
        assertEquals(1, shared.connections.size)

        // Two concurrent attaches share the same pending ServiceConnection and spawn one worker.
        val first = async(Dispatchers.IO) { attach(edge, authority, 1001, "shared1") }
        val second = async(Dispatchers.IO) { attach(edge, authority, 1002, "shared2") }
        delay(0.05.seconds)
        withContext(Dispatchers.Main) { shared.connect(0) }
        assertTrue(first.await().hasAccepted())
        assertTrue(second.await().hasAccepted())
        assertEquals(1, shared.connections.size)
        assertEquals(1, shared.supervisor.spawns.get())
        assertEquals(
            setOf(1001 to "shared1", 1002 to "shared2"),
            shared.supervisor.attached.toSet(),
        )

        // onServiceDisconnected keeps the same ServiceConnection and waits for redelivery.
        withContext(Dispatchers.Main) {
            shared.connections[0].onServiceDisconnected(shared.component)
        }
        val reconnect = async(Dispatchers.IO) { attach(edge, authority, 1003, "reconnect") }
        delay(0.05.seconds)
        withContext(Dispatchers.Main) {
            assertEquals(1, shared.connections.size)
            shared.connect(0)
        }
        assertTrue(reconnect.await().hasAccepted())

        // onBindingDied unbinds the dead registration and opens a replacement; stale callbacks on
        // the retired connection must be ignored.
        withContext(Dispatchers.Main) { shared.connections[0].onBindingDied(shared.component) }
        val dead = async(Dispatchers.IO) { attach(edge, authority, 1004, "dead") }
        await { shared.connections.size == 2 }
        withContext(Dispatchers.Main) {
            assertEquals(1, shared.unbinds.get())
            shared.connections[0].onServiceConnected(shared.component, FakeSupervisor(stale = true))
            shared.connect(1)
        }
        assertTrue(dead.await().hasAccepted())

        // If onServiceDisconnected is never followed by redelivery (e.g. START_STICKY restart on
        // flags=0), SupervisorConnector unbinds the stale connection and opens a fresh one.
        withContext(Dispatchers.Main) {
            shared.connections[1].onServiceDisconnected(shared.component)
        }
        val staleReconnect = async(Dispatchers.IO) { attach(edge, authority, 1005, "stale-rebind") }
        await { shared.connections.size == 3 }
        withContext(Dispatchers.Main) {
            assertEquals(2, shared.unbinds.get())
            shared.connect(2)
        }
        assertTrue(staleReconnect.await().hasAccepted())
        assertEquals(5, shared.supervisor.attached.size)
    }

    private fun verifyDeadWorkerRecovery(
        edge: DevToolsProvider,
        shared: BindingContext,
        authority: String,
    ) {
        // Cached IDevTools throws DeadObjectException while Supervisor holds a DEAD record;
        // Provider must retire the DEAD record via stopWorker, spawn a replacement, and succeed.
        shared.supervisor.killCurrentWorker()
        val reply = attach(edge, authority, 1005, "recover")
        assertTrue("worker recovery rejected: ${reply.error}", reply.hasAccepted())
        assertEquals(1, shared.supervisor.stops.get())
        assertEquals(2, shared.supervisor.spawns.get())
        assertTrue(shared.supervisor.attached.contains(1005 to "recover"))
    }

    private suspend fun verifyRejectedAndTerminalBindings(
        app: Context,
        authority: String,
        provider: suspend (BindingContext) -> DevToolsProvider,
    ) = coroutineScope {
        val rejected = BindingContext(app, rejectFirst = true)
        val rejectedEdge = provider(rejected)
        val first = attach(rejectedEdge, authority, 2001, "false")
        assertTrue("expected need_supervisor on false bind, got $first", first.hasNeedSupervisor())
        assertEquals(1, rejected.unbinds.get())
        val retry = async(Dispatchers.IO) { attach(rejectedEdge, authority, 2001, "false") }
        await { rejected.connections.size == 2 }
        withContext(Dispatchers.Main) { rejected.connect(1) }
        assertTrue(retry.await().hasAccepted())
        assertEquals(1, rejected.supervisor.attached.size)

        val denied = BindingContext(app, deny = true)
        val deniedReply = attach(provider(denied), authority, 2002, "security")
        assertTrue("expected error on SecurityException", deniedReply.hasError())
        assertEquals(1, denied.unbinds.get())
        assertEquals(0, denied.supervisor.attached.size)

        val empty = BindingContext(app)
        val emptyEdge = provider(empty)
        val nullPending = async(Dispatchers.IO) { attach(emptyEdge, authority, 2003, "null") }
        await { empty.connections.size == 1 }
        withContext(Dispatchers.Main) {
            // API26 has no SDK callback. Invoke our own override to test its error path.
            empty.connections[0].javaClass
                .getDeclaredMethod("onNullBinding", ComponentName::class.java)
                .apply { isAccessible = true }
                .invoke(empty.connections[0], empty.component)
        }
        assertTrue("expected error on onNullBinding", nullPending.await().hasError())
        assertEquals(1, empty.unbinds.get())
        assertEquals(0, empty.supervisor.attached.size)
    }

    private fun attach(
        provider: DevToolsProvider,
        authority: String,
        port: Int,
        token: String,
    ): RunscEdgeProto.AttachResult {
        val uri = Uri.Builder()
            .scheme("content")
            .authority(authority)
            .path("/attach/$port/$token")
            .build()
        return readAttachResult(provider.openFile(uri, "r"))
    }

    private fun readAttachResult(descriptor: ParcelFileDescriptor): RunscEdgeProto.AttachResult {
        val bytes = ParcelFileDescriptor.AutoCloseInputStream(descriptor).use { it.readBytes() }
        return RunscEdgeProto.AttachResult.parseFrom(bytes)
    }

    private suspend fun await(condition: () -> Boolean) = withTimeout(15.seconds) {
        while (!withContext(Dispatchers.Main) { condition() }) delay(0.01.seconds)
    }

    private class BindingContext(
        base: Context,
        private val rejectFirst: Boolean = false,
        private val deny: Boolean = false,
    ) : ContextWrapper(base) {
        val component = ComponentName(base, SupervisorService::class.java)
        val connections = mutableListOf<ServiceConnection>()
        val unbinds = AtomicInteger()
        val supervisor = FakeSupervisor()

        override fun getApplicationContext(): Context = this

        override fun bindService(
            intent: Intent,
            connection: ServiceConnection,
            flags: Int,
        ): Boolean {
            assertEquals(Looper.getMainLooper(), Looper.myLooper())
            assertEquals(component, intent.component)
            assertEquals(0, flags)
            connections += connection
            if (deny) throw SecurityException("fixture binding denied")
            return !rejectFirst || connections.size != 1
        }

        override fun unbindService(connection: ServiceConnection) {
            assertEquals(Looper.getMainLooper(), Looper.myLooper())
            assertTrue(connections.contains(connection))
            unbinds.incrementAndGet()
        }

        fun connect(index: Int) = connections[index].onServiceConnected(component, supervisor)
    }

    private class FakeSupervisor(private val stale: Boolean = false) : ISupervisor.Stub() {
        val spawns = AtomicInteger()
        val stops = AtomicInteger()
        val attached = CopyOnWriteArrayList<Pair<Int, String>>()

        @Volatile private var current: WorkerRecord? = null

        fun killCurrentWorker() {
            current?.dead?.set(true)
        }

        override fun find(name: String, reply: AsyncReply<NamedWorker?>) = reply.completeWith {
            check(!stale) { "stale Binder used" }
            val record = current?.takeIf { name == DevToolsRole.WORKER_NAME }
                ?: return@completeWith null
            val dead = record.dead.get()
            val info = WorkerInfo(
                id = record.launch.id,
                role = DevToolsRole.KEY,
                name = DevToolsRole.WORKER_NAME,
                parent = null,
                component = if (dead) null else "com.github.rosetta.worker.WorkerService0",
                state = if (dead) ProcessState.DEAD else ProcessState.READY,
                pid = if (dead) null else 1000,
                uid = if (dead) null else 10000,
                exitCode = if (dead) WorkerInfo.KILLED_EXIT_CODE else null,
            )
            NamedWorker(info, record.launch, if (dead) null else record.endpoint.asBinder())
        }

        override fun spawn(request: WorkerRequest, reply: AsyncReply<SpawnedWorker>) =
            reply.completeWith {
                check(!stale) { "stale Binder used" }
                assertEquals(DevToolsRole.KEY, request.role)
                assertEquals(DevToolsRole.WORKER_NAME, request.name)
                check(current == null) { "Worker name already exists: ${request.name}" }
                spawns.incrementAndGet()
                val dead = AtomicBoolean(false)
                val endpoint = object : IDevTools.Stub() {
                    override fun attach(
                        port: Int,
                        token: String,
                        supervisor: ISupervisor,
                        reply: AsyncReply<Unit>,
                    ) = reply.completeWith {
                        if (dead.get()) throw DeadObjectException("fake DevToolsRole died")
                        attached += port to token
                    }
                }
                val launch = WorkerLaunch(
                    WorkerId(UUID.randomUUID().toString()),
                    request.role,
                    request.arguments,
                )
                val record = WorkerRecord(launch, endpoint, dead)
                current = record
                val ref =
                    WorkerRef(launch, "com.github.rosetta.worker.WorkerService0", "tok", Binder())
                SpawnedWorker(ref, endpoint.asBinder())
            }

        override fun stopWorker(id: WorkerId, reply: AsyncReply<Unit>) = reply.completeWith {
            check(!stale) { "stale Binder used" }
            if (current?.launch?.id == id) {
                current = null
                stops.incrementAndGet()
            }
        }

        override fun listWorkers(reply: AsyncReply<List<WorkerInfo>>) = reply.completeWith {
            emptyList()
        }

        private class WorkerRecord(
            val launch: WorkerLaunch,
            val endpoint: IDevTools.Stub,
            val dead: AtomicBoolean,
        )
    }
}
