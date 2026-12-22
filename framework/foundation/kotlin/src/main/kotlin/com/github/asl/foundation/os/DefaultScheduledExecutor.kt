package com.github.asl.foundation.os

import java.util.concurrent.AbstractExecutorService
import java.util.concurrent.Callable
import java.util.concurrent.Delayed
import java.util.concurrent.Executor
import java.util.concurrent.FutureTask
import java.util.concurrent.RunnableScheduledFuture
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.asExecutor

/**
 * Process-wide [ScheduledExecutorService] that schedules delays on [QueuedWork.handler] and
 * dispatches execution onto [Dispatchers.Default].
 */
object DefaultScheduledExecutor : AbstractExecutorService(), ScheduledExecutorService {
    private const val NANOS_PER_MILLI = 1_000_000L
    private const val MAX_DELAY_MS = Long.MAX_VALUE / 2

    private val sequence = AtomicLong(0L)
    private val executor: Executor = Dispatchers.Default.asExecutor()

    override fun execute(command: Runnable) = executor.execute(command)

    override fun schedule(command: Runnable, delay: Long, unit: TimeUnit): ScheduledFuture<*> =
        enqueue(
            ScheduledTask<Any?>(
                command,
                null,
                triggerTime(delay, unit),
                0L,
                sequence.getAndIncrement(),
            ),
            toDelayMillis(delay, unit),
        )

    override fun <V> schedule(
        callable: Callable<V>,
        delay: Long,
        unit: TimeUnit,
    ): ScheduledFuture<V> = enqueue(
        ScheduledTask(callable, triggerTime(delay, unit), sequence.getAndIncrement()),
        toDelayMillis(delay, unit),
    )

    override fun scheduleAtFixedRate(
        command: Runnable,
        initialDelay: Long,
        period: Long,
        unit: TimeUnit,
    ): ScheduledFuture<*> {
        require(period > 0L) { "period must be positive: $period" }
        return enqueue(
            ScheduledTask<Any?>(
                command,
                null,
                triggerTime(initialDelay, unit),
                unit.toNanos(period),
                sequence.getAndIncrement(),
            ),
            toDelayMillis(initialDelay, unit),
        )
    }

    override fun scheduleWithFixedDelay(
        command: Runnable,
        initialDelay: Long,
        delay: Long,
        unit: TimeUnit,
    ): ScheduledFuture<*> {
        require(delay > 0L) { "delay must be positive: $delay" }
        return enqueue(
            ScheduledTask<Any?>(
                command,
                null,
                triggerTime(initialDelay, unit),
                -unit.toNanos(delay),
                sequence.getAndIncrement(),
            ),
            toDelayMillis(initialDelay, unit),
        )
    }

    // Process-wide shared scheduler (same no-op shutdown contract as ForkJoinPool.commonPool()).
    override fun shutdown() = Unit

    override fun shutdownNow(): MutableList<Runnable> = ArrayList()

    override fun isShutdown(): Boolean = false

    override fun isTerminated(): Boolean = false

    override fun awaitTermination(timeout: Long, unit: TimeUnit): Boolean = false

    private fun <V> enqueue(task: ScheduledTask<V>, delayMs: Long): ScheduledFuture<V> {
        task.schedule(delayMs)
        return task
    }

    private fun triggerTime(delay: Long, unit: TimeUnit): Long =
        System.nanoTime() + unit.toNanos(delay.coerceAtLeast(0L))

    private fun toDelayMillis(delay: Long, unit: TimeUnit): Long {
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

    private class ScheduledTask<V> :
        FutureTask<V>,
        RunnableScheduledFuture<V> {
        private val periodNanos: Long
        private val sequenceNumber: Long

        @Volatile
        private var triggerTimeNanos: Long

        private val dispatch = Runnable {
            if (!isCancelled) {
                executor.execute(this)
            }
        }

        constructor(callable: Callable<V>, triggerTimeNanos: Long, sequenceNumber: Long) :
            super(callable) {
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

        fun schedule(delayMs: Long) {
            if (isCancelled) return
            if (delayMs <= 0L) {
                executor.execute(this)
            } else {
                QueuedWork.handler.postDelayed(dispatch, delayMs.coerceAtMost(MAX_DELAY_MS))
                if (isCancelled) QueuedWork.handler.removeCallbacks(dispatch)
            }
        }

        override fun run() {
            if (!isPeriodic) {
                super.run()
            } else if (super.runAndReset()) {
                val now = System.nanoTime()
                val nextDelayMs = if (periodNanos > 0L) {
                    triggerTimeNanos += periodNanos
                    toDelayMillis(triggerTimeNanos - now, TimeUnit.NANOSECONDS)
                } else {
                    val delayNanos = -periodNanos
                    triggerTimeNanos = now + delayNanos
                    toDelayMillis(delayNanos, TimeUnit.NANOSECONDS)
                }
                schedule(nextDelayMs)
            }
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
                QueuedWork.handler.removeCallbacks(dispatch)
            }
            return cancelled
        }
    }
}
