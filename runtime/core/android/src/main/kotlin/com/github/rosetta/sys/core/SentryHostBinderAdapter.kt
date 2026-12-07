/* sentry 进程的反向绑定实现：IWorkerHost 与 IExecutor 的包装，供 Go 经 gomobile 反向调用。
 * fd 以 Long 穿越（边界 fromFd=dup/detachFd=移交 交接所有权）。
 * host 死亡即 Supervisor 死亡，等待它重启后经 attachHost 换上新的 host。
 * executor 的故障交给地址空间的原生死亡哨兵。 */
package com.github.rosetta.sys.core

import android.content.res.AssetManager
import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.proto.hosted.AssetDirectory
import com.github.rosetta.proto.hosted.ExecutorBootstrap
import com.github.rosetta.sys.core.gobind.proxy.AddressSpaceProxy
import com.github.rosetta.sys.core.gobind.proxy.SuspendAddressSpaceProxy
import com.github.rosetta.sys.core.gobind.proxy.SuspendSentryHostProxy
import com.github.rosetta.sys.core.gobind.proxy.toGobind
import com.github.rosetta.sys.core.parcel.Envelope
import com.github.rosetta.worker.IWorkerHost
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.WorkerRequest
import java.io.FileNotFoundException
import java.io.IOException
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

    override suspend fun spawnAddressSpace(
        config: ByteArray,
        memoryFileFD: Long,
        controlFD: Long,
        killFD: Long,
    ): AddressSpaceProxy {
        val bootstrap = ExecutorBootstrap.parseFrom(config)
        val spawned = AsyncReply.await(host) {
            spawn(
                WorkerRequest(executorRole, ExecutorRole.Arguments(bootstrap.maximumThreads - 1)),
                it,
            )
        }
        var retained = false
        try {
            val service = IExecutor.Stub.asInterface(spawned.endpoint)
            /* systrap 原 fd 归 Go 的数据面所有，必须 dup 而非 adopt：adopt 会让 Kotlin PFD
             * 与 Go shared.close 成为双主（fdsan 崩进程）。transact 再 dup 进 executor。 */
            val fds = listOf(memoryFileFD, controlFD, killFD).map {
                ParcelFileDescriptor.fromFd(it.toInt())
            }
            val ready = try {
                AsyncReply.await(service) {
                    attach(Envelope(bootstrap), fds[0], fds[1], fds[2], it)
                }.payload
            } finally {
                fds.forEach { runCatching { it.close() }.onFailure {} }
            }
            val info = ExecutorBinding(spawned.worker, service, ready)
            children.retainExecutor(info)
            retained = true
            return AddressSpaceProxyImpl(info, children).toGobind(scope)
        } finally {
            if (!retained) {
                withContext(NonCancellable) {
                    runCatching { AsyncReply.await(host) { stop(spawned.id, it) } }.onFailure {}
                }
            }
        }
    }

    override fun containerExited(code: Long) = onExit(code.toInt())

    private class AddressSpaceProxyImpl(
        private val info: ExecutorBinding,
        private val children: SentryChildBindings,
    ) : SuspendAddressSpaceProxy {
        override fun id(): String = info.id.value

        override suspend fun detach() {
            children.awaitExecutorDeath(info)
        }

        override fun ready(): ByteArray = info.ready.toByteArray()

        override fun createThread(sysmsgID: Long, interruptFD: Long): Long =
            ParcelFileDescriptor.fromFd(interruptFD.toInt()).use { interrupt ->
                info.service.createThread(sysmsgID, interrupt).toLong()
            }

        override fun startThread(sysmsgID: Long) = info.service.startThread(sysmsgID)
    }

    private companion object {
        const val TAG = "SentryHostBinderAdapter"
    }
}
