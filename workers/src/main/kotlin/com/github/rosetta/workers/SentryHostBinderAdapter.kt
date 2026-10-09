/* sentry 进程的反向绑定实现:binder 对象(IExecutor/IGofer/
 * ISentryHost)的包装,供 Go 经 gomobile 反向调用。
 * fd 以 Long 穿越(边界 fromFd=dup/detachFd=移交 交接所有权)。
 * session 死亡通知 Android 宿主恢复绑定;gofer 死亡只通知 Go。
 * executor 的故障交给地址空间的原生死亡哨兵。 */
package com.github.rosetta.workers

import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.gobind.proxy.AddressSpaceProxy
import com.github.rosetta.gobind.proxy.ExecutorConfig
import com.github.rosetta.gobind.proxy.GoferProxy
import com.github.rosetta.gobind.proxy.SentryHostProxy
import com.github.rosetta.proto.hosted.LocalMountDelivery
import com.github.rosetta.workers.parcel.ExecutorBinding
import com.github.rosetta.workers.parcel.ExecutorBootstrap
import com.google.protobuf.ByteString
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.runBlocking

class SentryHostBinderAdapter(
    private val session: ISentryHost,
    private val children: SentryChildBindings,
    onSupervisorLost: () -> Unit,
    private val onGoferDead: () -> Unit,
    private val scope: CoroutineScope,
) : SentryHostProxy {
    init {
        /* session 宿主是 supervisor 进程:它的死亡 = supervisor 死亡。 */
        runCatching { session.asBinder().linkToDeath({ onSupervisorLost() }, 0) }
            .onFailure { Log.w(TAG, "session linkToDeath 装配失败: $it") }
    }

    override fun spawnAddressSpace(
        config: ExecutorConfig,
        memoryFileFD: Long,
        controlFD: Long,
    ): AddressSpaceProxy = runBlocking(scope.coroutineContext) {
        /* systrap 原 fd 归 Go 的数据面所有——必须 dup 而非 adopt:
         * adopt 会把 Kotlin PFD 与 Go shared.close 置成双主(fdsan 崩进程)。
         * transact 内核再 dup 进 supervisor;本侧的 dup 副本用完即关。 */
        val native = ExecutorBootstrap(
            config.minimumCapacity, config.stubStart, config.stubEnd,
            config.contextQueue, config.contextRegion, config.spinningQueue,
            config.sysmsgStack, config.perThreadMemory, config.sharedStackOffset,
            config.messageOffset, config.syscallFileOffset, config.syscallStubAddress,
            config.memoryFileID.toInt(), config.deepSleepTicks, config.maximumThreads.toInt(),
            config.hwCap1, config.hwCap2, config.threadPriority.toInt(),
        )
        val fds = longArrayOf(memoryFileFD, controlFD)
            .map { ParcelFileDescriptor.fromFd(it.toInt()) }
            .toTypedArray()
        val info = try {
            session.spawnAddressSpace(native, fds[0], fds[1])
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

    override fun spawnGofer(): GoferProxy = runBlocking(scope.coroutineContext) {
        val info = session.spawnGofer()
        val proxy = info.service
        var retained = false
        try {
            children.retainGofer(info, onGoferDead)
            retained = true
        } finally {
            if (!retained) onGoferDead()
        }
        GoferProxyImpl(proxy)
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
            children.releaseExecutor(info.id)
            info.worker.service.stop(info.id)
        }

        override fun capacity(): Long = info.ready.capacity
        override fun pid(): Long = info.ready.pid.toLong()
        override fun syscallTID(): Long = info.ready.syscallTid.toLong()
        override fun createThread(sysmsgID: Long): Long =
            info.service.createThread(sysmsgID).toLong()
        override fun startThread(sysmsgID: Long) = info.service.startThread(sysmsgID)
    }

    private class GoferProxyImpl(private val gofer: IGofer) : GoferProxy {
        override fun attachMounts(request: ByteArray): ByteArray {
            val mounts = gofer.attachMounts(request)
            val detached = mutableListOf<Int>()
            var delivered = false
            try {
                val reply = LocalMountDelivery.newBuilder()
                    .setMetadata(ByteString.copyFrom(mounts.metadata))
                mounts.descriptors.forEach { detached += it.detachFd() }
                val bytes = reply.addAllLocalFd(detached).build().toByteArray()
                delivered = true
                return bytes
            } finally {
                mounts.descriptors.forEach { runCatching { it.close() } }
                if (!delivered) {
                    detached.asSequence().filter { it >= 0 }.distinct().forEach { fd ->
                        runCatching { ParcelFileDescriptor.adoptFd(fd).close() }
                    }
                }
            }
        }
    }
}
