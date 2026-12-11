package com.github.rosetta.app

import android.os.Binder
import android.os.DeadObjectException
import android.os.IBinder
import android.os.IInterface
import android.os.Parcel
import android.os.ParcelFileDescriptor
import android.os.Parcelable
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
import com.github.rosetta.worker.parcel.ParcelCancellableContinuation
import com.github.rosetta.worker.parcel.ParcelUnit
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
import kotlin.coroutines.resumeWithException
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.cancel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Exercises ParcelCancellableContinuation wire encoding, cancellation, and cross-process IPC. */
class ParcelCancellableContinuationTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Test
    fun wireCodecRoundTripsParcelablePayloads() = runBlocking(Dispatchers.IO) {
        val serverScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        try {
            val target = DummyTarget()

            assertEquals(ParcelUnit, dispatch(target, serverScope) { ParcelUnit })
            assertEquals(
                "rosetta",
                dispatch(target, serverScope) { ParcelableSlz("rosetta") }.payload,
            )
            assertArrayEquals(
                byteArrayOf(1, 2, 3, 4),
                dispatch(target, serverScope) { ParcelableSlz(byteArrayOf(1, 2, 3, 4)) }.payload,
            )
            val id = WorkerId("worker-codec-1")
            assertEquals(id, dispatch(target, serverScope) { id })

            val idList = listOf(WorkerId("worker-codec-1"), WorkerId("worker-codec-2"))
            assertEquals(
                idList,
                dispatch(target, serverScope) { ParcelableList(idList) }.items,
            )
            val ready = ExecutorReady.newBuilder().setPid(1234).build()
            assertEquals(
                1234,
                ExecutorReady.parseFrom(
                    dispatch(target, serverScope) { ParcelableSlz(ready.toByteArray()) }.payload,
                ).pid,
            )
            assertNull(dispatch<WorkerId?>(target, serverScope) { null })

            val receivedSignal = AtomicInteger(0)
            val sessionStub = object : IExecSession.Stub() {
                override fun signal(signo: Int) {
                    receivedSignal.set(signo)
                }

                override fun signalForeground(signo: Int) = Unit

                override fun addListener(l: IExecSessionListener?) = Unit
            }
            val session = dispatch(target, serverScope) { ExecSessionRef(sessionStub) }.asSession()
            session.signal(15)
            assertEquals(15, receivedSignal.get())

            val pipe = ParcelFileDescriptor.createPipe()
            try {
                ParcelFileDescriptor.AutoCloseOutputStream(pipe[1]).use { out ->
                    out.write("async-fd".toByteArray())
                }
                val transferred = dispatch(target, serverScope) { pipe[0] }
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
                val stream = dispatch(target, serverScope) {
                    SharedByteStream(streamPipes[0], controlPipes[0], 4096, 1024)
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
    fun wireExceptionsAndCancellationPropagation() = runBlocking(Dispatchers.IO) {
        val serverScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
        try {
            val target = DummyTarget()
            val cases = listOf<Pair<Throwable, Class<out Throwable>>>(
                IllegalArgumentException("bad arg") to IllegalArgumentException::class.java,
                IllegalStateException("bad state") to IllegalStateException::class.java,
                SecurityException("denied") to SecurityException::class.java,
                UnsupportedOperationException("nope") to UnsupportedOperationException::class.java,
                NullPointerException("npe") to NullPointerException::class.java,
                IOException("io") to IllegalStateException::class.java,
                CancellationException("server shutdown") to IllegalStateException::class.java,
            )
            for ((thrown, expectedClass) in cases) {
                val error = runCatching {
                    dispatch<ParcelUnit>(target, serverScope) { throw thrown }
                }.exceptionOrNull()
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
                val error = runCatching {
                    dispatch<ParcelUnit>(target, serverScope) {
                        throw CancellationException("remote cancelled")
                    }
                }.exceptionOrNull()
                assertTrue(error is IllegalStateException)
                sibling.join()
            }
            assertTrue("Sibling coroutine was aborted by remote cancellation", siblingFinished)

            // Client timeout cancels server coroutine promptly.
            val serverCancelled = CompletableDeferred<Unit>()
            val timedOut = runCatching {
                withTimeout(100.milliseconds) {
                    dispatch<ParcelUnit>(target, serverScope) {
                        try {
                            awaitCancellation()
                        } finally {
                            serverCancelled.complete(Unit)
                        }
                    }
                }
            }.exceptionOrNull()
            assertTrue(timedOut is TimeoutCancellationException)
            withTimeout(3.seconds) { serverCancelled.await() }
        } finally {
            serverScope.cancel()
        }
    }

    @Test
    fun crossProcessSupervisorAndWorkerAsyncRoundTrip() = runBlocking(Dispatchers.IO) {
        UpstreamGuest.withSupervisor(context) { guest ->
            val supervisor = guest.supervisor
            val missing = "missing-async-${UUID.randomUUID()}"
            assertNull(supervisor.find(missing))

            val name = "async-exec-${UUID.randomUUID()}"
            val spawned = supervisor.spawn(
                WorkerRequest(ExecutorRole.Factory().key, ExecutorRole.Arguments(2), name),
            )
            try {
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
                assertTrue(supervisor.listWorkers().items.any { it.id == spawned.id })

                val engineEndpoint = supervisor.find("engine")?.endpoint
                if (engineEndpoint != null) {
                    val engine = IEngine.Stub.asInterface(engineEndpoint)
                    assertTrue(engine.socketPath().payload.isNotEmpty())
                }
            } finally {
                supervisor.stopWorker(spawned.id)
            }

            assertNull(supervisor.find(name))
            val deadError = runCatching {
                spawned.worker.service.connect()
            }.exceptionOrNull()
            assertTrue(
                "Expected DeadObjectException, got $deadError",
                deadError is DeadObjectException,
            )
        }
    }

    private suspend fun <T : Parcelable?> dispatch(
        target: IInterface,
        serverScope: CoroutineScope,
        block: suspend () -> T,
    ): T = suspendCancellableCoroutine { clientCont ->
        val remote = unparcel(ParcelCancellableContinuation(clientCont, target))
        val job = serverScope.launch {
            remote.resumeWith(runCatching { block() })
        }
        job.invokeOnCompletion { cause ->
            if (cause != null) remote.resumeWithException(cause)
        }
        remote.invokeOnCancellation { job.cancel() }
    }

    private class DummyTarget : IInterface {
        private val binder = Binder()

        override fun asBinder(): IBinder = binder
    }

    @Suppress("UNCHECKED_CAST") // Preserves the test's compile-time type T across Parcel erasure.
    private fun <T : Parcelable?> unparcel(
        cont: ParcelCancellableContinuation<T>,
    ): ParcelCancellableContinuation<T> {
        val parcel = Parcel.obtain()
        return try {
            cont.writeToParcel(parcel, 0)
            parcel.setDataPosition(0)
            ParcelCancellableContinuation.CREATOR.createFromParcel(parcel)
                as ParcelCancellableContinuation<T>
        } finally {
            parcel.recycle()
        }
    }
}
