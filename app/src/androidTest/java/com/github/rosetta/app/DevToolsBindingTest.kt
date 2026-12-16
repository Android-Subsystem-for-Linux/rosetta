package com.github.rosetta.app

import android.content.ComponentName
import android.content.Context
import android.content.ContextWrapper
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.ProviderInfo
import android.net.Uri
import android.os.Binder
import android.os.Bundle
import android.os.Looper
import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.binder.BinderRpc
import com.github.rosetta.devtools.AttachResult
import com.github.rosetta.devtools.DevToolsExtensions
import com.github.rosetta.devtools.DevToolsProvider
import com.github.rosetta.devtools.DisplayExtension
import com.github.rosetta.devtools.DisplayExtensionBinder
import com.github.rosetta.devtools.SupervisorConnector
import com.github.rosetta.worker.SupervisorService
import java.io.FileNotFoundException
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

/** Drives [DevToolsProvider] inputs/downloads and [SupervisorConnector] SDK callbacks directly. */
class DevToolsBindingTest {
    @Test
    fun sharedBindingReconnectionAndRejectedAttempts() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val authority = "${app.packageName}.devtools"
        val provider = withContext(Dispatchers.Main) {
            DevToolsProvider().also { it.attachInfo(app, ProviderInfo()) }
        }
        val connectors = mutableListOf<Pair<CoroutineScope, SupervisorConnector>>()

        fun connector(context: BindingContext): SupervisorConnector {
            val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
            return SupervisorConnector(
                context,
                scope,
                probeTimeout = 80.milliseconds,
                rebindTimeout = 250.milliseconds,
            ).also { connectors += scope to it }
        }
        try {
            verifyAttachInputs(provider, authority)
            verifyWarmAndColdSharedBinding(::connector, app)
            verifyRejectedAndTerminalBindings(::connector, app)
        } finally {
            connectors.forEach { (scope, conn) ->
                conn.close()
                scope.cancel()
            }
            withContext(NonCancellable + Dispatchers.Main) { provider.shutdown() }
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

    @Test
    fun extensionPointCallRegistrationAndLifecycle() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val provider = withContext(Dispatchers.Main) {
            DevToolsProvider().also { it.attachInfo(app, ProviderInfo()) }
        }
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        try {
            val unknownError = runCatching {
                provider.call("unknown_method", "display", Bundle.EMPTY)
            }.exceptionOrNull()
            assertTrue(
                "expected UnsupportedOperationException, got $unknownError",
                unknownError is UnsupportedOperationException,
            )

            val missingArgsError = runCatching {
                provider.call(DevToolsProvider.METHOD_REGISTER, null, Bundle.EMPTY)
            }.exceptionOrNull()
            assertTrue(
                "expected IllegalArgumentException, got $missingArgsError",
                missingArgsError is IllegalArgumentException,
            )

            val lastOpen = AtomicReference<Pair<String, String>?>(null)
            val closes = AtomicInteger(0)
            val firstStub = DisplayExtensionBinder.asBinder(
                object : DisplayExtension {
                    override suspend fun open(containerId: String, containerName: String) {
                        require(containerId.isNotBlank()) { "missing containerId" }
                        lastOpen.set(containerId to containerName)
                    }

                    override suspend fun close() {
                        closes.incrementAndGet()
                    }
                },
                scope,
            )
            val registerReply = provider.call(
                DevToolsProvider.METHOD_REGISTER,
                DisplayExtension.POINT.id,
                Bundle(1).apply { putBinder(DevToolsProvider.EXTRA_BINDER, firstStub) },
            )
            val providerToken =
                requireNotNull(registerReply.getBinder(DevToolsProvider.EXTRA_PROVIDER))
            assertTrue(providerToken.pingBinder())

            // Reject a conflicting Binder interface under an already-occupied extension point.
            val mismatchError = runCatching {
                provider.call(
                    DevToolsProvider.METHOD_REGISTER,
                    DisplayExtension.POINT.id,
                    Bundle(1).apply {
                        putBinder(DevToolsProvider.EXTRA_BINDER, Binder("com.example.Other"))
                    },
                )
            }.exceptionOrNull()
            assertTrue(
                "expected IllegalArgumentException, got $mismatchError",
                mismatchError is IllegalArgumentException,
            )

            val resolvedFirst = requireNotNull(provider.findExtension(DisplayExtension.POINT))
            resolvedFirst.open("cid-1", "desktop")
            assertEquals("cid-1" to "desktop", lastOpen.get())
            resolvedFirst.close()
            assertEquals(1, closes.get())
            val invalidOpen = runCatching { resolvedFirst.open("", "") }.exceptionOrNull()
            assertTrue(
                "expected IllegalArgumentException, got $invalidOpen",
                invalidOpen is IllegalArgumentException,
            )

            // Activity recreation order: new registration arrives before old registration closes.
            val secondOpens = AtomicInteger(0)
            val secondStub = DisplayExtensionBinder.asBinder(
                object : DisplayExtension {
                    override suspend fun open(containerId: String, containerName: String) {
                        secondOpens.incrementAndGet()
                    }

                    override suspend fun close() = Unit
                },
                scope,
            )
            provider.call(
                DevToolsProvider.METHOD_REGISTER,
                DisplayExtension.POINT.id,
                Bundle(1).apply { putBinder(DevToolsProvider.EXTRA_BINDER, secondStub) },
            )
            provider.call(
                DevToolsProvider.METHOD_UNREGISTER,
                DisplayExtension.POINT.id,
                Bundle(1).apply { putBinder(DevToolsProvider.EXTRA_BINDER, firstStub) },
            )
            requireNotNull(provider.findExtension(DisplayExtension.POINT)).open("cid-2", "")
            assertEquals(1, secondOpens.get())

            provider.call(
                DevToolsProvider.METHOD_UNREGISTER,
                DisplayExtension.POINT.id,
                Bundle(1).apply { putBinder(DevToolsProvider.EXTRA_BINDER, secondStub) },
            )
            assertNull(provider.findExtension(DisplayExtension.POINT))

            // Shutdown clears active extensions and rejects subsequent registrations.
            provider.call(
                DevToolsProvider.METHOD_REGISTER,
                DisplayExtension.POINT.id,
                Bundle(1).apply { putBinder(DevToolsProvider.EXTRA_BINDER, firstStub) },
            )
            withContext(Dispatchers.Main) { provider.shutdown() }
            assertNull(provider.findExtension(DisplayExtension.POINT))
            val afterShutdown = runCatching {
                provider.call(
                    DevToolsProvider.METHOD_REGISTER,
                    DisplayExtension.POINT.id,
                    Bundle(1).apply { putBinder(DevToolsProvider.EXTRA_BINDER, firstStub) },
                )
            }.exceptionOrNull()
            assertTrue(
                "expected IllegalStateException, got $afterShutdown",
                afterShutdown is IllegalStateException,
            )
        } finally {
            scope.cancel()
            withContext(NonCancellable + Dispatchers.Main) { provider.shutdown() }
        }
    }

