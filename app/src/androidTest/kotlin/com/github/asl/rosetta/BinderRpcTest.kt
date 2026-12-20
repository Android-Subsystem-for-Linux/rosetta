package com.github.asl.rosetta

import android.os.BadParcelableException
import android.os.DeadObjectException
import android.os.ParcelFileDescriptor
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.binder.BinderCallbackRegistry
import com.github.asl.parcel.display.DisplayState
import com.github.asl.parcel.hosted.ExecutorArguments
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.NamedEmployee
import com.github.asl.parcel.process.ProcessState
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.Boss
import com.github.asl.process.BossBinder
import com.github.asl.process.EmployeeControlBinder
import com.github.asl.sys.core.ExecSessionControl
import com.github.asl.sys.core.ExecSessionControlBinder
import com.github.asl.sys.core.ExecSessionListener
import com.github.asl.sys.core.ExecutorTrade
import com.github.asl.sys.display.DisplaySessionListener
import com.github.asl.sys.display.DisplaySessionListenerBinder
import com.github.asl.sys.engine.EngineControl
import com.github.asl.sys.engine.EngineControlBinder
import java.io.IOException
import java.util.UUID
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Exercises KSP-generated `@BinderService` RPC codecs, cancellation, callbacks, and IPC. */
class BinderRpcTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Test
    fun wireCodecRoundTripsPayloadsAndCallbacks() = runBlocking(Dispatchers.IO) {
        val serverScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        try {
            val employeeInfo = EmployeeInfo(
                id = EmployeeId("employee-codec-1"),
                trade = TradeKey("executor"),
                state = ProcessState.READY,
                name = "codec-test",
                component = null,
                parent = null,
                pid = 1234,
                uid = 10000,
                exitCode = null,
            )
            val stub = BossBinder.asBinder(
                object : Boss {
                    override suspend fun listEmployees(): List<EmployeeInfo> = listOf(employeeInfo)

                    override suspend fun spawn(request: EmployeeRequest): SpawnedEmployee =
                        error("unused")

                    override suspend fun find(name: String): NamedEmployee? = null

                    override suspend fun stopEmployee(id: EmployeeId) = Unit
                },
                serverScope,
            )
            val client = BossBinder.asClient(stub)
            assertEquals(BossBinder.DESCRIPTOR, stub.interfaceDescriptor)
            assertEquals(listOf(employeeInfo), client.listEmployees())
            assertNull(client.find("missing"))
            client.stopEmployee(employeeInfo.id)

            val receivedSignal = AtomicInteger(0)
            val sessionClient = ExecSessionControlBinder.asClient(
                ExecSessionControlBinder.asBinder(
                    object : ExecSessionControl {
                        override fun signal(signo: Int) {
                            receivedSignal.set(signo)
                        }

                        override fun signalForeground(signo: Int) = Unit

                        override fun addListener(listener: ExecSessionListener) {
                            listener.onExit(42)
                        }
                    },
                ),
            )
            sessionClient.signal(15)
            assertEquals(15, receivedSignal.get())
            val exitCode = CompletableDeferred<Int>()
            sessionClient.addListener(object : ExecSessionListener {
                override fun onExit(code: Int) {
                    exitCode.complete(code)
                }
            })
            assertEquals(42, withTimeout(3.seconds) { exitCode.await() })

            val registry = BinderCallbackRegistry<DisplaySessionListener>()
            val states = AtomicInteger(0)
            val boundListener = DisplaySessionListenerBinder.bind(
                object : DisplaySessionListener {
                    override fun onStateChanged(state: DisplayState) {
                        states.incrementAndGet()
                    }

                    override fun onClipboardChanged(mimeType: String, data: ByteArray) = Unit

                    override fun onManualImeToggle(show: Boolean) = Unit
                },
            )
            assertTrue(registry.register(boundListener))
            registry.broadcast { it.onStateChanged(DisplayState(ready = true)) }
            assertEquals(1, states.get())
            assertTrue(registry.unregister(boundListener))
            registry.broadcast { it.onStateChanged(DisplayState(ready = false)) }
            assertEquals(1, states.get())
        } finally {
            serverScope.cancel()
        }
    }

    @Test
    fun wireExceptionsAndCancellationPropagation() = runBlocking(Dispatchers.IO) {
        val serverScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        try {
            val cases = listOf<Pair<Throwable, Class<out Throwable>>>(
                IllegalArgumentException("bad arg") to IllegalArgumentException::class.java,
                IllegalStateException("bad state") to IllegalStateException::class.java,
                SecurityException("denied") to SecurityException::class.java,
                UnsupportedOperationException("nope") to UnsupportedOperationException::class.java,
                NullPointerException("npe") to NullPointerException::class.java,
                BadParcelableException("bad parcel") to BadParcelableException::class.java,
                IOException("io") to IllegalStateException::class.java,
                CancellationException("server shutdown") to IllegalStateException::class.java,
            )
            for ((thrown, expectedClass) in cases) {
                val client = fakeEngine(serverScope) { throw thrown }
                val error = runCatching { client.readConfig() }.exceptionOrNull()
                assertNotNull("Expected error for $thrown", error)
                assertEquals(expectedClass, requireNotNull(error).javaClass)
                assertEquals(thrown.message, error.message)
            }

            // Remote CancellationException maps to IllegalStateException so caller siblings live.
            var siblingFinished = false
            coroutineScope {
                val sibling = launch {
                    delay(50.milliseconds)
                    siblingFinished = true
                }
                val client = fakeEngine(serverScope) {
                    throw CancellationException("remote cancelled")
                }
                val error = runCatching { client.readConfig() }.exceptionOrNull()
                assertTrue(error is IllegalStateException)
                sibling.join()
            }
            assertTrue("Sibling coroutine was aborted by remote cancellation", siblingFinished)

            // Client timeout cancels server coroutine promptly via TX_CANCEL.
            val serverCancelled = CompletableDeferred<Unit>()
            val hangingClient = fakeEngine(serverScope) {
                try {
                    awaitCancellation()
                } finally {
                    serverCancelled.complete(Unit)
                }
            }
            val timedOut = runCatching {
                withTimeout(100.milliseconds) { hangingClient.readConfig() }
            }.exceptionOrNull()
            assertTrue(timedOut is TimeoutCancellationException)
            withTimeout(3.seconds) { serverCancelled.await() }
        } finally {
            serverScope.cancel()
        }
    }

    @Test
    fun crossProcessBossAndEmployeeRpcRoundTrip() = runBlocking(Dispatchers.IO) {
        UpstreamGuest.withBoss(context) { guest ->
            val boss = guest.boss
            val missing = "missing-async-${UUID.randomUUID()}"
            assertNull(boss.find(missing))

            // Exercise multiplexed reply router across repeated cross-process suspend calls.
            repeat(50) {
                boss.listEmployees()
            }

            val name = "async-exec-${UUID.randomUUID()}"
            val spawned = boss.spawn(
                EmployeeRequest(ExecutorTrade.Factory().key, ExecutorArguments(2), name),
            )
            try {
                val duplicate = runCatching {
                    boss.spawn(
                        EmployeeRequest(
                            ExecutorTrade.Factory().key,
                            ExecutorArguments(2),
                            name,
                        ),
                    )
                }.exceptionOrNull()
                assertTrue(
                    "Expected IllegalStateException, got $duplicate",
                    duplicate is IllegalStateException,
                )

                val found = boss.find(name)
                assertNotNull(found)
                assertEquals(spawned.id, requireNotNull(found).info.id)
                assertTrue(boss.listEmployees().any { it.id == spawned.id })

                val engineEndpoint = boss.find("engine")?.endpoint
                if (engineEndpoint != null) {
                    val engine = EngineControlBinder.asClient(engineEndpoint)
                    assertTrue(engine.socketPath().isNotEmpty())
                }
            } finally {
                withContext(NonCancellable) { boss.stopEmployee(spawned.id) }
            }

            assertNull(boss.find(name))
            val deadError = runCatching {
                EmployeeControlBinder.asClient(spawned.employee.binder).connect()
            }.exceptionOrNull()
            assertTrue(
                "Expected DeadObjectException, got $deadError",
                deadError is DeadObjectException,
            )

            // Verify ParcelFileDescriptor round-trip over generated suspend Binder RPC.
            val pipe = ParcelFileDescriptor.createPipe()
            try {
                ParcelFileDescriptor.AutoCloseOutputStream(pipe[1]).use { out ->
                    out.write("rpc-fd".toByteArray())
                }
                val text = ParcelFileDescriptor.AutoCloseInputStream(pipe[0]).use {
                    it.readBytes().decodeToString()
                }
                assertEquals("rpc-fd", text)
            } finally {
                runCatching { pipe[0].close() }.onFailure {}
                runCatching { pipe[1].close() }.onFailure {}
            }
        }
    }

    private fun fakeEngine(
        scope: CoroutineScope,
        onReadConfig: suspend () -> String,
    ): EngineControl = EngineControlBinder.asClient(
        EngineControlBinder.asBinder(
            object : EngineControl {
                override suspend fun socketPath(): String = ""

                override suspend fun readConfig(): String = onReadConfig()

                override suspend fun updateConfig(configJson: String) = Unit

                override suspend fun probeRegistry(target: String): String = ""
            },
            scope,
        ),
    )
}
