/* ISentrySession 的 Kotlin stub:直接持有 Go 会话对象(gomobile)调
 * 决策方法;对象流(bind/attach/proxy 交付)全部经 WorkerBindings 在
 * 本层完成。fd 所有权随行移交(detachFd 后本侧零持)。 */
package com.github.rosetta.workers

import android.os.Binder
import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.gobind.supervisor.SentrySession
import com.github.rosetta.gobind.supervisor.SpawnTicket
import com.github.rosetta.workers.parcel.AddressSpaceInfo
import com.github.rosetta.workers.parcel.ExecutorConfig
import com.github.rosetta.workers.parcel.GoferInfo
import com.github.rosetta.workers.parcel.SpawnParams

class SentrySessionStub(
    private val session: SentrySession,
    private val host: WorkerBindings,
) : ISentrySession.Stub() {

    private fun requireSystem() {
        check(session.authorizeCaller(Binder.getCallingUid().toLong(), Binder.getCallingPid().toLong())) {
            "session 调用者不是已登记 sentry"
        }
    }

    override fun spawnAddressSpace(config: ExecutorConfig, memoryFile: ParcelFileDescriptor,
        courier: ParcelFileDescriptor, control: ParcelFileDescriptor): AddressSpaceInfo {
        /* detachFd 后裸 fd 归本段所有;移交给 attachAddressSpace(它 adopt+
         * 用完即关)之前的失败窗口由本段逐个关闭。 */
        try { requireSystem() } catch (error: Throwable) {
            memoryFile.close(); courier.close(); control.close(); throw error
        }
        val fds = longArrayOf(memoryFile.detachFd().toLong(), courier.detachFd().toLong(), control.detachFd().toLong())
        val ticket = try {
            session.beginSpawnAddressSpace()
        } catch (t: Throwable) {
            closeAll(fds)
            throw t
        }
        val params = paramsOf(ticket)
        val binding = try {
            host.bindWorkerLocal(params)
        } catch (t: Throwable) {
            closeAll(fds)
            throw t
        }
        /* 此后 fds 归 attachAddressSpace。 */
        val result = try {
            host.withWatchdog(params.workerId) {
                host.attachAddressSpace(binding.proxy as ISandbox, config, fds)
            }
        } catch (t: Throwable) {
            Log.w(TAG, "spawnAddressSpace: attach 失败 $t")
            host.killWorker(params.workerId)
            throw t
        }
        val capacity = try {
            session.commitCapacity(result.capacity)
            session.markWorkerPid(params.workerId, result.pid.toLong())
            session.logicalCapacity()
        } catch (t: Throwable) {
            host.killWorker(params.workerId)
            throw t
        }
        host.supervisor.markWorkerRecovered(params.workerId)
        return AddressSpaceInfo.of(binding.proxy as ISandbox, result.copy(capacity = capacity), host.leaseOf(binding,params))
    }

    private fun closeAll(fds: LongArray) {
        fds.forEach { runCatching { ParcelFileDescriptor.adoptFd(it.toInt()).close() } }
    }

    override fun spawnGofer(): GoferInfo {
        requireSystem()
        val ticket = session.beginSpawnGofer()
        val params = paramsOf(ticket)
        val binding = host.bindWorkerLocal(params)
        val proxy = binding.proxy as IGofer
        session.markWorkerPid(params.workerId, proxy.pid().toLong())
        host.supervisor.markWorkerRecovered(params.workerId)
        return GoferInfo(proxy.asBinder(),host.leaseOf(binding,params))
    }

    override fun containerExited(code: Int) {
        requireSystem()
        session.containerExited(code.toLong())
    }

    companion object {
        private const val TAG = "SentrySessionStub"

        fun paramsOf(ticket: SpawnTicket): SpawnParams {
            return SpawnParams(
                workerId = ticket.workerID,
                role = ticket.role,
                containerId = ticket.containerID,
                requestId = ticket.requestID,
                nativeThreads = ticket.nativeThreads.toInt(),
                specJson = ticket.specJSON.takeIf { it.isNotEmpty() },
            )
        }
    }
}