    @Test
    fun crossProcessExtensionRegistrationOverUnstableClient() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        val noop = object : DisplayExtension {
            override suspend fun open(containerId: String, containerName: String) = Unit

            override suspend fun close() = Unit
        }
        try {
            val stub = DisplayExtensionBinder.asBinder(noop, scope)
            val authority = DevToolsProvider.authority(app)
            val client = requireNotNull(
                app.contentResolver.acquireUnstableContentProviderClient(authority),
            ) { "Failed to connect to $authority" }
            client.use { provider ->
                val reply = provider.call(
                    DevToolsProvider.METHOD_REGISTER,
                    DisplayExtension.POINT.id,
                    Bundle(1).apply { putBinder(DevToolsProvider.EXTRA_BINDER, stub) },
                )
                val token = reply?.getBinder(DevToolsProvider.EXTRA_PROVIDER)
                assertNotNull("Expected provider token from :supervisor", token)
                assertTrue(requireNotNull(token).pingBinder())
                provider.call(
                    DevToolsProvider.METHOD_UNREGISTER,
                    DisplayExtension.POINT.id,
                    Bundle(1).apply { putBinder(DevToolsProvider.EXTRA_BINDER, stub) },
                )
            }

            // Exercise the high-level DevToolsExtensions facade and idempotent close.
            val handle = DevToolsExtensions.register(app, DisplayExtension.POINT, noop, scope)
            delay(100.milliseconds)
            handle.close()
            handle.close()
        } finally {
            scope.cancel()
        }
    }

    private fun verifyAttachInputs(provider: DevToolsProvider, authority: String) {
        for (path in listOf(
            "/attach/65536/bad-port",
            "/attach/1234/token/extra",
            "/attach/1234/",
        )) {
            val uri = Uri.Builder().scheme("content").authority(authority).path(path).build()
            val reply = readAttachResult(provider.openFile(uri, "r"))
            assertFalse("accepted $uri", reply.hasAccepted())
            assertTrue("expected error for $uri", reply.hasError())
        }
    }

    private suspend fun verifyWarmAndColdSharedBinding(
        newConnector: (BindingContext) -> SupervisorConnector,
        app: Context,
    ) = coroutineScope {
        // Warm path: onServiceConnected arrives within probeTimeout -> skips requestStart.
        val warmCtx = BindingContext(app)
        val warmConn = newConnector(warmCtx)
        val warmStarts = AtomicInteger()
        val warmCall = async(Dispatchers.IO) {
            warmConn.connect { warmStarts.incrementAndGet() }
        }
        await { warmCtx.connections.size == 1 }
        withContext(Dispatchers.Main) { warmCtx.connect(0) }
        assertSame(warmCtx.supervisor, BinderRpc.binderOf(warmCall.await()))
        assertEquals(0, warmStarts.get())

        // Cold path: two concurrent callers share one ServiceConnection and trigger start.
        val shared = BindingContext(app)
        val conn = newConnector(shared)
        val starts = AtomicInteger()
        val first = async(Dispatchers.IO) { conn.connect { starts.incrementAndGet() } }
        val second = async(Dispatchers.IO) { conn.connect { starts.incrementAndGet() } }
        await { starts.get() >= 1 }
        assertEquals(1, shared.connections.size)
        withContext(Dispatchers.Main) { shared.connect(0) }
        assertSame(shared.supervisor, BinderRpc.binderOf(first.await()))
        assertSame(shared.supervisor, BinderRpc.binderOf(second.await()))
        assertEquals(1, shared.connections.size)

        // onServiceDisconnected keeps the same ServiceConnection when redelivery arrives.
        withContext(Dispatchers.Main) {
            shared.connections[0].onServiceDisconnected(shared.component)
        }
        val reconnect = async(Dispatchers.IO) { conn.connect { starts.incrementAndGet() } }
        delay(20.milliseconds)
        withContext(Dispatchers.Main) {
            assertEquals(1, shared.connections.size)
            shared.connect(0)
        }
        assertSame(shared.supervisor, BinderRpc.binderOf(reconnect.await()))

        // onBindingDied unbinds the dead registration and opens a replacement; stale callbacks on
        // the retired connection must be ignored.
        withContext(Dispatchers.Main) { shared.connections[0].onBindingDied(shared.component) }
        val dead = async(Dispatchers.IO) { conn.connect { starts.incrementAndGet() } }
        await { shared.connections.size == 2 }
        withContext(Dispatchers.Main) {
            assertEquals(1, shared.unbinds.get())
            shared.connections[0].onServiceConnected(shared.component, Binder())
            shared.connect(1)
        }
        assertSame(shared.supervisor, BinderRpc.binderOf(dead.await()))

        // If onServiceDisconnected is never followed by redelivery, rebindTimeout unbinds the
        // stale connection and opens a fresh one.
        withContext(Dispatchers.Main) {
            shared.connections[1].onServiceDisconnected(shared.component)
        }
        val staleReconnect = async(Dispatchers.IO) { conn.connect { starts.incrementAndGet() } }
        await { shared.connections.size == 3 }
        withContext(Dispatchers.Main) {
            assertEquals(2, shared.unbinds.get())
            shared.connect(2)
        }
        assertSame(shared.supervisor, BinderRpc.binderOf(staleReconnect.await()))
    }

    private suspend fun verifyRejectedAndTerminalBindings(
        newConnector: (BindingContext) -> SupervisorConnector,
        app: Context,
    ) = coroutineScope {
        val rejected = BindingContext(app, rejectFirst = true)
        val rejectedConn = newConnector(rejected)
        val rejectedStarts = AtomicInteger()
        val retry =
            async(Dispatchers.IO) { rejectedConn.connect { rejectedStarts.incrementAndGet() } }
        await { rejected.connections.size == 2 }
        assertEquals(1, rejected.unbinds.get())
        assertEquals(0, rejectedStarts.get())
        withContext(Dispatchers.Main) { rejected.connect(1) }
        assertSame(rejected.supervisor, BinderRpc.binderOf(retry.await()))

        val denied = BindingContext(app, deny = true)
        val deniedError = runCatching { newConnector(denied).connect {} }.exceptionOrNull()
        assertTrue("expected SecurityException, got $deniedError", deniedError is SecurityException)
        assertEquals(1, denied.unbinds.get())

        val empty = BindingContext(app)
        val emptyConn = newConnector(empty)
        val nullPending =
            async(Dispatchers.IO) { runCatching { emptyConn.connect {} }.exceptionOrNull() }
        await { empty.connections.size == 1 }
        withContext(Dispatchers.Main) { empty.connections[0].onNullBinding(empty.component) }
        val nullError = nullPending.await()
        assertTrue(
            "expected IllegalStateException, got $nullError",
            nullError is IllegalStateException,
        )
        assertEquals(1, empty.unbinds.get())
    }

    private fun readAttachResult(descriptor: ParcelFileDescriptor): AttachResult {
        val bytes = ParcelFileDescriptor.AutoCloseInputStream(descriptor).use { it.readBytes() }
        return AttachResult.parseFrom(bytes)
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
        val supervisor = Binder()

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
}
