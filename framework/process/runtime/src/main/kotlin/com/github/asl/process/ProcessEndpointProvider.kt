package com.github.asl.process

import android.content.Context
import android.content.pm.ProviderInfo
import android.net.Uri
import android.os.Binder
import android.os.Bundle
import android.os.IBinder
import android.os.Process
import android.util.Log
import com.github.asl.foundation.os.BaseContentProvider
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

/**
 * Non-exported same-UID `:boss` [ContentProvider] hosting the process-wide
 * [ProcessEndpointRegistry] for cross-process `@BinderService` registration and discovery.
 */
class ProcessEndpointProvider : BaseContentProvider("仅支持同 UID call() 端点注册与查询") {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val registry = ProcessEndpointRegistry()
    private val providerToken = Binder()
    private lateinit var application: Context

    @Volatile
    private var published = false

    override fun attachInfo(context: Context?, info: ProviderInfo?) {
        published = !info?.authority.isNullOrBlank()
        super.attachInfo(context, info)
    }

    override fun onCreate(): Boolean {
        application = requireNotNull(context).applicationContext
        if (published) {
            activeRegistryRef.set(registry)
            scope.launch {
                runCatching {
                    application.contentResolver.notifyChange(registryUri(application), null)
                }.onFailure { error ->
                    Log.w(TAG, "通知进程端点注册表就绪失败", error)
                }
            }
        }
        return true
    }

    override fun call(method: String, arg: String?, extras: Bundle?): Bundle {
        val caller = Binder.getCallingUid()
        if (caller != Process.myUid()) {
            throw SecurityException("进程端点注册仅限同 UID 进程: $caller")
        }
        return when (method) {
            METHOD_REGISTER -> {
                val endpointId = requireEndpointId(method, arg)
                val binder = requireBinder(method, endpointId, extras)
                check(scope.isActive) { "Provider 已关闭" }
                registry.register(endpointId, binder)
                Bundle(1).apply { putBinder(EXTRA_PROVIDER, providerToken) }
            }

            METHOD_UNREGISTER -> {
                val endpointId = requireEndpointId(method, arg)
                val binder = requireBinder(method, endpointId, extras)
                registry.unregister(endpointId, binder)
                Bundle.EMPTY
            }

            METHOD_RESOLVE -> {
                val endpointId = requireEndpointId(method, arg)
                val binder = registry.findBinder(endpointId)
                Bundle(1).apply {
                    if (binder != null) putBinder(EXTRA_BINDER, binder)
                }
            }

            else -> throw UnsupportedOperationException(
                "未知 ProcessEndpointProvider call 方法: $method",
            )
        }
    }

    fun <T : Any> findEndpoint(endpoint: ProcessEndpoint<T>): T? = registry.find(endpoint)

    override fun shutdown() {
        activeRegistryRef.compareAndSet(registry, null)
        scope.cancel("Provider 已关闭")
        registry.close()
        super.shutdown()
    }

    private fun requireEndpointId(method: String, arg: String?): String =
        requireNotNull(arg?.takeIf(String::isNotBlank)) {
            "ProcessEndpointProvider call($method) 缺少端点 id"
        }

    private fun requireBinder(method: String, endpointId: String, extras: Bundle?): IBinder {
        val payload = requireNotNull(extras) {
            "ProcessEndpointProvider call($method) 缺少参数 Bundle: $endpointId"
        }
        return requireNotNull(payload.getBinder(EXTRA_BINDER)) {
            "ProcessEndpointProvider call($method) 缺少端点 Binder: $endpointId"
        }
    }

    companion object {
        const val METHOD_REGISTER = "register_endpoint"
        const val METHOD_UNREGISTER = "unregister_endpoint"
        const val METHOD_RESOLVE = "resolve_endpoint"
        const val EXTRA_BINDER = "binder"
        const val EXTRA_PROVIDER = "provider"

        private const val TAG = "ProcessEndpointProvider"
        private val activeRegistryRef = AtomicReference<ProcessEndpointRegistry?>(null)

        fun authority(context: Context): String = "${context.packageName}.endpoints"

        fun registryUri(context: Context): Uri = Uri.Builder()
            .scheme("content")
            .authority(authority(context))
            .path("/endpoints")
            .build()

        internal fun activeRegistry(): ProcessEndpointRegistry? = activeRegistryRef.get()
    }
}
