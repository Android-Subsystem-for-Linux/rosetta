package com.github.rosetta.workers

import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.util.Log
import com.github.rosetta.a64shim.Executor
import com.github.rosetta.annotations.RosettaProcess
import com.github.rosetta.workers.parcel.AttachResult
import com.github.rosetta.workers.parcel.ExecutorConfig
import com.github.rosetta.workers.parcel.SpawnParams
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

/** isolated 进程只加载 a64shim,不引导 Go、不接收宿主路径。 */
@RosettaProcess(count = 512, name = "sandbox", isolated = true)
abstract class SandboxService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    @Volatile private var executor: Executor? = null
    private var shell: ISandbox? = null
    private var startParams: SpawnParams? = null

    private fun requireTrustedCaller() {
        check(Binder.getCallingUid() == applicationInfo.uid) { "Sandbox 只接受可信应用 UID" }
    }

    override fun onDestroy() {
        super.onDestroy()
        // 最后一条 AMS 绑定被撤销时在自身 UID 终结,也覆盖不响应 detach。
        Process.killProcess(Process.myPid())
    }

    override fun onBind(intent: Intent?): IBinder? {
        val params = intent?.getParcelableExtra<SpawnParams>(WorkerBindings.EXTRA_SPAWN_PARAMS)
            ?: return null
        check(params.role == SpawnParams.ROLE_EXECUTOR && params.specJson == null)
        shell?.let { check(startParams == params) { "Sandbox 启动描述不可变" }; return it.asBinder() }
        startParams = params
        val binder = object : ISandbox.Stub() {
            @Synchronized
            override fun attach(config: ExecutorConfig, memoryFile: ParcelFileDescriptor,
                control: ParcelFileDescriptor): AttachResult {
                requireTrustedCaller()
                try {
                    check(executor == null) { "Sandbox 重复引导" }
                    val native = Executor(config.native(), listOf(memoryFile.detachFd(),
                        control.detachFd()), applicationInfo.uid.toUInt())
                    executor = native
                    val ready = native.ready()
                    return AttachResult(ready.capacity.toLong(), ready.pid, ready.syscallTid)
                } catch (error: Throwable) {
                    Log.e("RosettaSandbox", "native attach failed", error)
                    throw IllegalStateException("native attach failed: ${error.message}", error)
                } finally {
                    memoryFile.close(); control.close()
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
