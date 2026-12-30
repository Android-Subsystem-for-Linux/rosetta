package com.github.asl.foundation.net

/**
 * 容器所绑定的 Android 网络实时解析状态。
 * [Unavailable] 对应 `handle == 0L`（fail-closed）；[Available] 携带非零 `net_handle_t`。
 */
sealed interface BoundNetworkState {
    val handle: Long

    data object Unavailable : BoundNetworkState {
        override val handle: Long = 0L
    }

    data class Available(override val handle: Long) : BoundNetworkState {
        init {
            require(handle != 0L) { "Available 网络句柄不能为 0" }
        }
    }
}
