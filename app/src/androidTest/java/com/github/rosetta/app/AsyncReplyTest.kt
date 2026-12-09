package com.github.rosetta.app

import android.os.Binder
import android.os.DeadObjectException
import android.os.IBinder
import android.os.IInterface
import android.os.Parcel
import android.os.ParcelFileDescriptor
import android.os.RemoteException
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.proto.hosted.ExecutorReady
import com.github.rosetta.sys.core.ExecutorRole
import com.github.rosetta.sys.core.IEngine
import com.github.rosetta.sys.core.IExecSession
import com.github.rosetta.sys.core.IExecSessionListener
import com.github.rosetta.sys.core.parcel.Envelope
import com.github.rosetta.worker.parcel.AssetFileResult
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.SharedByteStream
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerRequest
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
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Exercises AsyncReply wire encoding, cancellation, FD ownership, and cross-process Binder. */
class AsyncReplyTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Test
    fun wireCodecRoundTripsEverySupportedType() = runBlocking(Dispatchers.IO) {
        val serverScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        try {
            val target = DummyTarget()

            AsyncReply.awaitUnit(target) { reply ->
                unparcel(reply).serve(serverScope) {}
            }
            assertEquals(
                "rosetta",
                AsyncReply.await(target) { reply: AsyncReply<String> ->
                    unparcel(reply).serve(serverScope) { "rosetta" }
                },
            )
            assertEquals(
                42,
                AsyncReply.await(target) { reply: AsyncReply<Int> ->
                    unparcel(reply).serve(serverScope) { 42 }
                },
            )
            assertEquals(
                9_876_543_210L,
                AsyncReply.await(target) { reply: AsyncReply<Long> ->
                    unparcel(reply).serve(serverScope) { 9_876_543_210L }
                },
            )
            assertEquals(
                true,
                AsyncReply.await(target) { reply: AsyncReply<Boolean> ->
                    unparcel(reply).serve(serverScope) { true }
                },
            )
            assertArrayEquals(
                byteArrayOf(1, 2, 3, 4),
                AsyncReply.await(target) { reply: AsyncReply<ByteArray> ->
                    unparcel(reply).serve(serverScope) { byteArrayOf(1, 2, 3, 4) }
                },
            )
            val id = WorkerId("worker-codec-1")
            assertEquals(
                id,
                AsyncReply.await(target) { reply: AsyncReply<WorkerId> ->
                    unparcel(reply).serve(serverScope) { id }
                },
            )
            assertEquals(
                listOf(WorkerId("a"), WorkerId("b")),
                AsyncReply.await(target) { reply: AsyncReply<List<WorkerId>> ->
                    unparcel(reply).serve(serverScope) { listOf(WorkerId("a"), WorkerId("b")) }
                },
            )
            val ready = ExecutorReady.newBuilder().setPid(1234).build()
            assertEquals(
                1234,
                AsyncReply.await(target) { reply: AsyncReply<Envelope<ExecutorReady>> ->
                    unparcel(reply).serve(serverScope) { Envelope.of(ready) }
                }.parse(ExecutorReady.parser()).pid,
            )
            assertNull(
                AsyncReply.awaitOrNull(target) { reply: AsyncReply<WorkerId?> ->
                    unparcel(reply).serve(serverScope) { null }
                },
            )
            val nullRejection = runCatching {
                AsyncReply.await(target) { reply: AsyncReply<WorkerId> ->
                    @Suppress("UNCHECKED_CAST")
                    (unparcel(reply) as AsyncReply<WorkerId?>).serve(serverScope) { null }
                }
            }.exceptionOrNull()
            assertTrue(nullRejection is IllegalStateException)

            val unsupportedPayload = runCatching {
                AsyncReply.await(target) { reply: AsyncReply<Any> ->
                    unparcel(reply).serve(serverScope) { Any() }
                }
            }.exceptionOrNull()
            assertTrue(unsupportedPayload is IllegalArgumentException)

            val receivedSignal = AtomicInteger(0)
            val sessionStub = object : IExecSession.Stub() {
                override fun signal(signo: Int) {
                    receivedSignal.set(signo)
                }

                override fun signalForeground(signo: Int) = Unit

                override fun addListener(l: IExecSessionListener?) = Unit
            }
            val session = AsyncReply.await(
                target,
                IExecSession.Stub::asInterface,
            ) { reply: AsyncReply<IExecSession> ->
                unparcel(reply).serve(serverScope) { sessionStub }
            }
            session.signal(15)
            assertEquals(15, receivedSignal.get())

            // Verify ParcelFileDescriptor, AssetFileResult, and SharedByteStream FD transfer.
            val pipe = ParcelFileDescriptor.createPipe()
            try {
                ParcelFileDescriptor.AutoCloseOutputStream(pipe[1]).use { out ->
                    out.write("async-fd".toByteArray())
                }
                val transferred = AsyncReply.await(
                    target,
                ) { reply: AsyncReply<ParcelFileDescriptor> ->
                    unparcel(reply).serve(serverScope) { pipe[0] }
                }
                val text = ParcelFileDescriptor.AutoCloseInputStream(transferred).use {
                    it.readBytes().decodeToString()
                }
                assertEquals("async-fd", text)
            } finally {
                runCatching { pipe[0].close() }.onFailure {}
                runCatching { pipe[1].close() }.onFailure {}
            }

            val streamPipes = ParcelFileDescriptor.createPipe()
            val controlPipes = ParcelFileDescriptor.createPipe()
            try {
                val stream = AsyncReply.await(target) { reply: AsyncReply<SharedByteStream> ->
                    unparcel(reply).serve(serverScope) {
                        SharedByteStream(streamPipes[0], controlPipes[0], 4096, 1024)
                    }
                }
                stream.close()
            } finally {
                streamPipes.forEach { runCatching { it.close() }.onFailure {} }
                controlPipes.forEach { runCatching { it.close() }.onFailure {} }
            }
        } finally {
            serverScope.cancel()
        }
    }

    @Test
    fun wireExceptionsAndServerCancellationIsolation() = runBlocking(Dispatchers.IO) {
        val serverScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        try {
            val target = DummyTarget()
            val cases = listOf<Pair<Throwable, Class<out Throwable>>>(
                IllegalArgumentException("bad arg") to IllegalArgumentException::class.java,
                IllegalStateException("bad state") to IllegalStateException::class.java,
                SecurityException("denied") to SecurityException::class.java,
                UnsupportedOperationException("nope") to UnsupportedOperationException::class.java,
                NullPointerException("npe") to NullPointerException::class.java,
                DeadObjectException("gone") to DeadObjectException::class.java,
                RemoteException("remote") to RemoteException::class.java,
                IOException("io") to IllegalStateException::class.java,
                CancellationException("server shutdown") to IllegalStateException::class.java,
            )
            for ((thrown, expectedClass) in cases) {
                val error = runCatching {
                    AsyncReply.awaitUnit(target) { reply ->
                        unparcel(reply).serve(serverScope) { throw thrown }
                    }
                }.exceptionOrNull()
                assertNotNull("Expected error for $thrown", error)
                assertEquals(expectedClass, requireNotNull(error).javaClass)
                assertEquals(thrown.message, error.message)
            }

            // Server CancellationException must not abort a sibling coroutine in caller scope.
            var siblingFinished = false
            coroutineScope {
                val sibling = launch {
                    delay(50.milliseconds)
                    siblingFinished = true
                }
                val error = runCatching {
                    AsyncReply.awaitUnit(target) { reply ->
                        unparcel(reply).serve(serverScope) {
                            throw CancellationException("remote cancelled")
                        }
                    }
                }.exceptionOrNull()
                assertTrue(error is IllegalStateException)
                sibling.join()
            }
            assertTrue("Sibling coroutine was aborted by remote cancellation", siblingFinished)
        } finally {
            serverScope.cancel()
        }
    }

    @Test
    fun cancellationPropagatesAndReleasesResources() = runBlocking(Dispatchers.IO) {
        val serverScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        try {
            val target = DummyTarget()

            // 1. Client timeout cancels server coroutine promptly.
            val serverCancelled = CompletableDeferred<Unit>()
            val timedOut = runCatching {
                withTimeout(100.milliseconds) {
                    AsyncReply.awaitUnit(target) { reply ->
                        unparcel(reply).serve(serverScope) {
                            try {
                                awaitCancellation()
                            } finally {
                                serverCancelled.complete(Unit)
                            }
                        }
                    }
                }
            }.exceptionOrNull()
            assertTrue(timedOut is TimeoutCancellationException)
            withTimeout(3.seconds) { serverCancelled.await() }

            // 2. Rejected validation invokes onRejected once without entering block.
            val rejectedCount = AtomicInteger(0)
            val blockCount = AtomicInteger(0)
            val denied = runCatching {
                AsyncReply.awaitUnit(target) { reply ->
                    unparcel(reply).serve(
                        serverScope,
                        validateCaller = { throw SecurityException("wrong uid") },
                        onRejected = { rejectedCount.incrementAndGet() },
                    ) {
                        blockCount.incrementAndGet()
                    }
                }
            }.exceptionOrNull()
            assertTrue(denied is SecurityException)
            assertEquals(1, rejectedCount.get())
            assertEquals(0, blockCount.get())

            // 3. Closed server scope invokes onRejected once without entering block.
            val closedScope = CoroutineScope(SupervisorJob() + Dispatchers.IO).apply { cancel() }
            val closedRejected = AtomicInteger(0)
            val closedBlock = AtomicInteger(0)
            val closedError = runCatching {
                AsyncReply.awaitUnit(target) { reply ->
                    unparcel(reply).serve(
                        closedScope,
                        onRejected = { closedRejected.incrementAndGet() },
                    ) {
                        closedBlock.incrementAndGet()
                    }
                }
            }.exceptionOrNull()
            assertTrue(closedError is IllegalStateException)
            assertEquals(1, closedRejected.get())
            assertEquals(0, closedBlock.get())

            // 4. Late AssetFileResult produced after client cancellation closes its FD on server.
            val pipe = ParcelFileDescriptor.createPipe()
            val releaseGate = CompletableDeferred<Unit>()
            val serverProduced = CompletableDeferred<Unit>()
            try {
                val job = launch {
                    AsyncReply.await(target) { reply: AsyncReply<AssetFileResult> ->
                        unparcel(reply).serve(serverScope) {
                            // Ignore cancellation intentionally to test late-return FD cleanup.
                            withContext(NonCancellable) { releaseGate.await() }
                            serverProduced.complete(Unit)
                            AssetFileResult(pipe[1], 0)
                        }
                    }
                }
                delay(30.milliseconds)
                job.cancel()
                releaseGate.complete(Unit)
                withTimeout(3.seconds) { serverProduced.await() }
                // Because pipe[1] is closed by AsyncReply's cleanup, reading pipe[0] hits EOF (-1).
                val eof = withTimeout(3.seconds) {
                    ParcelFileDescriptor.AutoCloseInputStream(pipe[0]).use { it.read() }
                }
                assertEquals(-1, eof)
            } finally {
                runCatching { pipe[0].close() }.onFailure {}
                runCatching { pipe[1].close() }.onFailure {}
            }
        } finally {
            serverScope.cancel()
        }
    }

    @Test
    fun crossProcessSupervisorAndWorkerAsyncRoundTrip() = runBlocking(Dispatchers.IO) {
        UpstreamGuest.withSupervisor(context) { guest ->
            val supervisor = guest.supervisor
            val missing = "missing-async-${UUID.randomUUID()}"
            val missingWorker = AsyncReply.awaitOrNull(supervisor) { find(missing, it) }
            assertNull(missingWorker)

            val name = "async-exec-${UUID.randomUUID()}"
            val spawned = AsyncReply.await(supervisor) {
                spawn(
                    WorkerRequest(ExecutorRole.Factory().key, ExecutorRole.Arguments(2), name),
                    it,
                )
            }
            try {
                // Duplicate top-level worker name propagates IllegalStateException across IPC.
                val duplicate = runCatching {
                    AsyncReply.await(supervisor) {
                        spawn(
                            WorkerRequest(
                                ExecutorRole.Factory().key,
                                ExecutorRole.Arguments(2),
                                name,
                            ),
                            it,
                        )
                    }
                }.exceptionOrNull()
                assertTrue(
                    "Expected IllegalStateException, got $duplicate",
                    duplicate is IllegalStateException,
                )

                val found = AsyncReply.awaitOrNull(supervisor) { find(name, it) }
                assertNotNull(found)
                assertEquals(spawned.id, requireNotNull(found).info.id)
                assertTrue(
                    AsyncReply.await(supervisor) { listWorkers(it) }.any { it.id == spawned.id },
                )

                // Verify persistent IEngine async calls across processes when engine is ready.
                val engineWorker = AsyncReply.awaitOrNull(supervisor) { find("engine", it) }
                val engineEndpoint = engineWorker?.endpoint
                if (engineEndpoint != null) {
                    val engine = IEngine.Stub.asInterface(engineEndpoint)
                    assertTrue(AsyncReply.await(engine) { socketPath(it) }.isNotEmpty())
                }
            } finally {
                AsyncReply.awaitUnit(supervisor) { stopWorker(spawned.id, it) }
            }

            val gone = AsyncReply.awaitOrNull(supervisor) { find(name, it) }
            assertNull(gone)
            // A stopped worker's IWorker Binder immediately fails with DeadObjectException.
            val deadError = runCatching {
                AsyncReply.await(spawned.worker.service) { connect(it) }
            }.exceptionOrNull()
            assertTrue(
                "Expected DeadObjectException, got $deadError",
                deadError is DeadObjectException,
            )
        }
    }

    private class DummyTarget : IInterface {
        private val binder = Binder()

        override fun asBinder(): IBinder = binder
    }

    /** Round-trips [reply] through a real Android Parcel so serve() takes the wire Binder path. */
    @Suppress("UNCHECKED_CAST") // Preserves the test's compile-time type T across Parcel erasure.
    private fun <T> unparcel(reply: AsyncReply<T>): AsyncReply<T> {
        val parcel = Parcel.obtain()
        return try {
            reply.writeToParcel(parcel, 0)
            parcel.setDataPosition(0)
            AsyncReply.CREATOR.createFromParcel(parcel) as AsyncReply<T>
        } finally {
            parcel.recycle()
        }
    }
}
