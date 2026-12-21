package com.github.asl.process

import android.os.Binder
import android.os.IBinder
import kotlinx.coroutines.CoroutineScope

/**
 * Typed descriptor for a same-UID cross-process `@BinderService` endpoint registered via
 * [ProcessEndpointProvider].
 */
class ProcessEndpoint<T : Any>(
    val id: String,
    val descriptor: String,
    val asClient: (IBinder) -> T,
    val asBinder: (T, CoroutineScope) -> Binder,
) {
    init {
        require(id.isNotBlank()) { "端点 id 不能为空" }
        require(descriptor.isNotBlank()) { "端点 descriptor 不能为空" }
    }
}
