/* worker 进程的反向绑定实现:binder 对象(IAddressSpace/IGofer/
 * ISentrySession)的包装,供 Go 经 gomobile 反向调用。
 * fd 以 Long 穿越(边界 adoptFd/detachFd 交接所有权)。 */
package com.github.rosetta.workers

import android.os.ParcelFileDescriptor
import com.github.rosetta.workers.parcel.AddressSpaceInfo
import com.github.rosetta.workers.parcel.MountSpec
import org.json.JSONArray
import org.json.JSONObject

class WorkerHost(private val session: ISentrySession) : com.github.rosetta.gobind.proxy.SentrySessionProxy {

    override fun spawnAddressSpace(
        queueFD: Long, contextsFD: Long, syscallFD: Long, courierFD: Long,
    ): com.github.rosetta.gobind.proxy.AddressSpaceProxy {
        /* systrap 原 fd 归 Go 的数据面所有——必须 dup 而非 adopt:
         * adopt 会把 Kotlin PFD 与 Go shared.close 置成双主(fdsan 崩进程)。 */
        val fds = arrayOf(queueFD, contextsFD, syscallFD, courierFD)
            .map { ParcelFileDescriptor.fromFd(it.toInt()) }
            .toTypedArray()
        val info = session.spawnAddressSpace(fds)
        return AddressSpaceProxyImpl(info)
    }

    override fun spawnGofer(): com.github.rosetta.gobind.proxy.GoferProxy {
        android.util.Log.i("WorkerHost", "spawnGofer: 向 supervisor 请求拉起 gofer")
        val proxy = session.spawnGofer()
        android.util.Log.i("WorkerHost", "spawnGofer: 已获代理")
        return GoferProxyImpl(proxy)
    }

    override fun containerExited(code: Long) {
        session.containerExited(code.toInt())
    }
}

private class AddressSpaceProxyImpl(
    private val info: AddressSpaceInfo,
) : com.github.rosetta.gobind.proxy.AddressSpaceProxy {
    override fun detach() {
        info.space().detach()
    }

    override fun capacity(): Long = info.capacity
}

private class GoferProxyImpl(
    private val gofer: IGofer,
) : com.github.rosetta.gobind.proxy.GoferProxy {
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
