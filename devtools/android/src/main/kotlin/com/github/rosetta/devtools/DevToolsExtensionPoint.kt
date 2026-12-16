package com.github.rosetta.devtools

import android.os.Binder
import android.os.IBinder
import kotlinx.coroutines.CoroutineScope

/**
 * Typed descriptor for a DevTools cross-process extension point.
 *
 * The registry inside [DevToolsProvider] is agnostic to [T]: it stores raw [IBinder] instances
 * keyed by [id], validates [descriptor] at lookup time, and evicts dead contributors via
 * [IBinder.linkToDeath].
 */
class DevToolsExtensionPoint<T : Any>(
    val id: String,
    val descriptor: String,
    val asClient: (IBinder) -> T,
    val asBinder: (T, CoroutineScope) -> Binder,
) {
    init {
        require(id.isNotBlank()) { "扩展点 id 不能为空" }
        require(descriptor.isNotBlank()) { "扩展点 descriptor 不能为空" }
    }
}
