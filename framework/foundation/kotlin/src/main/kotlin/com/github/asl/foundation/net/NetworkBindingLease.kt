package com.github.asl.foundation.net

import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull

/**
 * [AndroidNetworkTracker.acquire] 返回的引用计数租约；关闭后在无其他持有者时自动
 * 注销底层 `ConnectivityManager.NetworkCallback`。
 */
class NetworkBindingLease internal constructor(
    val state: StateFlow<BoundNetworkState>,
    private val onRelease: () -> Unit,
) : AutoCloseable {
    @Volatile
    private var closed = false

    suspend fun awaitInitial(timeout: Duration = DEFAULT_INITIAL_TIMEOUT): BoundNetworkState {
        val current = state.value
        if (current is BoundNetworkState.Available) return current
        return withTimeoutOrNull(timeout) {
            state.first { it is BoundNetworkState.Available }
        } ?: state.value
    }

    override fun close() {
        if (closed) return
        synchronized(this) {
            if (closed) return
            closed = true
        }
        onRelease()
    }

    companion object {
        private val DEFAULT_INITIAL_TIMEOUT: Duration = 3.seconds
    }
}
