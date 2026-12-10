package com.github.rosetta.app

import android.os.Binder
import android.os.DeadObjectException
import android.os.IBinder
import android.os.IInterface
import android.os.Parcel
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import android.os.RemoteException
import androidx.test.platform.app.InstrumentationRegistry
import com.github.rosetta.proto.hosted.ExecutorReady
import com.github.rosetta.sys.core.ExecutorRole
import com.github.rosetta.sys.core.IEngine
import com.github.rosetta.sys.core.IExecSession
import com.github.rosetta.sys.core.IExecSessionListener
import com.github.rosetta.sys.core.parcel.ExecSessionRef
import com.github.rosetta.sys.core.socketPath
import com.github.rosetta.worker.connect
import com.github.rosetta.worker.find
import com.github.rosetta.worker.listWorkers
import com.github.rosetta.worker.parcel.AssetFileResult
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.ParcelableList
import com.github.rosetta.worker.parcel.ParcelableSlz
import com.github.rosetta.worker.parcel.SharedByteStream
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerRequest
import com.github.rosetta.worker.spawn
import com.github.rosetta.worker.stopWorker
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
    fun wireCodecRoundTripsParcelablePayloads() = runBlocking(Dispatchers.IO) {
        val serverScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        try {
            val target = DummyTarget()

            AsyncReply.awaitUnit(target) { reply ->
                AsyncReply.serveUnit(unparcel(reply), serverScope) {}
            }
            assertEquals(
                "rosetta",
                AsyncReply.await(target) { reply: AsyncReply<ParcelableSlz<String>> ->
                    unparcel(reply).serve(serverScope) { ParcelableSlz("rosetta") }
                }.payload,
            )
            assertArrayEquals(
                byteArrayOf(1, 2, 3, 4),
                AsyncReply.await(target) { reply: AsyncReply<ParcelableSlz<ByteArray>> ->
                    unparcel(reply).serve(serverScope) { ParcelableSlz(byteArrayOf(1, 2, 3, 4)) }
                }.payload,
            )
            val id = WorkerId("worker-codec-1")
            assertEquals(
                id,
                AsyncReply.await(target) { reply: AsyncReply<WorkerId> ->
                    unparcel(reply).serve(serverScope) { id }
                },
            )
            val idList = listOf(WorkerId("worker-codec-1"), WorkerId("worker-codec-2"))
            assertEquals(
                idList,
                AsyncReply.await(target) { reply: AsyncReply<ParcelableList<WorkerId>> ->
                    unparcel(reply).serve(serverScope) { ParcelableList(idList) }
                }.items,
            )
            val ready = ExecutorReady.newBuilder().setPid(1234).build()
            assertEquals(
                1234,
                ExecutorReady.parseFrom(
                    AsyncReply.await(target) { reply: AsyncReply<ParcelableSlz<ByteArray>> ->
                        unparcel(reply).serve(serverScope) { ParcelableSlz(ready.toByteArray()) }
                    }.payload,
                ).pid,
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

            val receivedSignal = AtomicInteger(0)
            val sessionStub = object : IExecSession.Stub() {
                override fun signal(signo: Int) {
                    receivedSignal.set(signo)
                }

                override fun signalForeground(signo: Int) = Unit

                override fun addListener(l: IExecSessionListener?) = Unit
            }
            val session = AsyncReply.await(target) { reply: AsyncReply<ExecSessionRef> ->
                unparcel(reply).serve(serverScope) { ExecSessionRef(sessionStub) }
            }.asSession()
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
                        AsyncReply.serveUnit(unparcel(reply), serverScope) { throw thrown }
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
                        AsyncReply.serveUnit(unparcel(reply), serverScope) {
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
                        AsyncReply.serveUnit(unparcel(reply), serverScope) {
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

            // 2. Closed server scope invokes onRejected once without entering block.
            val closedScope = CoroutineScope(SupervisorJob() + Dispatchers.IO).apply { cancel() }
            val closedRejected = AtomicInteger(0)
            val closedBlock = AtomicInteger(0)
            val closedError = runCatching {
                AsyncReply.awaitUnit(target) { reply ->
                    AsyncReply.serveUnit(
                        unparcel(reply),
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

            // 3. Late AssetFileResult produced after client cancellation closes its FD on server.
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
            val missingWorker = supervisor.find(missing)
            assertNull(missingWorker)

            val name = "async-exec-${UUID.randomUUID()}"
            val spawned = supervisor.spawn(
                WorkerRequest(ExecutorRole.Factory().key, ExecutorRole.Arguments(2), name),
            )
            try {
                // Duplicate top-level worker name propagates IllegalStateException across IPC.
                val duplicate = runCatching {
                    supervisor.spawn(
                        WorkerRequest(
                            ExecutorRole.Factory().key,
                            ExecutorRole.Arguments(2),
                            name,
                        ),
                    )
                }.exceptionOrNull()
                assertTrue(
                    "Expected IllegalStateException, got $duplicate",
                    duplicate is IllegalStateException,
                )

                val found = supervisor.find(name)
                assertNotNull(found)
                assertEquals(spawned.id, requireNotNull(found).info.id)
                assertTrue(
                    supervisor.listWorkers().items.any { it.id == spawned.id },
                )

                // Verify persistent IEngine async calls across processes when engine is ready.
                val engineWorker = supervisor.find("engine")
                val engineEndpoint = engineWorker?.endpoint
                if (engineEndpoint != null) {
                    val engine = IEngine.Stub.asInterface(engineEndpoint)
                    assertTrue(engine.socketPath().payload.isNotEmpty())
                }
            } finally {
                supervisor.stopWorker(spawned.id)
            }

            val gone = supervisor.find(name)
            assertNull(gone)
            // A stopped worker's IWorker Binder immediately fails with DeadObjectException.
            val deadError = runCatching {
                spawned.worker.service.connect()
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
    private fun <T : Parcelable?> unparcel(reply: AsyncReply<T>): AsyncReply<T> {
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
