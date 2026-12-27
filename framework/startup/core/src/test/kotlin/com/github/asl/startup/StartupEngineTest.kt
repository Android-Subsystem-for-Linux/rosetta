package com.github.asl.startup

import com.github.asl.startup.process.ProcessMatcher
import com.github.asl.startup.task.TaskCompute
import com.github.asl.startup.task.TaskRegistration
import com.github.asl.startup.task.TaskTimeoutException
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class StartupEngineTest {
    @Test
    fun dagDependenciesExecuteInOrderAndRunIndependentBranchesInParallel() = runBlocking {
        val executionCount = AtomicInteger(0)
        val observedContext = CopyOnWriteArrayList<String>()

        lateinit var rootTask: TaskCompute<String>
        lateinit var branchA: TaskCompute<Int>
        lateinit var branchB: TaskCompute<Int>

        val engine = TestEngineFixture.create("com.example.app") {
            rootTask = task("root") {
                execute {
                    executionCount.incrementAndGet()
                    val name = StartupContext.currentTaskName()
                    val key = StartupContext.triggerKey()
                    observedContext.add("$name@$key")
                    "cfg"
                }
            }

            branchA = task("branchA", dependencies = listOf("root")) {
                val cfg = rootTask.invoke().result
                execute {
                    withContext(Dispatchers.IO) {
                        delay(80.milliseconds)
                        cfg.length + 10
                    }
                }
            }

            branchB = task("branchB", dependencies = listOf("root")) {
                val cfg = rootTask.invoke().result
                execute {
                    withContext(Dispatchers.IO) {
                        delay(80.milliseconds)
                        cfg.length + 20
                    }
                }
            }

            task("join", dependencies = listOf("branchA", "branchB")) {
                val a: Int
                val b: Int
                coroutineScope {
                    val da = async { branchA.invoke().result }
                    val db = async { branchB.invoke().result }
                    a = da.await()
                    b = db.await()
                }
                execute { a + b }
            }
        }

        val stats = engine.trigger(Triggers.STARTUP)
        assertTrue(stats.isAllSucceeded)
        assertEquals(4, stats.tasks.size)
        assertEquals(1, executionCount.get())
        assertEquals(listOf("root@${Triggers.STARTUP}"), observedContext.toList())
        assertEquals(36, engine.awaitTask<Int>("join"))
        assertEquals(36, engine.getCompletedOrNull<Int>("join"))
        assertTrue(
            "Expected parallel execution (< 150ms), took ${stats.totalTimeMillis}ms",
            stats.totalTimeMillis < 150L,
        )
    }

    @Test
    fun singleFlightCachingReusesResultsAcrossTriggersAndRecordsCachedStatus() = runBlocking {
        val runCounter = AtomicInteger(0)
        lateinit var sharedTask: TaskCompute<String>

        val engine = TestEngineFixture.create("com.example.app") {
            sharedTask = task(name = "shared", triggers = setOf("phase1", "phase2")) {
                execute { "run-${runCounter.incrementAndGet()}" }
            }
            task(
                name = "phase2_only",
                triggers = setOf("phase2"),
                dependencies = listOf("shared"),
            ) {
                val s = sharedTask.invoke().result
                execute { "$s:phase2" }
            }
        }

        val stats1 = engine.trigger("phase1")
        assertEquals(1, runCounter.get())
        assertEquals(TaskStatus.SUCCEEDED, stats1.tasks.single { it.name == "shared" }.status)

        val stats2 = engine.trigger("phase2")
        assertEquals(1, runCounter.get())
        assertEquals(TaskStatus.CACHED, stats2.tasks.single { it.name == "shared" }.status)
        assertEquals(TaskStatus.SUCCEEDED, stats2.tasks.single { it.name == "phase2_only" }.status)
        assertEquals("run-1:phase2", engine.awaitTask<String>("phase2_only"))
    }

    @Test
    fun onDemandTaskExecutesTransitivelyAndAppearsInTriggerStats() = runBlocking {
        val onDemandCount = AtomicInteger(0)
        lateinit var lazyDep: TaskCompute<String>

        val engine = TestEngineFixture.create("com.example.app") {
            lazyDep = task("lazy_dep", triggers = emptySet()) {
                execute {
                    onDemandCount.incrementAndGet()
                    "lazy-value"
                }
            }
            task("consumer", triggers = setOf("boot"), dependencies = listOf("lazy_dep")) {
                val v = lazyDep.invoke().result
                execute { "consumed:$v" }
            }
        }

        assertEquals(0, onDemandCount.get())

        val stats = engine.trigger("boot")
        assertEquals(1, onDemandCount.get())
        assertEquals(setOf("lazy_dep", "consumer"), stats.tasks.map { it.name }.toSet())
        assertEquals("consumed:lazy-value", engine.awaitTask<String>("consumer"))
    }

    @Test
    fun isolatePolicyIsolatesTaskFailureWithoutAbortingSiblingTasks() = runBlocking {
        val events = CopyOnWriteArrayList<String>()

        val engine = TestEngineFixture.create("com.example.app") {
            addListener(object : StartupListener {
                override fun onTaskComplete(trigger: String, record: TaskRecord) {
                    events.add("ok:${record.name}")
                }

                override fun onTaskFailed(trigger: String, record: TaskRecord, error: Throwable) {
                    events.add("fail:${record.name}:${record.status}")
                    throw RuntimeException("listener boom")
                }
            })

            task("healthy") {
                execute {
                    delay(30.milliseconds)
                    "good"
                }
            }

            task("broken_optional", failurePolicy = FailurePolicy.ISOLATE) {
                execute { throw IllegalStateException("non-critical failure") }
            }
        }

        val stats = engine.trigger(Triggers.STARTUP)
        assertFalse(stats.isAllSucceeded)
        assertEquals(1, stats.failedTasks.size)
        assertEquals("broken_optional", stats.failedTasks.single().name)
        assertEquals(TaskStatus.FAILED, stats.failedTasks.single().status)
        assertEquals("good", engine.awaitTask<String>("healthy"))
        assertTrue("ok:healthy" in events)
        assertTrue("fail:broken_optional:FAILED" in events)
    }

    @Test
    fun failFastPolicyAbortsBatchAndPropagatesException() = runBlocking {
        val completed = CopyOnWriteArrayList<StartupStats>()
        val engine = TestEngineFixture.create("com.example.app") {
            addListener(object : StartupListener {
                override fun onTriggerComplete(stats: StartupStats) {
                    completed.add(stats)
                }
            })
            task("critical", failurePolicy = FailurePolicy.FAIL_FAST) {
                execute { throw IllegalArgumentException("fatal init error") }
            }
        }

        try {
            engine.trigger(Triggers.STARTUP)
            fail("Expected IllegalArgumentException")
        } catch (e: IllegalArgumentException) {
            assertEquals("fatal init error", e.message)
        }
        assertEquals(1, completed.size)
        assertFalse(completed.single().isAllSucceeded)
    }

    @Test
    fun timeoutMsProducesTaskTimeoutExceptionAndTimedOutStatus() = runBlocking {
        val engine = TestEngineFixture.create("com.example.app") {
            task(
                name = "slow_optional",
                failurePolicy = FailurePolicy.ISOLATE,
                timeoutMs = 40L,
            ) {
                execute { delay(500.milliseconds) }
            }
        }

        val stats = engine.trigger(Triggers.STARTUP)
        val record = stats.tasks.single { it.name == "slow_optional" }
        assertEquals(TaskStatus.TIMED_OUT, record.status)
        assertTrue(record.error is TaskTimeoutException)
    }

    @Test
    fun retryOnFailureAllowsSubsequentRetryWhileDefaultMemoizesFailure() = runBlocking {
        val retryAttempts = AtomicInteger(0)
        val memoizedAttempts = AtomicInteger(0)

        val engine = TestEngineFixture.create("com.example.app") {
            task(
                name = "flaky",
                triggers = setOf("t1", "t2"),
                failurePolicy = FailurePolicy.ISOLATE,
                retryOnFailure = true,
            ) {
                execute {
                    if (retryAttempts.incrementAndGet() == 1) throw RuntimeException("transient")
                    "recovered"
                }
            }
            task(
                name = "permanent_fail",
                triggers = setOf("t1", "t2"),
                failurePolicy = FailurePolicy.ISOLATE,
                retryOnFailure = false,
            ) {
                execute {
                    memoizedAttempts.incrementAndGet()
                    throw RuntimeException("permanent")
                }
            }
        }

        val first = engine.trigger("t1")
        assertEquals(TaskStatus.FAILED, first.tasks.single { it.name == "flaky" }.status)
        assertEquals(TaskStatus.FAILED, first.tasks.single { it.name == "permanent_fail" }.status)

        val second = engine.trigger("t2")
        assertEquals(TaskStatus.SUCCEEDED, second.tasks.single { it.name == "flaky" }.status)
        assertEquals(TaskStatus.FAILED, second.tasks.single { it.name == "permanent_fail" }.status)
        assertEquals(2, retryAttempts.get())
        assertEquals(1, memoizedAttempts.get())
        assertEquals("recovered", engine.awaitTask<String>("flaky"))
    }

    @Test
    fun invalidateResetsTargetAndTransitiveDependentsWithoutTouchingUnrelatedOrLazyTasks() =
        runBlocking {
            val rootRuns = AtomicInteger(0)
            val midRuns = AtomicInteger(0)
            val leafRuns = AtomicInteger(0)
            val lazyInstantiated = AtomicInteger(0)

            lateinit var root: TaskCompute<Int>
            lateinit var mid: TaskCompute<Int>

            val engine = TestEngineFixture.create("com.example.app") {
                root = task("root") { execute { rootRuns.incrementAndGet() } }
                mid = task("mid", dependencies = listOf("root")) {
                    val r = root.invoke().result
                    execute { r * 10 + midRuns.incrementAndGet() }
                }
                task("leaf", dependencies = listOf("mid")) {
                    val m = mid.invoke().result
                    execute { m * 10 + leafRuns.incrementAndGet() }
                }
                register(
                    TaskRegistration(
                        name = "uninitialized_child",
                        triggers = emptySet(),
                        dependencies = listOf("mid"),
                        provider = {
                            lazyInstantiated.incrementAndGet()
                            TaskCompute("uninitialized_child") { execute { Unit } }
                        },
                    ),
                )
            }

            engine.trigger(Triggers.STARTUP)
            assertEquals(111, engine.getCompletedOrNull<Int>("leaf"))

            val invalidated = engine.invalidate("mid")
            assertEquals(setOf("mid", "leaf"), invalidated)
            assertEquals(0, lazyInstantiated.get())
            assertEquals(1, engine.getCompletedOrNull<Int>("root"))
            assertNull(engine.getCompletedOrNull<Int>("mid"))
            assertNull(engine.getCompletedOrNull<Int>("leaf"))

            assertEquals(122, engine.awaitTask<Int>("leaf"))
            assertEquals(1, rootRuns.get())
            assertEquals(2, midRuns.get())
            assertEquals(2, leafRuns.get())
        }

    @Test
    fun externalCancellationRollsTaskComputeBackToIdleAndActiveWaiterTakesOver() = runBlocking {
        val starts = AtomicInteger(0)
        val compute = TaskCompute("takeover") {
            execute {
                val attempt = starts.incrementAndGet()
                delay(if (attempt == 1) 200.milliseconds else 20.milliseconds)
                "attempt-$attempt"
            }
        }

        val firstJob = launch(Dispatchers.Default) { compute.invoke() }
        delay(25.milliseconds)
        val secondDeferred = async(Dispatchers.Default) { compute.invoke().result }
        delay(25.milliseconds)

        firstJob.cancel(CancellationException("caller cancelled"))
        assertEquals("attempt-2", secondDeferred.await())
        assertEquals(2, starts.get())
    }

    @Test
    fun internalWithTimeoutIsolatesFailureAndPreservesSingleFlightAndNoRetry() = runBlocking {
        val attempts = AtomicInteger(0)
        lateinit var internalTimeoutTask: TaskCompute<String>

        val engine = TestEngineFixture.create("com.example.app") {
            task("sibling") {
                execute {
                    delay(60.milliseconds)
                    "healthy"
                }
            }
            internalTimeoutTask = task(
                name = "internal_timeout",
                triggers = setOf("t1", "t2"),
                failurePolicy = FailurePolicy.ISOLATE,
                retryOnFailure = false,
            ) {
                execute {
                    attempts.incrementAndGet()
                    withTimeout(25.milliseconds) { delay(500.milliseconds) }
                    "unreachable"
                }
            }
        }

        val first = engine.trigger("t1")
        assertFalse(first.isAllSucceeded)
        val firstRecord = first.tasks.single { it.name == "internal_timeout" }
        assertEquals(TaskStatus.TIMED_OUT, firstRecord.status)
        assertTrue(firstRecord.error is TaskTimeoutException)
        assertTrue(firstRecord.error?.cause is TimeoutCancellationException)
        assertEquals("healthy", engine.awaitTask<String>("sibling"))
        assertEquals(1, attempts.get())

        // With retryOnFailure = false, subsequent trigger and direct invoke reuse cached failure.
        val second = engine.trigger("t2")
        val secondRecord = second.tasks.single { it.name == "internal_timeout" }
        assertEquals(TaskStatus.TIMED_OUT, secondRecord.status)
        assertEquals(1, attempts.get())

        try {
            internalTimeoutTask.invoke()
            fail("Expected cached TaskTimeoutException")
        } catch (e: TaskTimeoutException) {
            assertTrue(e.cause is TimeoutCancellationException)
        }
        assertEquals(1, attempts.get())
    }

    @Test
    fun externalWithTimeoutStillRollsTaskBackToIdleForActiveWaiter() = runBlocking {
        val starts = AtomicInteger(0)
        val compute = TaskCompute("external_timeout") {
            execute {
                val attempt = starts.incrementAndGet()
                delay(if (attempt == 1) 200.milliseconds else 20.milliseconds)
                "attempt-$attempt"
            }
        }

        val firstOutcome = async(Dispatchers.Default) {
            runCatching { withTimeout(50.milliseconds) { compute.invoke() } }.exceptionOrNull()
        }
        delay(20.milliseconds)
        val secondDeferred = async(Dispatchers.Default) { compute.invoke().result }

        assertTrue(firstOutcome.await() is TimeoutCancellationException)
        assertEquals("attempt-2", secondDeferred.await())
        assertEquals(2, starts.get())
    }

    @Test
    fun emptyOrUnknownTriggerReturnsEmptyStartupStatsSafely() = runBlocking {
        val engine = TestEngineFixture.create("com.example.app") {}
        val stats = engine.trigger("non_existent_trigger")
        assertTrue(stats.isAllSucceeded)
        assertTrue(stats.tasks.isEmpty())
    }

    @Test
    fun processMatcherSupportsMainSubProcessWildcardAndExactMatch() {
        val pkg = "com.example.app"
        assertTrue(ProcessMatcher.matches(setOf(Processes.MAIN), pkg, pkg))
        assertFalse(ProcessMatcher.matches(setOf(Processes.MAIN), pkg, "$pkg:daemon"))
        assertTrue(ProcessMatcher.matches(setOf("daemon"), pkg, "$pkg:daemon"))
        assertTrue(ProcessMatcher.matches(setOf(":daemon"), pkg, "$pkg:daemon"))
        assertFalse(ProcessMatcher.matches(setOf(":daemon"), pkg, pkg))
        assertTrue(ProcessMatcher.matches(setOf(Processes.ALL), pkg, pkg))
        assertTrue(ProcessMatcher.matches(setOf(Processes.ALL), pkg, "$pkg:daemon"))
        assertTrue(ProcessMatcher.matches(setOf(Processes.ALL), pkg, "com.other.proc"))
        assertTrue(ProcessMatcher.matches(setOf("com.other.proc"), pkg, "com.other.proc"))
        assertFalse(ProcessMatcher.matches(emptySet(), pkg, pkg))
    }

    @Test
    fun multiProcessEngineFiltersTasksAndNeverInstantiatesIneligibleTasks() = runBlocking {
        val mainOnlyInstantiated = AtomicInteger(0)
        val daemonInstantiated = AtomicInteger(0)

        val engine = TestEngineFixture.create(
            packageName = "com.example.app",
            currentProcess = "com.example.app:daemon",
        ) {
            register(
                TaskRegistration(
                    name = "main_only",
                    triggers = setOf(Triggers.STARTUP),
                    processes = setOf(Processes.MAIN),
                    provider = {
                        mainOnlyInstantiated.incrementAndGet()
                        TaskCompute("main_only") { execute { Unit } }
                    },
                ),
            )
            register(
                TaskRegistration(
                    name = "daemon_task",
                    triggers = setOf(Triggers.STARTUP),
                    processes = setOf(":daemon"),
                    provider = {
                        daemonInstantiated.incrementAndGet()
                        TaskCompute("daemon_task") { execute { Unit } }
                    },
                ),
            )
        }

        val stats = engine.trigger(Triggers.STARTUP)
        assertEquals(0, mainOnlyInstantiated.get())
        assertEquals(1, daemonInstantiated.get())
        assertEquals(listOf("daemon_task"), stats.tasks.map { it.name })
        assertNotNull(stats.toSummaryString())
    }
}
