/* worker 进程的反向绑定实现:binder 对象(IAddressSpace/IGofer/
 * ISentrySession)的包装,供 Go 经 gomobile 反向调用。
 * fd 以 Long 穿越(边界 fromFd=dup/detachFd=移交 交接所有权)。
 * 死亡传导:session 死亡=supervisor 死亡 → 拉起;地址空间/gofer
 * 代理死亡 → 容器不可继续 → 停内核走正常退出链。 */
package com.github.rosetta.workers

import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.gobind.proxy.AddressSpaceProxy
import com.github.rosetta.gobind.proxy.GoferProxy
import com.github.rosetta.gobind.proxy.SentrySessionProxy
import com.github.rosetta.workers.parcel.AddressSpaceInfo
import com.github.rosetta.workers.parcel.MountSpec
import org.json.JSONArray
import org.json.JSONObject

private const val TAG = "WorkerHost"

class WorkerHost(
    private val session: ISentrySession,
    onSupervisorLost: () -> Unit,
    private val onPeerDead: () -> Unit,
) : SentrySessionProxy {

    init {
        /* session 宿主是 supervisor 进程:它的死亡 = supervisor 死亡。 */
        runCatching { session.asBinder().linkToDeath({ onSupervisorLost() }, 0) }
            .onFailure { Log.w(TAG, "session linkToDeath 装配失败: $it") }
    }

    override fun spawnAddressSpace(
        queueFD: Long, contextsFD: Long, syscallFD: Long, courierFD: Long,
    ): AddressSpaceProxy {
        /* systrap 原 fd 归 Go 的数据面所有——必须 dup 而非 adopt:
         * adopt 会把 Kotlin PFD 与 Go shared.close 置成双主(fdsan 崩进程)。
         * transact 内核再 dup 进 supervisor;本侧的 dup 副本用完即关。 */
        val fds = arrayOf(queueFD, contextsFD, syscallFD, courierFD)
            .map { ParcelFileDescriptor.fromFd(it.toInt()) }
            .toTypedArray()
        val info = try {
            session.spawnAddressSpace(fds)
        } finally {
            fds.forEach { runCatching { it.close() } }
        }
        return AddressSpaceProxyImpl(info, onPeerDead)
    }

    override fun spawnGofer(): GoferProxy {
        val proxy = session.spawnGofer()
        runCatching { proxy.asBinder().linkToDeath({ onPeerDead() }, 0) }
            .onFailure { Log.w(TAG, "gofer linkToDeath 装配失败: $it") }
        return GoferProxyImpl(proxy)
    }

    override fun containerExited(code: Long) {
        session.containerExited(code.toInt())
    }

}

private class AddressSpaceProxyImpl(
    private val info: AddressSpaceInfo,
    private val onPeerDead: () -> Unit,
) : AddressSpaceProxy {
    /* 正常拆除由本侧发起(detach);此后的对端死亡是预期内的。
     * 只有"未 detach 先死"(崩溃/fatal)才上报停容器——否则 guest
     * fork 子进程的正常退出会被误判成地址空间崩塌。 */
    @Volatile
    private var detached = false

    init {
        runCatching {
            info.space().asBinder().linkToDeath({
                if (!detached) onPeerDead()
            }, 0)
        }.onFailure { Log.w(TAG, "地址空间 linkToDeath 装配失败: $it") }
    }

    override fun detach() {
        detached = true
        info.space().detach()
    }

    override fun capacity(): Long = info.capacity
}

private class GoferProxyImpl(
    private val gofer: IGofer,
) : GoferProxy {
    override fun attachMounts(sourcesJson: String): String {
        val arr = JSONArray(sourcesJson)
        val specs = (0 until arr.length()).map { i ->
            val o = arr.getJSONObject(i)
            MountSpec(path = o.getString("path"), readOnly = o.optBoolean("readOnly"))
        }
        val mounts = gofer.attachMounts(specs)
        val out = JSONArray()
        mounts.forEach { m ->
            out.put(JSONObject()
                .put("fd", m.fd.detachFd())
                .put("isFile", m.isFile))
        }
        return out.toString()
    }
}
