package com.github.asl.binder

import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CancellableContinuation
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertSame
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class BinderReplyRouterTest {
    private class TrackedResource : AutoCloseable {
        val closeCount = AtomicInteger(0)

        override fun close() {
            closeCount.incrementAndGet()
        }
    }

    @Test
    fun completeReplyClosesResourceWhenCancelledBeforeReplyArrives() = runTest {
        var captured: CancellableContinuation<TrackedResource>? = null
        val job = launch {
            suspendCancellableCoroutine<TrackedResource> { cont -> captured = cont }
        }
        runCurrent()
        val cont = checkNotNull(captured)

        job.cancel()
        runCurrent()

        val resource = TrackedResource()
        BinderReplyRouter.completeReply(cont, Result.success(resource))
        assertEquals(1, resource.closeCount.get())
    }

    @Test
    fun completeReplyClosesResourceWhenCancelledWhileDispatchIsQueued() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        var captured: CancellableContinuation<Array<TrackedResource>>? = null
        val job = launch(dispatcher) {
            suspendCancellableCoroutine<Array<TrackedResource>> { cont -> captured = cont }
        }
        runCurrent()
        val cont = checkNotNull(captured)

        val first = TrackedResource()
        val second = TrackedResource()
        // Resume on a paused dispatcher so cancellation races before the coroutine executes.
        BinderReplyRouter.completeReply(cont, Result.success(arrayOf(first, second)))
        job.cancel()
        runCurrent()

        assertEquals(1, first.closeCount.get())
        assertEquals(1, second.closeCount.get())
    }

    @Test
    fun completeReplyPreservesResourceForNormalCompletionAndClosesIterableOnCancel() = runTest {
        var normalCont: CancellableContinuation<TrackedResource>? = null
        var received: TrackedResource? = null
        val normalJob = launch {
            received = suspendCancellableCoroutine { cont -> normalCont = cont }
        }
        runCurrent()

        val okResource = TrackedResource()
        BinderReplyRouter.completeReply(checkNotNull(normalCont), Result.success(okResource))
        normalJob.join()
        assertNotNull(received)
        assertSame(okResource, received)
        assertEquals(0, okResource.closeCount.get())

        var listCont: CancellableContinuation<List<TrackedResource>>? = null
        val cancelledJob = launch {
            suspendCancellableCoroutine<List<TrackedResource>> { cont -> listCont = cont }
        }
        runCurrent()
        cancelledJob.cancel()
        runCurrent()

        val leaked = listOf(TrackedResource(), TrackedResource())
        BinderReplyRouter.completeReply(checkNotNull(listCont), Result.success(leaked))
        assertEquals(listOf(1, 1), leaked.map { it.closeCount.get() })
    }
}
