/* ISentrySession 的 Kotlin stub:直接持有 Go 会话对象(gomobile)调
 * 决策方法;对象流(bind/attach/proxy 交付)全部经 SupervisorHost 在
 * 本层完成。fd 所有权随行移交(detachFd 后本侧零持)。 */
package com.github.rosetta.workers

import android.os.ParcelFileDescriptor
import android.util.Log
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
        /* detachFd 后裸 fd 归本段所有;移交给 attachAddressSpace(它 adopt+
         * 用完即关)之前的失败窗口由本段逐个关闭。 */
        val fds = LongArray(4) { systrapFds[it].detachFd().toLong() }
        val ticket = try {
            session.beginSpawnAddressSpace()
        } catch (t: Throwable) {
            closeAll(fds)
            throw t
        }
        val params = paramsOf(ticket.paramsJson)
        val binding = try {
            host.bindWorkerLocal(ticket.slot.toInt(), params)
        } catch (t: Throwable) {
            closeAll(fds)
            throw t
        }
        /* 此后 fds 归 attachAddressSpace。 */
        val result = try {
            host.withWatchdog(ticket.slot.toInt()) {
                host.attachAddressSpace(binding.proxy as IAddressSpace, fds)
            }
        } catch (t: Throwable) {
            Log.w(TAG, "spawnAddressSpace: attach 失败 $t")
            host.killSlot(ticket.slot.toInt())
            throw t
        }
        try {
            session.commitCapacity(result.capacity)
            session.markWorkerPid(params.workerId, result.pid.toLong())
        } catch (t: Throwable) {
            host.killSlot(ticket.slot.toInt())
            throw t
        }
        return AddressSpaceInfo.of(binding.proxy as IAddressSpace, result.capacity)
    }

    private fun closeAll(fds: LongArray) {
        fds.forEach { runCatching { ParcelFileDescriptor.adoptFd(it.toInt()).close() } }
    }

    override fun spawnGofer(): IGofer {
        val ticket = session.beginSpawnGofer()
        val params = paramsOf(ticket.paramsJson)
        val binding = host.bindWorkerLocal(ticket.slot.toInt(), params)
        val proxy = binding.proxy as IGofer
        session.markWorkerPid(params.workerId, proxy.pid().toLong())
        return proxy
    }

    override fun containerExited(code: Int) {
        session.containerExited(code.toLong())
    }

    companion object {
        private const val TAG = "SentrySessionStub"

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
