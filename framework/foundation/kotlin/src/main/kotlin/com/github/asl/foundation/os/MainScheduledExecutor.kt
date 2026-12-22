package com.github.asl.foundation.os

import android.os.Handler
import android.os.Looper
import java.util.Timer
import java.util.TimerTask
import java.util.concurrent.AbstractExecutorService
import java.util.concurrent.Callable
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Delayed
import java.util.concurrent.Executor
import java.util.concurrent.FutureTask
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.RunnableScheduledFuture
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.asExecutor

/**
 * Reusable [ScheduledExecutorService] backed by the process main-thread async [Handler] for timer
 * scheduling and [Dispatchers.Default] (via [executor]) for task execution.
 *
 * Delayed callbacks never execute user code on the main thread: the main [Handler] only hands ready
 * tasks off to [executor], avoiding dedicated timer threads while preserving full
 * [ScheduledExecutorService] semantics and scoped [shutdown] / [shutdownNow] lifecycles. Under
 * host JVM unit tests where [Looper.getMainLooper] is unavailable, timers fall back lazily to a
 * shared daemon [Timer].
 */
class MainScheduledExecutor internal constructor(
    private val timer: DelayTimer,
    private val executor: Executor,
) : AbstractExecutorService(),
    ScheduledExecutorService {
    constructor(
        executor: Executor = Dispatchers.Default.asExecutor(),
    ) : this(DefaultDelayTimer, executor)

    internal fun interface DelayTimer {
        fun schedule(delayMs: Long, action: Runnable): () -> Unit
    }

    private val stateLock = Any()
    private val pendingTasks = LinkedHashSet<ScheduledTask<*>>()
    private val terminatedLatch = CountDownLatch(1)
    private var state = STATE_RUNNING
    private var runningCount = 0

    override fun execute(command: Runnable) {
        synchronized(stateLock) {
            if (state != STATE_RUNNING) {
                throw RejectedExecutionException("MainScheduledExecutor is shut down")
            }
            runningCount++
        }
        try {
            executor.execute {
                try {
                    command.run()
                } finally {
                    onExecutionFinished()
                }
            }
        } catch (error: Throwable) {
            onExecutionFinished()
            throw error
        }
    }

    override fun schedule(command: Runnable, delay: Long, unit: TimeUnit): ScheduledFuture<*> =
        enqueue(
            task = ScheduledTask<Any?>(
                runnable = command,
                result = null,
                triggerTimeNanos = triggerTimeAfter(delay, unit),
                periodNanos = 0L,
                sequenceNumber = nextSequence.getAndIncrement(),
            ),
            delayMs = toDelayMillis(delay, unit),
        )

    override fun <V> schedule(
        callable: Callable<V>,
        delay: Long,
        unit: TimeUnit,
    ): ScheduledFuture<V> = enqueue(
        task = ScheduledTask(
            callable = callable,
            triggerTimeNanos = triggerTimeAfter(delay, unit),
            sequenceNumber = nextSequence.getAndIncrement(),
        ),
        delayMs = toDelayMillis(delay, unit),
    )

    override fun scheduleAtFixedRate(
        command: Runnable,
        initialDelay: Long,
        period: Long,
        unit: TimeUnit,
    ): ScheduledFuture<*> {
        require(period > 0L) { "period must be positive: $period" }
        val periodNanos = unit.toNanos(period)
        return enqueue(
            task = ScheduledTask<Any?>(
                runnable = command,
                result = null,
                triggerTimeNanos = triggerTimeAfter(initialDelay, unit),
                periodNanos = periodNanos,
                sequenceNumber = nextSequence.getAndIncrement(),
            ),
            delayMs = toDelayMillis(initialDelay, unit),
        )
    }

    override fun scheduleWithFixedDelay(
        command: Runnable,
        initialDelay: Long,
        delay: Long,
        unit: TimeUnit,
    ): ScheduledFuture<*> {
        require(delay > 0L) { "delay must be positive: $delay" }
        val delayNanos = unit.toNanos(delay)
        return enqueue(
            task = ScheduledTask<Any?>(
                runnable = command,
                result = null,
                triggerTimeNanos = triggerTimeAfter(initialDelay, unit),
                periodNanos = -delayNanos,
                sequenceNumber = nextSequence.getAndIncrement(),
            ),
            delayMs = toDelayMillis(initialDelay, unit),
        )
    }

    override fun shutdown() {
        val periodicToCancel = synchronized(stateLock) {
            if (state == STATE_RUNNING) {
                state = STATE_SHUTDOWN
            }
            val periodic = pendingTasks.filter { it.isPeriodic }
            pendingTasks.removeAll(periodic.toSet())
            tryTerminateLocked()
            periodic
        }
        for (task in periodicToCancel) {
            task.disposeTimer()
        }
    }

    override fun shutdownNow(): MutableList<Runnable> {
        val cancelled = synchronized(stateLock) {
            if (state == STATE_RUNNING) {
                state = STATE_SHUTDOWN
            }
            val snapshot = pendingTasks.toList()
            pendingTasks.clear()
            tryTerminateLocked()
            snapshot
        }
        for (task in cancelled) {
            task.disposeTimer()
        }
        return ArrayList(cancelled)
    }

    override fun isShutdown(): Boolean = synchronized(stateLock) { state != STATE_RUNNING }

    override fun isTerminated(): Boolean = synchronized(stateLock) { state == STATE_TERMINATED }

    override fun awaitTermination(timeout: Long, unit: TimeUnit): Boolean =
        terminatedLatch.await(timeout, unit)

    private fun <V> enqueue(task: ScheduledTask<V>, delayMs: Long): ScheduledFuture<V> {
        val runImmediately = synchronized(stateLock) {
            if (state != STATE_RUNNING) {
                throw RejectedExecutionException("MainScheduledExecutor is shut down")
            }
            if (delayMs > 0L) {
                pendingTasks.add(task)
                false
            } else {
                runningCount++
                true
            }
        }
        if (runImmediately) {
            dispatchTaskToExecutor(task)
        } else {
            armTaskTimer(task, delayMs)
        }
        return task
    }

    private fun armTaskTimer(task: ScheduledTask<*>, delayMs: Long) {
        try {
            task.armTimer(delayMs)
        } catch (error: Throwable) {
            synchronized(stateLock) {
                pendingTasks.remove(task)
                tryTerminateLocked()
            }
            throw error
        }
    }

    private fun dispatchTaskToExecutor(task: ScheduledTask<*>) {
        try {
            executor.execute { runScheduledTask(task) }
        } catch (error: Throwable) {
            task.failDispatch(error)
            onExecutionFinished()
        }
    }

    private fun runScheduledTask(task: ScheduledTask<*>) {
        var nextDelayMs: Long? = null
        try {
            if (task.isPeriodic) {
                if (task.runPeriodicStep()) {
                    nextDelayMs = task.advancePeriodicTrigger()
                }
            } else {
                task.runOnce()
            }
        } finally {
            val rescheduleDelay = synchronized(stateLock) {
                runningCount--
                val candidate = nextDelayMs
                if (candidate != null && !task.isCancelled && state == STATE_RUNNING) {
                    if (candidate > 0L) {
                        pendingTasks.add(task)
                        candidate
                    } else {
                        runningCount++
                        0L
                    }
                } else {
                    tryTerminateLocked()
                    null
                }
            }
            if (rescheduleDelay != null) {
                if (rescheduleDelay > 0L) {
                    armTaskTimer(task, rescheduleDelay)
                } else {
                    dispatchTaskToExecutor(task)
                }
            }
        }
    }

    private fun onExecutionFinished() {
        synchronized(stateLock) {
            runningCount--
            tryTerminateLocked()
        }
    }

    private fun tryTerminateLocked() {
        if (state == STATE_SHUTDOWN && runningCount == 0 && pendingTasks.isEmpty()) {
            state = STATE_TERMINATED
            terminatedLatch.countDown()
        }
    }

    private inner class ScheduledTask<V> :
        FutureTask<V>,
        RunnableScheduledFuture<V> {
        private val periodNanos: Long
        private val sequenceNumber: Long

        @Volatile
        private var triggerTimeNanos: Long

        private val timerLock = Any()
        private var activeTrigger: Runnable? = null
        private var cancelPendingTimer: (() -> Unit)? = null
        private var timerDisposed = false

        constructor(
            callable: Callable<V>,
            triggerTimeNanos: Long,
            sequenceNumber: Long,
        ) : super(callable) {
            this.periodNanos = 0L
            this.triggerTimeNanos = triggerTimeNanos
            this.sequenceNumber = sequenceNumber
        }

        constructor(
            runnable: Runnable,
            result: V,
            triggerTimeNanos: Long,
            periodNanos: Long,
            sequenceNumber: Long,
        ) : super(runnable, result) {
            this.periodNanos = periodNanos
            this.triggerTimeNanos = triggerTimeNanos
            this.sequenceNumber = sequenceNumber
        }

        override fun isPeriodic(): Boolean = periodNanos != 0L

        override fun getDelay(unit: TimeUnit): Long =
            unit.convert(triggerTimeNanos - System.nanoTime(), TimeUnit.NANOSECONDS)

        override fun compareTo(other: Delayed): Int {
            if (other === this) return 0
            if (other is ScheduledTask<*>) {
                val diff = triggerTimeNanos - other.triggerTimeNanos
                return when {
                    diff < 0L -> -1
                    diff > 0L -> 1
                    sequenceNumber < other.sequenceNumber -> -1
                    else -> 1
                }
            }
            val diff = getDelay(TimeUnit.NANOSECONDS) - other.getDelay(TimeUnit.NANOSECONDS)
            return when {
                diff < 0L -> -1
                diff > 0L -> 1
                else -> 0
            }
        }

        override fun cancel(mayInterruptIfRunning: Boolean): Boolean {
            val cancelled = super.cancel(mayInterruptIfRunning)
            if (cancelled) {
                disposeTimer()
                synchronized(stateLock) {
                    pendingTasks.remove(this)
                    tryTerminateLocked()
                }
            }
            return cancelled
        }

        fun runOnce() {
            super.run()
        }

        fun runPeriodicStep(): Boolean = super.runAndReset()

        fun failDispatch(error: Throwable) {
            super.setException(error)
        }

        fun advancePeriodicTrigger(): Long {
            val now = System.nanoTime()
            return if (periodNanos > 0L) {
                triggerTimeNanos += periodNanos
                toDelayMillis(triggerTimeNanos - now, TimeUnit.NANOSECONDS)
            } else {
                val delayNanos = -periodNanos
                triggerTimeNanos = now + delayNanos
                toDelayMillis(delayNanos, TimeUnit.NANOSECONDS)
            }
        }

        fun armTimer(delayMs: Long) {
            val fired = AtomicBoolean(false)
            val trigger = object : Runnable {
                override fun run() {
                    if (!fired.compareAndSet(false, true)) return
                    synchronized(timerLock) {
                        if (activeTrigger === this) {
                            activeTrigger = null
                            cancelPendingTimer = null
                        }
                    }
                    onTimerFired()
                }
            }
            val armed = synchronized(timerLock) {
                if (timerDisposed || isCancelled) {
                    false
                } else {
                    activeTrigger = trigger
                    true
                }
            }
            if (!armed) return

            val cancelHandle = timer.schedule(delayMs, trigger)
            val cancelImmediately = synchronized(timerLock) {
                if (timerDisposed || isCancelled || activeTrigger !== trigger) {
                    true
                } else {
                    cancelPendingTimer = cancelHandle
                    false
                }
            }
            if (cancelImmediately) {
                cancelHandle()
            }
        }

        fun disposeTimer() {
            val handle = synchronized(timerLock) {
                timerDisposed = true
                activeTrigger = null
                val pending = cancelPendingTimer
                cancelPendingTimer = null
                pending
            }
            handle?.invoke()
        }

        private fun onTimerFired() {
            val shouldDispatch = synchronized(stateLock) {
                val removed = pendingTasks.remove(this)
                if (!removed || isCancelled || (isPeriodic && state != STATE_RUNNING)) {
                    tryTerminateLocked()
                    false
                } else {
                    runningCount++
                    true
                }
            }
            if (shouldDispatch) {
                dispatchTaskToExecutor(this)
            }
        }
    }

    private object DefaultDelayTimer : DelayTimer {
        private val delegate: DelayTimer by lazy {
            val mainLooper: Looper? = Looper.getMainLooper()
            if (mainLooper != null) {
                val handler = Handler.createAsync(mainLooper)
                DelayTimer { delayMs, action ->
                    val clamped = delayMs.coerceIn(0L, MAX_DELAY_MS)
                    handler.postDelayed(action, clamped)
                    return@DelayTimer { handler.removeCallbacks(action) }
                }
            } else {
                JvmFallbackTimer
            }
        }

        override fun schedule(delayMs: Long, action: Runnable): () -> Unit =
            delegate.schedule(delayMs, action)
    }

    private object JvmFallbackTimer : DelayTimer {
        private val timer = Timer("asl-main-scheduler-jvm", true)

        override fun schedule(delayMs: Long, action: Runnable): () -> Unit {
            val clamped = delayMs.coerceIn(0L, MAX_DELAY_MS)
            val task = object : TimerTask() {
                override fun run() {
                    action.run()
                }
            }
            timer.schedule(task, clamped)
            return { task.cancel() }
        }
    }

    private companion object {
        const val STATE_RUNNING = 0
        const val STATE_SHUTDOWN = 1
        const val STATE_TERMINATED = 2
        const val NANOS_PER_MILLI = 1_000_000L
        const val MAX_DELAY_MS = Long.MAX_VALUE / 2

        val nextSequence = AtomicLong(0L)

        fun triggerTimeAfter(delay: Long, unit: TimeUnit): Long =
            System.nanoTime() + unit.toNanos(delay.coerceAtLeast(0L))

        fun toDelayMillis(delay: Long, unit: TimeUnit): Long {
            if (delay <= 0L) return 0L
            val nanos = unit.toNanos(delay)
            if (nanos <= 0L) return 0L
            val millis = nanos / NANOS_PER_MILLI
            return if (nanos % NANOS_PER_MILLI != 0L && millis < Long.MAX_VALUE) {
                millis + 1L
            } else {
                millis
            }
        }
    }
}
