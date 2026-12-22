package com.github.asl.grpcjsb

import java.util.concurrent.Callable
import java.util.concurrent.Delayed
import java.util.concurrent.Future
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Lightweight coroutine-backed [ScheduledExecutorService] implementing only the subset needed by
 * `io.grpc.Context.CancellableContext.withDeadlineAfter`, avoiding dedicated timer threads.
 */
internal class CoroutineDeadlineScheduler : ScheduledExecutorService {
    private val scopeJob = SupervisorJob()
    private val scope = CoroutineScope(scopeJob + Dispatchers.Default)

    @Volatile
    private var shutDown = false

    override fun schedule(command: Runnable, delay: Long, unit: TimeUnit): ScheduledFuture<*> {
        val delayMs = unit.toMillis(delay).coerceAtLeast(0L)
        val deadlineNanos = System.nanoTime() + unit.toNanos(delay.coerceAtLeast(0L))
        val job = scope.launch {
            if (delayMs > 0L) delay(delayMs.milliseconds)
            command.run()
        }
        return JobScheduledFuture(job, deadlineNanos)
    }

    override fun shutdown() {
        shutDown = true
        scopeJob.cancel()
    }

    override fun shutdownNow(): MutableList<Runnable> {
        shutdown()
        return ArrayList()
    }

    override fun isShutdown(): Boolean = shutDown

    override fun isTerminated(): Boolean = shutDown

    override fun awaitTermination(timeout: Long, unit: TimeUnit): Boolean = shutDown

    override fun execute(command: Runnable) {
        scope.launch { command.run() }
    }

    override fun <V> schedule(
        callable: Callable<V>,
        delay: Long,
        unit: TimeUnit,
    ): ScheduledFuture<V> = throw UnsupportedOperationException("Not used by gRPC deadlines")

    override fun scheduleAtFixedRate(
        command: Runnable,
        initialDelay: Long,
        period: Long,
        unit: TimeUnit,
    ): ScheduledFuture<*> = throw UnsupportedOperationException("Not used by gRPC deadlines")

    override fun scheduleWithFixedDelay(
        command: Runnable,
        initialDelay: Long,
        delay: Long,
        unit: TimeUnit,
    ): ScheduledFuture<*> = throw UnsupportedOperationException("Not used by gRPC deadlines")

    override fun <T> submit(task: Callable<T>): Future<T> =
        throw UnsupportedOperationException("Not used by gRPC deadlines")

    override fun <T> submit(task: Runnable, result: T): Future<T> =
        throw UnsupportedOperationException("Not used by gRPC deadlines")

    override fun submit(task: Runnable): Future<*> =
        throw UnsupportedOperationException("Not used by gRPC deadlines")

    override fun <T> invokeAll(tasks: MutableCollection<out Callable<T>>): MutableList<Future<T>> =
        throw UnsupportedOperationException("Not used by gRPC deadlines")

    override fun <T> invokeAll(
        tasks: MutableCollection<out Callable<T>>,
        timeout: Long,
        unit: TimeUnit,
    ): MutableList<Future<T>> = throw UnsupportedOperationException("Not used by gRPC deadlines")

    override fun <T> invokeAny(tasks: MutableCollection<out Callable<T>>): T =
        throw UnsupportedOperationException("Not used by gRPC deadlines")

    override fun <T> invokeAny(
        tasks: MutableCollection<out Callable<T>>,
        timeout: Long,
        unit: TimeUnit,
    ): T = throw UnsupportedOperationException("Not used by gRPC deadlines")

    private class JobScheduledFuture(private val job: Job, private val deadlineNanos: Long) :
        ScheduledFuture<Unit> {
        override fun getDelay(unit: TimeUnit): Long =
            unit.convert(deadlineNanos - System.nanoTime(), TimeUnit.NANOSECONDS)

        override fun compareTo(other: Delayed): Int =
            getDelay(TimeUnit.NANOSECONDS).compareTo(other.getDelay(TimeUnit.NANOSECONDS))

        override fun cancel(mayInterruptIfRunning: Boolean): Boolean {
            if (job.isCompleted) return false
            job.cancel()
            return true
        }

        override fun isCancelled(): Boolean = job.isCancelled

        override fun isDone(): Boolean = job.isCompleted

        override fun get() = throw UnsupportedOperationException("Not used by gRPC deadlines")

        override fun get(timeout: Long, unit: TimeUnit) =
            throw UnsupportedOperationException("Not used by gRPC deadlines")
    }
}
