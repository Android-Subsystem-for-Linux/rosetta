package com.github.rosetta.devtools

import android.content.Context
import android.database.ContentObserver
import android.os.Binder
import android.os.Bundle
import android.os.IBinder
import android.util.Log
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/**
 * Same-UID client facade for registering `@BinderService` extensions into `:supervisor`'s
 * [DevToolsProvider] via `ContentProvider.call`.
 */
object DevToolsExtensions {
    private const val TAG = "DevToolsExtensions"

    private val ioScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val lock = Any()
    private val active = LinkedHashSet<Registration>()
    private var observer: ContentObserver? = null

    /**
     * Registers [impl] for extension [point] using [scope] to execute incoming `suspend` RPCs,
     * returning an idempotent handle that unregisters it on [AutoCloseable.close].
     */
    fun <T : Any> register(
        context: Context,
        point: DevToolsExtensionPoint<T>,
        impl: T,
        scope: CoroutineScope,
    ): AutoCloseable {
        val appContext = context.applicationContext
        val binder = point.asBinder(impl, scope)
        val actualDescriptor = binder.interfaceDescriptor
        require(actualDescriptor == point.descriptor) {
            "扩展点 ${point.id} 需要接口 ${point.descriptor}，实际为 $actualDescriptor"
        }
        val registration = Registration(appContext, point.id, binder)
        synchronized(lock) {
            if (observer == null) {
                val created = object : ContentObserver(null) {
                    override fun onChange(selfChange: Boolean) {
                        syncAll()
                    }
                }
                appContext.contentResolver.registerContentObserver(
                    DevToolsProvider.registryUri(appContext),
                    false,
                    created,
                )
                observer = created
            }
            active.add(registration)
        }
        ioScope.launch { registration.push() }
        return registration
    }

    private fun syncAll() {
        val snapshot = synchronized(lock) { active.toList() }
        for (registration in snapshot) {
            ioScope.launch { registration.push() }
        }
    }

    private fun detach(registration: Registration, appContext: Context) {
        val toUnregister = synchronized(lock) {
            if (!active.remove(registration) || active.isNotEmpty()) return@synchronized null
            observer.also { observer = null }
        }
        if (toUnregister != null) {
            appContext.contentResolver.unregisterContentObserver(toUnregister)
        }
    }

    private class Registration(
        private val appContext: Context,
        private val pointId: String,
        private val binder: Binder,
    ) : AutoCloseable {
        private val closed = AtomicBoolean(false)
        private val mutex = Mutex()
        private var providerToken: IBinder? = null

        // Cross-process registration boundary: provider restarts or crashes surface as runtime errors.
        @Suppress("TooGenericExceptionCaught")
        suspend fun push() {
            mutex.withLock {
                if (closed.get()) return
                if (providerToken?.pingBinder() == true) return
                providerToken = null
                val extras = Bundle(1).apply {
                    putBinder(DevToolsProvider.EXTRA_BINDER, binder)
                }
                val reply = try {
                    callUnstable(DevToolsProvider.METHOD_REGISTER, extras)
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (error: Exception) {
                    Log.w(TAG, "注册 DevTools 扩展点 $pointId 失败，等待 Provider 就绪后重试", error)
                    return
                }
                val token = reply?.getBinder(DevToolsProvider.EXTRA_PROVIDER)
                if (token == null) {
                    Log.w(TAG, "DevToolsProvider 未返回会话令牌: $pointId")
                    return
                }
                providerToken = token
            }
        }

        override fun close() {
            if (!closed.compareAndSet(false, true)) return
            detach(this, appContext)
            ioScope.launch { remove() }
        }

        // Best-effort cleanup when closing a handle; never crash the caller if :supervisor is gone.
        @Suppress("TooGenericExceptionCaught")
        private suspend fun remove() {
            mutex.withLock {
                val alive = providerToken?.pingBinder() == true
                providerToken = null
                if (!alive) return
                val extras = Bundle(1).apply {
                    putBinder(DevToolsProvider.EXTRA_BINDER, binder)
                }
                try {
                    callUnstable(DevToolsProvider.METHOD_UNREGISTER, extras)
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (error: Exception) {
                    Log.w(TAG, "注销 DevTools 扩展点 $pointId 失败", error)
                }
            }
        }

        private fun callUnstable(method: String, extras: Bundle): Bundle? {
            val authority = DevToolsProvider.authority(appContext)
            val client = appContext.contentResolver.acquireUnstableContentProviderClient(authority)
                ?: throw IllegalStateException("无法连接 DevToolsProvider: $authority")
            return client.use { it.call(method, pointId, extras) }
        }
    }
}
