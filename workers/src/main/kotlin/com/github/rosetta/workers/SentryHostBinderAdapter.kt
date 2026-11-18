/* sentry 进程的反向绑定实现:binder 对象(IExecutor/
 * ISentryHost)的包装,供 Go 经 gomobile 反向调用。
 * fd 以 Long 穿越(边界 fromFd=dup/detachFd=移交 交接所有权)。
 * session 死亡通知 Android 宿主恢复绑定。
 * executor 的故障交给地址空间的原生死亡哨兵。 */
package com.github.rosetta.workers

import android.content.res.AssetManager
import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.gobind.proxy.AddressSpaceProxy
import com.github.rosetta.gobind.proxy.SentryHostProxy
import com.github.rosetta.proto.hosted.AssetDirectory
import com.github.rosetta.proto.hosted.ExecutorBootstrap as BootstrapConfiguration
import com.github.rosetta.workers.parcel.ExecutorBinding
import com.github.rosetta.workers.parcel.ExecutorBootstrap
import java.io.FileNotFoundException
import java.io.IOException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.runBlocking

class SentryHostBinderAdapter(
    private val session: ISentryHost,
    private val children: SentryChildBindings,
    private val assets: AssetManager,
    onSupervisorLost: () -> Unit,
    private val scope: CoroutineScope,
) : SentryHostProxy {
    init {
        /* session 宿主是 supervisor 进程:它的死亡 = supervisor 死亡。 */
        runCatching { session.asBinder().linkToDeath({ onSupervisorLost() }, 0) }
            .onFailure { Log.w(TAG, "session linkToDeath 装配失败: $it") }
    }

    override fun readDir(name: String): ByteArray {
        val children = assets.list(name) ?: throw IOException("Cannot list asset directory $name")
        if (children.isEmpty()) throw FileNotFoundException("No asset directory at $name")
        val directory = AssetDirectory.newBuilder()
        for (child in children) {
            val path = "$name/$child"
            val entry = AssetDirectory.Entry.newBuilder().setName(child)
            try {
                entry.size = assets.openFd(path).use { it.length }
            } catch (error: FileNotFoundException) {
                // A directory has no asset FD. A compressed or missing file must report its error.
                if (assets.list(path).isNullOrEmpty()) throw error
                entry.directory = true
            }
            directory.addEntries(entry)
        }
        return directory.build().toByteArray()
    }

    override fun openProxyFD(name: String): Int {
        val result = session.openAssetProxy(name)
        return result.file?.use { it.detachFd() } ?: -result.errno
    }

    override fun spawnAddressSpace(
        config: ByteArray,
        memoryFileFD: Long,
        controlFD: Long,
        killFD: Long,
    ): AddressSpaceProxy = runBlocking(scope.coroutineContext) {
        /* systrap 原 fd 归 Go 的数据面所有——必须 dup 而非 adopt:
         * adopt 会把 Kotlin PFD 与 Go shared.close 置成双主(fdsan 崩进程)。
         * transact 内核再 dup 进 supervisor;本侧的 dup 副本用完即关。 */
        val native = ExecutorBootstrap(BootstrapConfiguration.parseFrom(config))
        val fds = mutableListOf<ParcelFileDescriptor>()
        val info = try {
            fds += ParcelFileDescriptor.fromFd(memoryFileFD.toInt())
            fds += ParcelFileDescriptor.fromFd(controlFD.toInt())
            fds += ParcelFileDescriptor.fromFd(killFD.toInt())
            session.spawnAddressSpace(native, fds[0], fds[1], fds[2])
        } finally {
            fds.forEach { runCatching { it.close() } }
        }
        var retained = false
        try {
            children.retainExecutor(info)
            retained = true
        } finally {
            if (!retained) runCatching { info.worker.service.stop(info.id) }
        }
        AddressSpaceProxyImpl(info, children, scope)
    }

    private companion object {
        const val TAG = "SentryHostBinderAdapter"
    }

    override fun containerExited(code: Long) {
        session.containerExited(code.toInt())
    }

    private class AddressSpaceProxyImpl(
        private val info: ExecutorBinding,
        private val children: SentryChildBindings,
        private val scope: CoroutineScope,
    ) : AddressSpaceProxy {
        override fun id(): String = info.id.value
        override fun detach() = runBlocking(scope.coroutineContext) {
            children.awaitExecutorDeath(info)
        }

        override fun ready(): ByteArray = info.ready.metadata.toByteArray()
        override fun createThread(sysmsgID: Long, interruptFD: Long): Long =
            ParcelFileDescriptor.fromFd(interruptFD.toInt()).use { interrupt ->
                info.service.createThread(sysmsgID, interrupt).toLong()
            }
        override fun startThread(sysmsgID: Long) = info.service.startThread(sysmsgID)
    }
}
