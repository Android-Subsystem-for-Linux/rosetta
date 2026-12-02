package com.github.rosetta.app

import android.content.ComponentName
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.ProviderInfo
import android.net.Uri
import android.os.Looper
import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.core.ISupervisor
import com.github.rosetta.core.SupervisorService
import com.github.rosetta.core.parcel.NamedWorker
import com.github.rosetta.core.parcel.SpawnedWorker
import com.github.rosetta.core.parcel.WorkerId
import com.github.rosetta.core.parcel.WorkerInfo
import com.github.rosetta.core.parcel.WorkerRequest
import com.github.rosetta.core.runsc.RunscEdgeProto
import com.github.rosetta.devtools.DevToolsProvider
import java.io.File
import java.io.FileNotFoundException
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
class DevToolsBindingTest {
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
        val authority = "${app.packageName}.devtools"
        val providers = mutableListOf<DevToolsProvider>()
        val complete = File(app.cacheDir, "runsc-binding-$prefix.done")
        complete.delete()
        suspend fun provider(context: BindingContext): DevToolsProvider =
            withContext(Dispatchers.Main) {
                DevToolsProvider().also {
                    it.attachInfo(context, ProviderInfo())
                    providers += it
                }
            }
        fun attach(provider: DevToolsProvider, label: String) {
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

    private fun verifyAttachInputs(provider: DevToolsProvider, authority: String, port: Int) {
        fun uri(
            port: String? = null,
            token: String? = null,
            path: String? = null,
            extra: String? = null,
        ): Uri {
            val target =
                path ?: "/attach" + (port?.let { "/$it" } ?: "") + (token?.let { "/$it" } ?: "")
            return Uri.Builder().scheme("content").authority(authority).path(target)
                .apply { if (extra != null) appendQueryParameter("obsolete", extra) }
                .build()
        }
        val invalid = listOf(
            uri(token = "missing-port"),
            uri(port = port.toString()),
            uri(port = "65536", token = "bad-port"),
            uri(port = port.toString(), token = ""),
            uri(port = port.toString(), token = "extra-argument", extra = "obsolete"),
            uri(path = "/attach2/$port/token"),
            uri(path = "/attach//$port/token"),
            uri(path = "/attach/$port/token/extra"),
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

            for (path in listOf(
                "/host/../devtools",
                "/host/other",
                "/host/devtools/extra",
                "/host/darwin-arm64",
                "/host/darwin-arm64/devtools",
                "/host/linux-amd64/devtools",
                "/host/windows-amd64/devtools",
            )) {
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

    // `/help` 是给 adb 使用者的说明：两条可读路径与各自的用法都要出现。
    @Test
    fun helpDescribesBothReadablePaths() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val authority = "${app.packageName}.devtools"
        val provider = withContext(Dispatchers.Main) {
            DevToolsProvider().also { it.attachInfo(app, ProviderInfo()) }
        }
        fun uri(path: String): Uri =
            Uri.Builder().scheme("content").authority(authority).path(path).build()
        try {
            val descriptor = provider.openFile(uri("/help"), "r")
            val text = ParcelFileDescriptor.AutoCloseInputStream(descriptor)
                .use { it.readBytes().decodeToString() }
            assertTrue(text, text.contains("/host/devtools"))
            assertTrue(text, text.contains("/attach/"))
            assertTrue(text, text.contains("content://$authority/host/devtools"))
            for (path in listOf("/help/extra", "/help/")) {
                val failure = runCatching { provider.openFile(uri(path), "r") }.exceptionOrNull()
                assertTrue("$path was accepted", failure is IllegalArgumentException)
            }
        } finally {
            withContext(NonCancellable + Dispatchers.Main) { provider.shutdown() }
        }
    }

    private fun attachUri(authority: String, port: Int, token: String): Uri = Uri.Builder()
        .scheme("content")
        .authority(authority)
        .path("/attach/$port/$token")
        .build()

    private fun readAttachResult(descriptor: ParcelFileDescriptor): RunscEdgeProto.AttachResult {
        val bytes = ParcelFileDescriptor.AutoCloseInputStream(descriptor).use { it.readBytes() }
        return RunscEdgeProto.AttachResult.parseFrom(bytes)
    }

    private suspend fun verifySharedBinding(
        edge: DevToolsProvider,
        shared: BindingContext,
        attach: (DevToolsProvider, String) -> Unit,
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
        override fun listWorkers(): MutableList<WorkerInfo> {
            check(calls.get() >= 0) { "stale Binder used" }
            calls.incrementAndGet()
            return mutableListOf()
        }
        override fun spawn(request: WorkerRequest): SpawnedWorker = error("Unexpected spawn")
        override fun find(name: String): NamedWorker? = error("Unexpected find")
        override fun stopWorker(id: WorkerId): Unit = error("Unexpected stopWorker")
    }
}
