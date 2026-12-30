/* sentry 进程的反向绑定实现：EmployeeHost、进程内 EROFS 资产池与 executor 生命周期包装，供 Go 经 gobind 反向调用。
 * IExecutor 通信由 Go 侧直走 libbinder_ndk；Kotlin 仅负责 spawn、重要绑定与原 EmployeeControl Binder 死亡确认。
 * host 死亡即 Supervisor 死亡，等待它重启后经 attachHost 换上新的 host。 */
package com.github.asl.sys.sentry

import android.content.Context
import android.os.IBinder
import android.system.OsConstants
import android.util.Log
import com.github.asl.binder.BinderRpc
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import com.github.asl.foundation.io.AssetSlices
import com.github.asl.foundation.os.LibBinderNdk
import com.github.asl.parcel.hosted.ExecutorArguments
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.process.EmployeeHost
import com.github.asl.sys.sentry.gobind.proxy.AssetSlice as GobindAssetSlice
import com.github.asl.sys.sentry.gobind.proxy.SentryHostProxy
import com.github.asl.sys.sentry.gobind.proxy.SpawnedExecutor
import com.github.asl.sys.sentry.gobind.proxy.USBOpenResult
import com.github.asl.sys.sentry.usb.UsbHostSession
import java.io.FileNotFoundException
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext

internal class SentryHostBinderAdapter(
    private val context: Context,
    private val assetPool: AssetSlices.Pool,
    private val host: EmployeeHost,
    private val children: SentryChildBindings,
    private val executorType: EmployeeType,
    private val usbSessionProvider: () -> UsbHostSession?,
    private val onExit: (Int) -> Unit,
    onSupervisorLost: () -> Unit,
) : SentryHostProxy,
    AutoCloseable {
    private val hostDeath: DeathHandle? = runCatching {
        BinderRpc.binderOf(host).linkDeathHandle(onSupervisorLost)
    }.onFailure { Log.w(TAG, "host linkToDeath 装配失败: $it") }.getOrNull()

    override fun close() {
        hostDeath?.close()
    }

    override suspend fun openAssetSlice(name: String): GobindAssetSlice =
        withContext(Dispatchers.IO) {
            coroutineContext.ensureActive()
            try {
                assetPool.dup(name) {
                    AssetSlices.openErofsSlice(
                        context = context,
                        imageName = name,
                        cacheSubdir = ASSET_CACHE_SUBDIR,
                        requireSharedMapping = true,
                    )
                }.use { slice ->
                    coroutineContext.ensureActive()
                    GobindAssetSlice(
                        fd = slice.fd.detachFd().toLong(),
                        offset = slice.offset,
                        length = slice.length,
                        errno = 0L,
                    )
                }
            } catch (_: FileNotFoundException) {
                GobindAssetSlice(
                    fd = -1L,
                    offset = 0L,
                    length = 0L,
                    errno = OsConstants.ENOENT.toLong(),
                )
            }
        }

    override suspend fun spawnExecutor(nativeThreads: Long): SpawnedExecutor {
        val spawned = host.spawn(
            EmployeeRequest(executorType, ExecutorArguments(nativeThreads.toInt())),
        )
        var retained = false
        try {
            children.retainExecutor(spawned.employee)
            retained = true
            return SpawnedExecutorImpl(spawned.employee, spawned.endpoint, host, children)
        } finally {
            if (!retained) {
                withContext(NonCancellable) {
                    runCatching { host.stop(spawned.id) }.onFailure {}
                }
            }
        }
    }

    override suspend fun ensureSingleton(employeeType: String) {
        host.ensureSingleton(EmployeeType(employeeType))
    }

    override suspend fun openUSBDevice(deviceID: Long, requestPermission: Boolean): USBOpenResult {
        val session = usbSessionProvider() ?: return UsbHostSession.errorResult(OsConstants.ENODEV)
        return session.openDevice(deviceID, requestPermission)
    }

    override fun releaseUSBLease() {
        usbSessionProvider()?.releaseLease()
    }

    override fun containerExited(code: Long) = onExit(code.toInt())

    private class SpawnedExecutorImpl(
        private val employee: EmployeeRef,
        endpoint: IBinder,
        private val host: EmployeeHost,
        private val children: SentryChildBindings,
    ) : SpawnedExecutor {
        private val pendingEndpoint = AtomicReference<IBinder?>(endpoint)

        override fun id(): String = employee.id.value

        override fun takeBinder(): Long {
            val binder = pendingEndpoint.getAndSet(null) ?: return 0L
            return LibBinderNdk.fromJavaBinder(binder)
        }

        override suspend fun detach() {
            children.awaitExecutorDeath(employee)
        }

        override suspend fun abort() {
            withContext(NonCancellable) {
                try {
                    host.stop(employee.id)
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Throwable) {
                }
                children.awaitExecutorDeath(employee)
            }
        }
    }

    private companion object {
        const val TAG = "SentryHostBinderAdapter"
        const val ASSET_CACHE_SUBDIR = "asset-fd"
    }
}
