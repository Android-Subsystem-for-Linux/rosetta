package com.github.asl.startup

import android.annotation.SuppressLint
import com.github.asl.startup.coroutines.BlockingMainCoroutineDispatcher
import com.github.asl.startup.coroutines.MainDispatcherInterceptor
import com.github.asl.startup.coroutines.RootContext
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.coroutines.ContinuationInterceptor
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.MainCoroutineDispatcher
import kotlinx.coroutines.Runnable
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class AntiDeadlockCoroutineTest {
    private class TrapMainDispatcher(
        private val isImmediate: Boolean = false,
        private val dispatched: AtomicBoolean = AtomicBoolean(false),
    ) : MainCoroutineDispatcher() {
        override val immediate: MainCoroutineDispatcher = if (isImmediate) {
            this
        } else {
            TrapMainDispatcher(isImmediate = true, dispatched = dispatched)
        }

        override fun isDispatchNeeded(context: CoroutineContext): Boolean = !isImmediate

        override fun dispatch(context: CoroutineContext, block: Runnable) {
            dispatched.set(true)
        }
    }

    @Test
    fun firstHopInterceptionInterceptsMainDispatcherImmediatelyWhenAddedTogether() {
        val trapDispatched = AtomicBoolean(false)
        val trapMain = TrapMainDispatcher(dispatched = trapDispatched)
        val mainThread = Thread.currentThread()

        val result = runBlocking(RootContext("boot", 1L)) {
            val eventLoop =
                requireNotNull(coroutineContext[ContinuationInterceptor]) as CoroutineDispatcher
            val interceptor = MainDispatcherInterceptor(
                mainEventLoopDispatcher = eventLoop,
                isMainThread = { Thread.currentThread() === mainThread },
            )
            val combined = coroutineContext + (interceptor + trapMain)
            val resolvedDispatcher = combined[ContinuationInterceptor]
            assertTrue(
                "Expected BlockingMainCoroutineDispatcher, got $resolvedDispatcher",
                resolvedDispatcher is BlockingMainCoroutineDispatcher,
            )
            withContext(interceptor + trapMain) {
                assertSame(mainThread, Thread.currentThread())
                "ok"
            }
        }

        assertEquals("ok", result)
        assertEquals(false, trapDispatched.get())
    }

    @Test
    fun ioToMainAndMainImmediateRoundTripsInsideTriggerBlockingNeverDeadlock() {
        val trapDispatched = AtomicBoolean(false)
        val trapMain = TrapMainDispatcher(dispatched = trapDispatched)
        val mainThreadRef = AtomicReference<Thread>()
        val ioThreadNameRef = AtomicReference<String>()
        val backOnMainThreadRef = AtomicReference<Thread>()
        val immediateOnMainThreadRef = AtomicReference<Thread>()

        val engine = TestEngineFixture.create(
            packageName = "com.example.app",
            currentProcess = "com.example.app",
        ) {
            mainThreadChecker { Thread.currentThread() === mainThreadRef.get() }

            task("hop_test") {
                execute {
                    val valueFromIo = withContext(Dispatchers.IO) {
                        ioThreadNameRef.set(Thread.currentThread().name)
                        delay(20)
                        withContext(trapMain) {
                            backOnMainThreadRef.set(Thread.currentThread())
                            delay(10)
                            "from-main"
                        }
                    }

                    withContext(trapMain.immediate) {
                        immediateOnMainThreadRef.set(Thread.currentThread())
                        "$valueFromIo+immediate"
                    }
                }
            }
        }

        val done = CountDownLatch(1)
        val statsRef = AtomicReference<StartupStats>()
        val errorRef = AtomicReference<Throwable>()
        val simulatedMain = Thread({
            mainThreadRef.set(Thread.currentThread())
            try {
                // Dedicated JVM thread acts as the simulated Android main thread for deadlock check.
                @SuppressLint("ThreadConstraint")
                val stats = engine.triggerBlocking(Triggers.STARTUP)
                statsRef.set(stats)
            } catch (t: Throwable) {
                errorRef.set(t)
            } finally {
                done.countDown()
            }
        }, "simulated-android-main")
        simulatedMain.start()

        assertTrue(
            "Deadlock detected: triggerBlocking did not complete in 5s",
            done.await(5, TimeUnit.SECONDS),
        )
        errorRef.get()?.let { throw it }

        val stats = statsRef.get()
        assertTrue(stats.isAllSucceeded)
        assertEquals(false, trapDispatched.get())
        assertSame(simulatedMain, backOnMainThreadRef.get())
        assertSame(simulatedMain, immediateOnMainThreadRef.get())
        assertTrue(ioThreadNameRef.get() != simulatedMain.name)
    }

    @Test
    fun concurrentTasksHoppingBackToMainInsideTriggerBlockingAllCompleteOnMainThread() {
        val trapMain = TrapMainDispatcher()
        val mainThread = Thread.currentThread()

        val engine = TestEngineFixture.create("com.example.app") {
            mainThreadChecker { Thread.currentThread() === mainThread }

            repeat(8) { index ->
                task("worker_$index") {
                    execute {
                        withContext(Dispatchers.Default) {
                            delay((index + 1) * 5L)
                            withContext(trapMain) {
                                assertSame(mainThread, Thread.currentThread())
                                index
                            }
                        }
                    }
                }
            }
        }

        val stats = engine.triggerBlocking(Triggers.STARTUP)
        assertEquals(8, stats.tasks.size)
        assertTrue(stats.isAllSucceeded)
    }

    @Test
    fun nestedAsyncAndAwaitAllInsideTriggerBlockingPreserveMainInterception() {
        val trapMain = TrapMainDispatcher()
        val mainThread = Thread.currentThread()

        val engine = TestEngineFixture.create("com.example.app") {
            mainThreadChecker { Thread.currentThread() === mainThread }

            task("nested") {
                execute {
                    withContext(Dispatchers.IO) {
                        val results = listOf(1, 2, 3).map { n ->
                            async(trapMain) {
                                assertSame(mainThread, Thread.currentThread())
                                n * 10
                            }
                        }.awaitAll()
                        assertEquals(listOf(10, 20, 30), results)
                    }
                }
            }
        }

        val stats = engine.triggerBlocking()
        assertTrue(stats.isAllSucceeded)
    }
}
