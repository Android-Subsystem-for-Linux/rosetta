/* ISentryHost 的 Kotlin stub:直接持有 Kotlin 会话对象调
 * 决策方法;对象流(bind/attach/proxy 交付)全部经 WorkerBindings 在
 * 本层完成。fd 所有权随行移交(detachFd 后本侧零持)。 */
package com.github.rosetta.workers

import android.os.Binder
import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.workers.parcel.AddressSpaceInfo
import com.github.rosetta.workers.parcel.ExecutorConfig
import com.github.rosetta.workers.parcel.GoferInfo

class SentryHostStub(
    private val session: SupervisorCoordinator.SentryHost,
    private val host: WorkerBindings,
) : ISentryHost.Stub() {
    private fun requireSystem() {
        check(session.authorizeCaller(Binder.getCallingUid(), Binder.getCallingPid())) {
            "session 调用者不是已登记 sentry"
        }
    }

    @Synchronized
    override fun spawnAddressSpace(config: ExecutorConfig, memoryFile: ParcelFileDescriptor,
        control: ParcelFileDescriptor): AddressSpaceInfo {
        /* detachFd 后裸 fd 归本段所有;移交给 attachAddressSpace(它 adopt+
         * 用完即关)之前的失败窗口由本段逐个关闭。 */
        try { requireSystem() } catch (error: Throwable) {
            memoryFile.close(); control.close(); throw error
        }
        val fds = longArrayOf(memoryFile.detachFd().toLong(), control.detachFd().toLong())
        val params = try {
            session.beginSpawnAddressSpace()
        } catch (t: Throwable) {
            closeAll(fds)
            throw t
        }
        val binding = try {
            host.bindWorkerLocal(params)
        } catch (t: Throwable) {
            closeAll(fds)
            throw t
        }
        /* 此后 fds 归 attachAddressSpace。 */
        val result = try {
            host.withWatchdog(params.workerId) {
                host.attachAddressSpace(binding.sandbox(), config, fds)
            }
        } catch (t: Throwable) {
            Log.w(TAG, "spawnAddressSpace: attach 失败 $t")
            host.killWorker(params.workerId)
            throw t
        }
        val capacity = try {
            val committed = session.commitCapacity(result.capacity)
            session.markWorkerPid(params.workerId, result.pid)
            committed
        } catch (t: Throwable) {
            host.killWorker(params.workerId)
            throw t
        }
        host.supervisor.markWorkerRecovered(params.workerId)
        return AddressSpaceInfo.of(binding.sandbox(), result.copy(capacity = capacity), host.leaseOf(binding,params))
    }

    private fun closeAll(fds: LongArray) {
        fds.forEach { runCatching { ParcelFileDescriptor.adoptFd(it.toInt()).close() } }
    }

    override fun spawnGofer(): GoferInfo {
        requireSystem()
        val params = session.beginSpawnGofer()
        val binding = host.bindWorkerLocal(params)
        val proxy = binding.gofer()
        session.markWorkerPid(params.workerId, binding.pid)
        host.supervisor.markWorkerRecovered(params.workerId)
        return GoferInfo(proxy.asBinder(),host.leaseOf(binding,params))
    }

    override fun containerExited(code: Int) {
        requireSystem()
        session.containerExited(code)
    }

    private companion object { const val TAG = "SentryHostStub" }
}
