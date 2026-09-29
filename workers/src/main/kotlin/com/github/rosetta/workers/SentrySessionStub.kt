/* ISentrySession 的 Kotlin stub:直接持有 Go 会话对象(gomobile)调
 * 决策方法;对象流(bind/attach/proxy 交付)全部经 SupervisorHost 在
 * 本层完成。fd 所有权随行移交(detachFd 后本侧零持)。 */
package com.github.rosetta.workers

import android.os.ParcelFileDescriptor
import com.github.rosetta.gobind.supervisor.SentrySession
import com.github.rosetta.workers.parcel.AddressSpaceInfo
import com.github.rosetta.workers.parcel.SpawnParams
import org.json.JSONObject

class SentrySessionStub(
    private val session: SentrySession,
    private val host: SupervisorHost,
) : ISentrySession.Stub() {

    override fun spawnAddressSpace(systrapFds: Array<ParcelFileDescriptor>): AddressSpaceInfo {
        require(systrapFds.size == 4) { "需要队列、现场、syscall 页和 FD 通道四个描述符" }
        android.util.Log.i("SentrySessionStub", "spawnAddressSpace: begin+bind+attach")
        val fds = LongArray(4) { systrapFds[it].detachFd().toLong() }
        val ticket = session.beginSpawnAddressSpace()
        val params = paramsOf(ticket.paramsJson)
        val binding = host.bindWorkerLocal(ticket.slot.toInt(), params)
        android.util.Log.i("SentrySessionStub", "spawnAddressSpace: 已绑定,调 attach")
        val capacity = try {
            host.attachAddressSpace(binding.proxy as IAddressSpace, fds)
        } catch (t: Throwable) {
            android.util.Log.w("SentrySessionStub", "spawnAddressSpace: attach 失败 $t")
            host.killSlot(ticket.slot.toInt())
            throw t
        }
        android.util.Log.i("SentrySessionStub", "spawnAddressSpace: attach 返回 capacity=$capacity")
        try {
            session.commitCapacity(capacity)
        } catch (t: Throwable) {
            host.killSlot(ticket.slot.toInt())
            throw t
        }
        return AddressSpaceInfo.of(binding.proxy as IAddressSpace, capacity)
    }

    override fun spawnGofer(): IGofer {
        android.util.Log.i("SentrySessionStub", "spawnGofer: begin+bind")
        val ticket = session.beginSpawnGofer()
        val params = paramsOf(ticket.paramsJson)
        val binding = host.bindWorkerLocal(ticket.slot.toInt(), params)
        android.util.Log.i("SentrySessionStub", "spawnGofer: 已绑定")
        return binding.proxy as IGofer
    }

    override fun containerExited(code: Int) {
        session.containerExited(code.toLong())
    }

    companion object {
        fun paramsOf(json: String): SpawnParams {
            val o = JSONObject(json)
            return SpawnParams(
                workerId = o.getString("workerId"),
                role = o.getString("role"),
                containerId = o.optString("containerId"),
                requestId = o.optString("requestId"),
                nativeThreads = o.optInt("nativeThreads"),
                specJson = if (o.isNull("specJson")) null else o.getString("specJson"),
            )
        }
    }
}
