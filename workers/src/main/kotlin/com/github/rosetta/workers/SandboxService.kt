package com.github.rosetta.workers

import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import com.github.rosetta.a64shim.CacheHost
import com.github.rosetta.a64shim.CacheReference
import com.github.rosetta.a64shim.Executor
import com.github.rosetta.annotations.RosettaProcess
import com.github.rosetta.workers.parcel.AttachResult
import com.github.rosetta.workers.parcel.CacheKey
import com.github.rosetta.workers.parcel.ExecutorConfig
import com.github.rosetta.workers.parcel.SpawnParams
import com.github.rosetta.workers.parcel.WorkerIdentity
import com.sun.jna.Native
import java.util.UUID
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

/** isolated 进程只加载 a64shim,不引导 Go、不接收宿主路径。 */
@RosettaProcess(count = 512, name = "sandbox", isolated = true)
abstract class SandboxService : Service() {
    private val instanceId = UUID.randomUUID().toString()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    @Volatile private var executor: Executor? = null
    @Volatile private var host: ISupervisor? = null
    private var shell: ISandbox? = null

    private fun requireTrustedCaller() {
        check(Binder.getCallingUid() == applicationInfo.uid) { "Sandbox 只接受可信应用 UID" }
    }

    override fun onDestroy() {
        super.onDestroy()
        // 最后一条 AMS 绑定被撤销时在自身 UID 终结,也覆盖不响应 detach。
        Process.killProcess(Process.myPid())
    }

    override fun onBind(intent: Intent?): IBinder? {
        shell?.let { return it.asBinder() }
        @Suppress("DEPRECATION")
        val params = intent?.getParcelableExtra<SpawnParams>(WorkerBindings.EXTRA_SPAWN_PARAMS)
            ?: return null
        check(params.role == SpawnParams.ROLE_EXECUTOR && params.specJson == null)
        val nativeCache = object : CacheHost {
            override fun openCacheRead(key: CacheReference): Int {
                // Rust 常驻执行线程频繁回调;让 JNA 在线程结束时解除 ART
                // 登记,避免每个冷块都重新 Attach/DetachCurrentThread。
                Native.detach(false)
                return runCatching { host?.openCacheRead(CacheKey.fromNative(key))?.detachFd() ?: -1 }.getOrDefault(-1)
            }
            override fun openCacheWrite(key: CacheReference): Int {
                Native.detach(false)
                return runCatching { host?.openCacheWrite(CacheKey.fromNative(key))?.detachFd() ?: -1 }.getOrDefault(-1)
            }
        }
        val binder = object : ISandbox.Stub() {
            override fun identity() = WorkerIdentity(params.workerId, params.requestId,
                params.containerId, params.role, Process.myPid(), Process.myUid(), instanceId)

            override fun register(supervisor: ISupervisor) {
                requireTrustedCaller()
                supervisor.registerSandbox(identity(), this)
                host = supervisor
            }

            @Synchronized
            override fun attach(config: ExecutorConfig, memoryFile: ParcelFileDescriptor,
                courier: ParcelFileDescriptor, control: ParcelFileDescriptor): AttachResult {
                requireTrustedCaller()
                try {
                    check(executor == null && host != null) { "Sandbox 未登记或重复引导" }
                    System.setProperty("jna.nounpack", "true")
                    val native = Executor(config.native(), listOf(memoryFile.detachFd(),
                        courier.detachFd(), control.detachFd()), applicationInfo.uid.toUInt(), nativeCache)
                    executor = native
                    val ready = native.ready()
                    return AttachResult(ready.capacity.toLong(), ready.pid, ready.syscallTid)
                } finally {
                    memoryFile.close(); courier.close(); control.close()
                }
            }

            override fun createThread(sysmsgId: Long): Int {
                requireTrustedCaller()
                require(sysmsgId in 0..UInt.MAX_VALUE.toLong())
                return requireNotNull(executor).createThread(sysmsgId.toUInt())
            }

            override fun startThread(sysmsgId: Long) {
                requireTrustedCaller()
                require(sysmsgId in 0..UInt.MAX_VALUE.toLong())
                requireNotNull(executor).startThread(sysmsgId.toUInt())
            }

            override fun detach() {
                requireTrustedCaller()
                scope.launch {
                    executor?.stop()
                    stopSelf()
                    Process.killProcess(Process.myPid())
                }
            }
        }
        shell = binder
        return binder
    }
}
