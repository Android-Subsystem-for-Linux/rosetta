package com.github.rosetta.startup.coroutines

import java.util.concurrent.ForkJoinPool
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.asCoroutineDispatcher

/** Safe, hidden-API-free coroutine dispatchers tuned for startup workloads. */
object StartupDispatchers {
    /** CPU-bound background dispatcher (alias of [Dispatchers.Default]). */
    val Default: CoroutineDispatcher
        get() = Dispatchers.Default

    /** Blocking I/O dispatcher (alias of [Dispatchers.IO]). */
    val IO: CoroutineDispatcher
        get() = Dispatchers.IO

    /** Work-stealing [ForkJoinPool.commonPool] dispatcher. */
    val ForkJoin: CoroutineDispatcher by lazy {
        ForkJoinPool.commonPool().asCoroutineDispatcher()
    }

    /** Returns a view of [Dispatchers.IO] limited to at most [parallelism] concurrent tasks. */
    @OptIn(ExperimentalCoroutinesApi::class)
    fun limitedIO(parallelism: Int, name: String? = null): CoroutineDispatcher {
        require(parallelism >= 1) { "parallelism must be >= 1, got $parallelism" }
        return Dispatchers.IO.limitedParallelism(parallelism, name)
    }

    /** Returns a view of [Dispatchers.Default] limited to at most [parallelism] concurrent tasks. */
    @OptIn(ExperimentalCoroutinesApi::class)
    fun limitedCpu(parallelism: Int, name: String? = null): CoroutineDispatcher {
        require(parallelism >= 1) { "parallelism must be >= 1, got $parallelism" }
        return Dispatchers.Default.limitedParallelism(parallelism, name)
    }
}
