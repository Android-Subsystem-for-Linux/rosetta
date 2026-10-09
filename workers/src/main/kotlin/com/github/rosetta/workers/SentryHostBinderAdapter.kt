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
import com.github.rosetta.workers.parcel.ExecutorBinding
import com.github.rosetta.workers.parcel.ExecutorBootstrap
import com.github.rosetta.workers.parcel.MountSpec
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.runBlocking
import org.json.JSONArray
import org.json.JSONObject

class SentryHostBinderAdapter(
    private val session: ISentryHost,
    private val children: SentryChildBindings,
    onSupervisorLost: () -> Unit,
    private val onGoferDead: () -> Unit,
    private val dispatcher: CoroutineDispatcher = Dispatchers.IO,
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
    ): AddressSpaceProxy = runBlocking(dispatcher) {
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
        AddressSpaceProxyImpl(info, children, dispatcher)
    }

    override fun spawnGofer(): GoferProxy = runBlocking(dispatcher) {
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
        private val dispatcher: CoroutineDispatcher,
    ) : AddressSpaceProxy {
        override fun id(): String = info.id.value
        override fun detach() = runBlocking(dispatcher) {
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
        override fun attachMounts(sourcesJson: String): String {
            val arr = JSONArray(sourcesJson)
            val specs = (0 until arr.length()).map { i ->
                val o = arr.getJSONObject(i)
                MountSpec(
                    path = o.getString("path"),
                    readOnly = o.optBoolean("readOnly"),
                    hostUDS = o.optString("hostUDS", "none"),
                    hostFifo = o.optString("hostFifo", "none"),
                )
            }
            val mounts = gofer.attachMounts(specs)
            val out = JSONArray()
            mounts.forEach { m ->
                out.put(
                    JSONObject()
                        .put("fd", m.fd.detachFd())
                        .put("isFile", m.isFile),
                )
            }
            return out.toString()
        }
    }
}
