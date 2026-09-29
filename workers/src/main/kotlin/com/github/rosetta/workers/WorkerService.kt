/* KSP 为每个槽位生成独立 Service。worker 不 FGS、不自持:
 * 全部启动输入经 bind Intent extras(SpawnParams)一次交付;
 * onBind 立即返回角色 stub,native init 在 Dispatchers.IO(init-latch);
 * 自终结合同:角色终结路径 stopSelf + killProcess。 */
package com.github.rosetta.workers

import android.content.Intent
import android.os.IBinder
import android.util.Log
import com.github.rosetta.annotations.RosettaProcess
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.MountResult
import com.github.rosetta.workers.parcel.MountSpec
import com.github.rosetta.workers.parcel.SentryState
import com.github.rosetta.workers.parcel.SpawnParams
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

@RosettaProcess(count = 512, name = "worker")
abstract class WorkerService : RosettaService() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var roleBinder: IBinder? = null

    override fun onBind(intent: Intent?): IBinder? {
        roleBinder?.let { return it }
        @Suppress("DEPRECATION")
        val params = intent?.getParcelableExtra<SpawnParams>(SupervisorHost.EXTRA_SPAWN_PARAMS)
            ?: run {
                Log.w(TAG, "onBind 缺 SpawnParams——非 supervisor 来源,拒绝")
                return null
            }
        val binder: IBinder = when (params.role) {
            SpawnParams.ROLE_SENTRY -> SentryStub(::selfTerminate)
            SpawnParams.ROLE_EXECUTOR -> AddressSpaceStub(::selfTerminate)
            SpawnParams.ROLE_GOFER -> GoferStub()
            else -> {
                Log.e(TAG, "未知角色 ${params.role}")
                return null
            }
        }
        roleBinder = binder
        Log.i(TAG, "槽 ${ownSlot()} 装配 role=${params.role} worker=${params.workerId}")
        scope.launch {
            /* native init 永不在主线程(线程纪律)。阶段 2 骨架:
             * 只完成 .so 加载;角色真逻辑阶段 3(sentry/gofer)/阶段 4(executor)。 */
            runCatching {
                System.loadLibrary(
                    if (params.role == SpawnParams.ROLE_EXECUTOR) "a64shim" else "gojni"
                )
            }.onFailure {
                Log.e(TAG, "加载 native 库失败: $it——安静自收")
                selfTerminate()
            }
        }
        return binder
    }

    /** 自终结合同:角色终结(detach/stop/失败)即安静收场。 */
    internal fun selfTerminate() {
        Log.i(TAG, "槽 ${ownSlot()} 自终结合同履行")
        stopSelf()
        scope.cancel()
        android.os.Process.killProcess(android.os.Process.myPid())
    }

    /** 本实例槽号 = KSP 子类序号(ProcessN → N)。 */
    private fun ownSlot(): Int =
        javaClass.simpleName.removePrefix("Process").toIntOrNull() ?: -1

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
    }

    companion object {
        private const val TAG = "WorkerService"
    }
}

/* —— 角色 stub(阶段 2 骨架:接口形状就位,真逻辑阶段 3/4 接入)—— */

private class SentryStub(private val terminate: () -> Unit) : ISentry.Stub() {
    @Volatile
    private var session: ISentrySession? = null

    override fun attach(session: ISentrySession): SentryState {
        this.session = session
        // TODO(阶段3): 按 SpawnParams.specJson 建内核运行时(stage)。
        return SentryState(ContainerInfo.STATE_CREATED, 0)
    }

    override fun start(stdio: Array<android.os.ParcelFileDescriptor?>) {
        // TODO(阶段3): 启动容器 init,stdio 落位。
    }

    override fun pause() {}
    override fun resume() {}
    override fun signal(signo: Int) {}

    override fun stop() {
        terminate()
    }

    override fun state(): SentryState = SentryState(ContainerInfo.STATE_CREATED, 0)

    override fun exec(argv: Array<String>, stdio: Array<android.os.ParcelFileDescriptor?>): IExecSession {
        throw UnsupportedOperationException("exec 阶段 3 接入")
    }
}

private class AddressSpaceStub(private val terminate: () -> Unit) : IAddressSpace.Stub() {
    override fun attach(systrapFds: Array<android.os.ParcelFileDescriptor>): Long {
        // TODO(阶段4): uniffi 直起 worker 运行时并回报真实容量。
        return 1L shl 40
    }

    override fun detach() {
        terminate()
    }
}

private class GoferStub : IGofer.Stub() {
    override fun attachMounts(sources: MutableList<MountSpec>): Array<MountResult> {
        // TODO(阶段3): LISAFS 服务与 socketpair 端点。
        return emptyArray()
    }
}
