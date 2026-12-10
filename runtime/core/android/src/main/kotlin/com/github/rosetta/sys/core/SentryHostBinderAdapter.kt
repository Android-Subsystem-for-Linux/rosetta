/* sentry 进程的反向绑定实现：IWorkerHost 与 executor 生命周期包装，供 Go 经 gomobile 反向调用。
 * IExecutor 通信由 Go 侧直走 libbinder_ndk；Kotlin 仅负责 spawn、重要绑定与原 IWorker Binder 死亡确认。
 * host 死亡即 Supervisor 死亡，等待它重启后经 attachHost 换上新的 host。 */
package com.github.rosetta.sys.core

import android.content.res.AssetManager
import android.os.IBinder
import android.util.Log
import com.github.rosetta.proto.hosted.AssetDirectory
import com.github.rosetta.sys.core.gobind.proxy.SpawnedExecutor
import com.github.rosetta.sys.core.gobind.proxy.SuspendSentryHostProxy
import com.github.rosetta.sys.core.gobind.proxy.SuspendSpawnedExecutor
import com.github.rosetta.sys.core.gobind.proxy.toGobind
import com.github.rosetta.worker.IWorkerHost
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.WorkerRef
import com.github.rosetta.worker.parcel.WorkerRequest
import java.io.FileNotFoundException
import java.io.IOException
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

class SentryHostBinderAdapter(
    private val host: IWorkerHost,
    private val children: SentryChildBindings,
    private val assets: AssetManager,
    private val executorRole: RoleKey,
    private val onExit: (Int) -> Unit,
    onSupervisorLost: () -> Unit,
    private val scope: CoroutineScope,
) : SuspendSentryHostProxy {
    init {
        runCatching { host.asBinder().linkToDeath({ onSupervisorLost() }, 0) }
            .onFailure { Log.w(TAG, "host linkToDeath 装配失败: $it") }
    }

    override fun readDir(name: String): ByteArray {
        val children = assets.list(name) ?: throw IOException("Cannot list asset directory $name")
        if (children.isEmpty()) throw FileNotFoundException("No asset directory at $name")
        val directory = AssetDirectory.newBuilder()
        for (child in children) {
            val path = "$name/$child"
            val entry = AssetDirectory.Entry.newBuilder().setName(child)
            try {
                assets.openFd(path).use { fd ->
                    entry.size = fd.length
                }
            } catch (error: FileNotFoundException) {
                // A directory has no asset FD. A compressed or missing file must report its error.
                if (assets.list(path).isNullOrEmpty()) throw error
                entry.directory = true
            }
            directory.addEntries(entry)
        }
        return directory.build().toByteArray()
    }

    override suspend fun openAssetFD(name: String): Long {
        val result = AsyncReply.await(host) { openAssetFd(name, it) }
        return (result.file?.use { it.detachFd() } ?: -result.errno).toLong()
    }

    override suspend fun spawnExecutor(nativeThreads: Long): SpawnedExecutor {
        val spawned = AsyncReply.await(host) {
            spawn(
                WorkerRequest(executorRole, ExecutorRole.Arguments(nativeThreads.toInt())),
                it,
            )
        }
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
                    runCatching { AsyncReply.await(host) { stop(spawned.id, it) } }.onFailure {}
                }
            }
        }
    }

    override fun containerExited(code: Long) = onExit(code.toInt())

    private class SpawnedExecutorImpl(
        private val worker: WorkerRef,
        endpoint: IBinder,
        private val host: IWorkerHost,
        private val children: SentryChildBindings,
    ) : SuspendSpawnedExecutor {
        private val pendingEndpoint = AtomicReference<IBinder?>(endpoint)

        override fun id(): String = worker.id.value

        override fun takeBinder(): Long {
            val binder = pendingEndpoint.getAndSet(null) ?: return 0L
            return NdkBinderInterop.fromJavaBinder(binder)
        }

        override suspend fun detach() {
            children.awaitExecutorDeath(worker)
        }

        override suspend fun abort() {
            withContext(NonCancellable) {
                runCatching { AsyncReply.await(host) { stop(worker.id, it) } }.onFailure {}
                children.awaitExecutorDeath(worker)
            }
        }
    }

    private companion object {
        const val TAG = "SentryHostBinderAdapter"
    }
}
