package com.github.rosetta.app

import android.content.ComponentName
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.ProviderInfo
import android.net.Uri
import android.os.IBinder
import android.os.Looper
import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.proto.hosted.Features
import com.github.rosetta.workers.IContainer
import com.github.rosetta.workers.ISupervisor
import com.github.rosetta.workers.RunscEdgeProvider
import com.github.rosetta.workers.SupervisorService
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.parcel.ParcelProtobufMessage
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerInfo
import com.github.rosetta.workers.runsc.RunscEdgeProto
import java.io.File
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test

/** Drives the public Provider entry against host gRPC, with deterministic SDK callbacks. */
class RunscEdgeBindingTest {
    @Test
    fun sharedBindingReconnectionAndRejectedAttempts() = runBlocking(Dispatchers.IO) {
        val arguments = InstrumentationRegistry.getArguments()
        val port = arguments.getString("runsc_port")?.toIntOrNull()
        val prefix = arguments.getString("runsc_token")
        assumeTrue(
            "Requires the host TestAndroidBindingCallbacks driver",
            port != null && prefix != null,
        )
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val authority = "${app.packageName}.runsc"
        val providers = mutableListOf<RunscEdgeProvider>()
        val complete = File(app.cacheDir, "runsc-binding-$prefix.done")
        complete.delete()
        suspend fun provider(context: BindingContext): RunscEdgeProvider =
            withContext(Dispatchers.Main) {
                RunscEdgeProvider().also {
                    it.attachInfo(context, ProviderInfo())
                    providers += it
                }
            }
        fun attach(provider: RunscEdgeProvider, label: String) {
            val target = attachUri(authority, requireNotNull(port), "$prefix.$label")
            val reply = readAttachResult(provider.openFile(target, "r"))
            assertTrue("attach rejected: ${reply.error}", reply.hasAccepted())
        }
        try {
            val shared = BindingContext(app)
            val edge = provider(shared)
            verifyAttachInputs(edge, authority, requireNotNull(port))
            verifySharedBinding(edge, shared, ::attach)

            val rejected = BindingContext(app, rejectFirst = true)
            val rejectedEdge = provider(rejected)
            attach(rejectedEdge, "false")
            await { rejected.connections.size == 2 }
            withContext(Dispatchers.Main) {
                assertEquals(1, rejected.unbinds.get())
                rejected.connect(1)
            }
            await { rejected.calls.get() == 1 }

            val denied = BindingContext(app, deny = true)
            attach(provider(denied), "security")
            await { denied.unbinds.get() == 1 }
            assertEquals(0, denied.calls.get())

            val empty = BindingContext(app)
            attach(provider(empty), "null")
            await { empty.connections.size == 1 }
            withContext(Dispatchers.Main) {
                // API26 has no SDK callback. Invoke our own override to test its error path.
                empty.connections[0].javaClass
                    .getDeclaredMethod("onNullBinding", ComponentName::class.java)
                    .apply { isAccessible = true }
                    .invoke(empty.connections[0], empty.component)
            }
            await { empty.unbinds.get() == 1 }
            assertEquals(0, empty.calls.get())

            // The host creates this only after receiving all seven terminal Exit frames.
            withTimeout(30.seconds) { while (!complete.exists()) delay(0.05.seconds) }
        } finally {
            withContext(NonCancellable + Dispatchers.Main) { providers.forEach { it.shutdown() } }
            complete.delete()
        }
    }

    private fun verifyAttachInputs(provider: RunscEdgeProvider, authority: String, port: Int) {
        fun uri(
            port: String? = null,
            token: String? = null,
            path: String = "/attach",
            extra: String? = null,
        ): Uri {
            val builder = Uri.Builder().scheme("content").authority(authority).path(path)
            if (port != null) builder.appendQueryParameter("port", port)
            if (token != null) builder.appendQueryParameter("token", token)
            if (extra != null) builder.appendQueryParameter("obsolete", extra)
            return builder.build()
        }
        val invalid = listOf(
            uri(token = "missing-port"),
            uri(port = port.toString()),
            uri(port = "65536", token = "bad-port"),
            uri(port = port.toString(), token = ""),
            uri(port = port.toString(), token = "extra-argument", extra = "obsolete"),
            uri(port = port.toString(), token = "wrong-path", path = "/attach2"),
        )
        for (uri in invalid) {
            val reply = readAttachResult(provider.openFile(uri, "r"))
            assertFalse("accepted $uri", reply.hasAccepted())
            // CLI 只在 stdout 是一个合法 AttachResult 时才算成功，错误必须带 Java 异常文本。
            assertTrue(
                "missing exception for $uri: ${reply.error}",
                reply.error.contains("Exception"),
            )
        }
    }

    private fun attachUri(authority: String, port: Int, token: String): Uri = Uri.Builder()
        .scheme("content")
        .authority(authority)
        .path("/attach")
        .appendQueryParameter("port", port.toString())
        .appendQueryParameter("token", token)
        .build()

    private fun readAttachResult(descriptor: ParcelFileDescriptor): RunscEdgeProto.AttachResult {
        val bytes = ParcelFileDescriptor.AutoCloseInputStream(descriptor).use { it.readBytes() }
        return RunscEdgeProto.AttachResult.parseFrom(bytes)
    }

    private suspend fun verifySharedBinding(
        edge: RunscEdgeProvider,
        shared: BindingContext,
        attach: (RunscEdgeProvider, String) -> Unit,
    ) {
        attach(edge, "shared1")
        attach(edge, "shared2")
        await { shared.connections.size == 1 }
        withContext(Dispatchers.Main) { shared.connect(0) }
        await { shared.calls.get() == 2 }
        withContext(Dispatchers.Main) {
            shared.connections[0].onServiceDisconnected(shared.component)
        }
        attach(edge, "reconnect")
        delay(0.1.seconds)
        withContext(Dispatchers.Main) {
            assertEquals(1, shared.connections.size)
            shared.connect(0)
        }
        await { shared.calls.get() == 3 }
        withContext(Dispatchers.Main) { shared.connections[0].onBindingDied(shared.component) }
        attach(edge, "dead")
        await { shared.connections.size == 2 }
        withContext(Dispatchers.Main) {
            assertEquals(1, shared.unbinds.get())
            // The retired connection must not overwrite the current endpoint.
            shared.connections[0].onServiceConnected(
                shared.component,
                Supervisor(AtomicInteger(-100)),
            )
            shared.connect(1)
        }
        await { shared.calls.get() == 4 }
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
        val calls = AtomicInteger()
        private val supervisor = Supervisor(calls)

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

    private class Supervisor(private val calls: AtomicInteger) : ISupervisor.Stub() {
        override fun listContainers(): MutableList<ContainerInfo> {
            check(calls.get() >= 0) { "stale Binder used" }
            calls.incrementAndGet()
            return mutableListOf()
        }
        override fun createContainer(params: ContainerParams): IContainer =
            error("Unexpected create")
        override fun getContainer(containerId: String): IContainer? = error("Unexpected get")
        override fun listPlatforms(): MutableList<String> = error("Unexpected listPlatforms")
        override fun features(): ParcelProtobufMessage<Features> = error("Unexpected features")
        override fun listWorkers(): MutableList<WorkerInfo> = error("Unexpected listWorkers")
        override fun stopWorker(id: WorkerId): Unit = error("Unexpected stopWorker")
        override fun plugin(name: String): IBinder = error("Unexpected plugin")
    }
}
