/* sentry 进程的反向绑定实现：WorkerHost 与 executor 生命周期包装，供 Go 经 gomobile 反向调用。
 * IExecutor 通信由 Go 侧直走 libbinder_ndk；Kotlin 仅负责 spawn、重要绑定与原 WorkerControl Binder 死亡确认。
 * host 死亡即 Supervisor 死亡，等待它重启后经 attachHost 换上新的 host。 */
package com.github.asl.sys.core

import android.os.IBinder
import android.util.Log
import com.github.asl.binder.BinderRpc
import com.github.asl.compat.jna.LibBinderNdk
import com.github.asl.sys.core.gobind.proxy.SpawnedExecutor
import com.github.asl.sys.core.gobind.proxy.SuspendSentryHostProxy
import com.github.asl.sys.core.gobind.proxy.SuspendSpawnedExecutor
import com.github.asl.sys.core.gobind.proxy.toGobind
import com.github.asl.worker.WorkerHost
import com.github.asl.worker.parcel.RoleKey
import com.github.asl.worker.parcel.WorkerRef
import com.github.asl.worker.parcel.WorkerRequest
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

class SentryHostBinderAdapter(
    private val host: WorkerHost,
    private val children: SentryChildBindings,
    private val executorRole: RoleKey,
    private val onExit: (Int) -> Unit,
    onSupervisorLost: () -> Unit,
    private val scope: CoroutineScope,
) : SuspendSentryHostProxy {
    init {
        runCatching { BinderRpc.binderOf(host).linkToDeath({ onSupervisorLost() }, 0) }
            .onFailure { Log.w(TAG, "host linkToDeath 装配失败: $it") }
    }

    override suspend fun openAssetFD(name: String): Long {
        val result = host.openAssetFd(name)
        return (result.file?.use { it.detachFd() } ?: -result.errno).toLong()
    }

    override suspend fun spawnExecutor(nativeThreads: Long): SpawnedExecutor {
        val spawned = host.spawn(
            WorkerRequest(executorRole, ExecutorRole.Arguments(nativeThreads.toInt())),
        )
        var retained = false
        try {
            children.retainExecutor(spawned.worker)
            retained = true
            return SpawnedExecutorImpl(spawned.worker, spawned.endpoint, host, children).toGobind(
                scope,
            )
        } finally {
            if (!retained) {
                withContext(NonCancellable) {
                    runCatching { host.stop(spawned.id) }.onFailure {}
                }
            }
        }
    }

    override fun containerExited(code: Long) = onExit(code.toInt())

    private class SpawnedExecutorImpl(
        private val worker: WorkerRef,
        endpoint: IBinder,
        private val host: WorkerHost,
        private val children: SentryChildBindings,
    ) : SuspendSpawnedExecutor {
        private val pendingEndpoint = AtomicReference<IBinder?>(endpoint)

        override fun id(): String = worker.id.value

        override fun takeBinder(): Long {
            val binder = pendingEndpoint.getAndSet(null) ?: return 0L
            return LibBinderNdk.fromJavaBinder(binder)
        }

        override suspend fun detach() {
            children.awaitExecutorDeath(worker)
        }

        override suspend fun abort() {
            withContext(NonCancellable) {
                runCatching { host.stop(worker.id) }.onFailure {}
                children.awaitExecutorDeath(worker)
            }
        }
    }

    private companion object {
        const val TAG = "SentryHostBinderAdapter"
    }
}
