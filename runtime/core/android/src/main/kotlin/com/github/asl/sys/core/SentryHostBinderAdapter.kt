/* sentry 进程的反向绑定实现：EmployeeHost 与 executor 生命周期包装，供 Go 经 gomobile 反向调用。
 * IExecutor 通信由 Go 侧直走 libbinder_ndk；Kotlin 仅负责 spawn、重要绑定与原 EmployeeControl Binder 死亡确认。
 * host 死亡即 Boss 死亡，等待它重启后经 attachHost 换上新的 host。 */
package com.github.asl.sys.core

import android.content.Context
import android.os.IBinder
import android.system.OsConstants
import android.util.Log
import com.github.asl.binder.BinderRpc
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import com.github.asl.compat.jna.LibBinderNdk
import com.github.asl.parcel.hosted.ExecutorArguments
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeHost
import com.github.asl.sys.core.sentry.gobind.proxy.SpawnedExecutor
import com.github.asl.sys.core.sentry.gobind.proxy.SuspendSentryHostProxy
import com.github.asl.sys.core.sentry.gobind.proxy.SuspendSpawnedExecutor
import com.github.asl.sys.core.sentry.gobind.proxy.toGobind
import java.io.FileNotFoundException
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

class SentryHostBinderAdapter(
    private val context: Context,
    private val host: EmployeeHost,
    private val children: SentryChildBindings,
    private val executorTrade: TradeKey,
    private val onExit: (Int) -> Unit,
    onBossLost: () -> Unit,
    private val scope: CoroutineScope,
) : SuspendSentryHostProxy,
    AutoCloseable {
    private val hostDeath: DeathHandle? = runCatching {
        BinderRpc.binderOf(host).linkDeathHandle(onBossLost)
    }.onFailure { Log.w(TAG, "host linkToDeath 装配失败: $it") }.getOrNull()

    override fun close() {
        hostDeath?.close()
    }

    override suspend fun openAssetFD(name: String): Long = withContext(Dispatchers.IO) {
        try {
            AssetFileProvider.open(context, name).use { it.detachFd().toLong() }
        } catch (_: FileNotFoundException) {
            -OsConstants.ENOENT.toLong()
        }
    }

    override suspend fun spawnExecutor(nativeThreads: Long): SpawnedExecutor {
        val spawned = host.spawn(
            EmployeeRequest(executorTrade, ExecutorArguments(nativeThreads.toInt())),
        )
        var retained = false
        try {
            children.retainExecutor(spawned.employee)
            retained = true
            return SpawnedExecutorImpl(spawned.employee, spawned.endpoint, host, children)
                .toGobind(scope)
        } finally {
            if (!retained) {
                withContext(NonCancellable) {
                    runCatching { host.stop(spawned.id) }.onFailure {}
                }
            }
        }
    }

    override suspend fun ensureSingleton(tradeKey: String) {
        host.ensureSingleton(TradeKey(tradeKey))
    }

    override fun containerExited(code: Long) = onExit(code.toInt())

    private class SpawnedExecutorImpl(
        private val employee: EmployeeRef,
        endpoint: IBinder,
        private val host: EmployeeHost,
        private val children: SentryChildBindings,
    ) : SuspendSpawnedExecutor {
        private val pendingEndpoint = AtomicReference<IBinder?>(endpoint)

        override fun id(): String = employee.id.value

        override fun takeBinder(): Long {
            val binder = pendingEndpoint.getAndSet(null) ?: return 0L
            return LibBinderNdk.fromJavaBinder(binder)
        }

        override suspend fun detach() {
            children.awaitExecutorDeath(employee)
        }

        override suspend fun abort() {
            withContext(NonCancellable) {
                runCatching { host.stop(employee.id) }.onFailure {}
                children.awaitExecutorDeath(employee)
            }
        }
    }

    private companion object {
        const val TAG = "SentryHostBinderAdapter"
    }
}
