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
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class BinderReplyRouterTest {
    @Test
    fun completeReplyClosesAutoCloseableWhenCancelledBeforeDispatch() = runTest {
        val dispatcher = StandardTestDispatcher(testScheduler)
        var captured: CancellableContinuation<AutoCloseable>? = null
        val job = launch(dispatcher) {
            suspendCancellableCoroutine<AutoCloseable> { cont -> captured = cont }
        }
        runCurrent()

        val closeCount = AtomicInteger(0)
        val resource = AutoCloseable { closeCount.incrementAndGet() }
        BinderReplyRouter.completeReply(checkNotNull(captured), Result.success(resource))
        job.cancel()
        runCurrent()

        assertEquals(1, closeCount.get())
    }
}
