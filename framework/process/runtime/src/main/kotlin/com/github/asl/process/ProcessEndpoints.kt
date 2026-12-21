package com.github.asl.process

import android.content.Context
import android.database.ContentObserver
import android.os.Binder
import android.os.Bundle
import android.os.DeadObjectException
import android.os.IBinder
import android.os.RemoteException
import android.util.Log
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Same-UID facade for publishing and invoking cross-process `@BinderService` endpoints hosted in
 * `:boss` via [ProcessEndpointProvider].
 */
object ProcessEndpoints {
    private const val TAG = "ProcessEndpoints"
    private const val MAX_CALL_ATTEMPTS = 2
    private val REMOTE_POLL_DELAY = 50.milliseconds

    private val ioScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val lock = Any()
    private val active = LinkedHashSet<Registration>()
    private var observer: ContentObserver? = null

    /**
     * Registers [impl] for [endpoint] using [scope] to execute incoming `suspend` RPCs, returning
     * an idempotent handle that unregisters it on [AutoCloseable.close].
     */
    fun <T : Any> register(
        context: Context,
        endpoint: ProcessEndpoint<T>,
        impl: T,
        scope: CoroutineScope,
    ): AutoCloseable {
        val appContext = context.applicationContext
        val binder = endpoint.asBinder(impl, scope)
        val actualDescriptor = binder.interfaceDescriptor
        require(actualDescriptor == endpoint.descriptor) {
            "端点 ${endpoint.id} 需要接口 ${endpoint.descriptor}，实际为 $actualDescriptor"
        }
        val registration = Registration(appContext, endpoint.id, binder)
        synchronized(lock) {
            if (observer == null) {
                val created = object : ContentObserver(null) {
                    override fun onChange(selfChange: Boolean) {
                        syncAll()
                    }
                }
                appContext.contentResolver.registerContentObserver(
                    ProcessEndpointProvider.registryUri(appContext),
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

    /** Returns the latest live client for [endpoint], or `null` if none is registered. */
    fun <T : Any> find(context: Context, endpoint: ProcessEndpoint<T>): T? {
        ProcessEndpointProvider.activeRegistry()?.let { return it.find(endpoint) }
        val appContext = context.applicationContext
        val binder = resolveRemoteBinder(appContext, endpoint.id) ?: return null
        return wrapVerifiedClient(endpoint, binder)
    }

    /**
     * Invokes [block] on the latest live instance registered for [endpoint], waiting up to
     * [waitTimeout] for registration and bounding each RPC by [callTimeout].
     */
    suspend fun <T : Any, R> invoke(
        context: Context,
        endpoint: ProcessEndpoint<T>,
        waitTimeout: Duration = ProcessEndpointRegistry.DEFAULT_WAIT_TIMEOUT,
        callTimeout: Duration = ProcessEndpointRegistry.DEFAULT_CALL_TIMEOUT,
        block: suspend (T) -> R,
    ): R {
        ProcessEndpointProvider.activeRegistry()?.let { local ->
            return local.invoke(endpoint, waitTimeout, callTimeout, block)
        }
        val appContext = context.applicationContext
        var client = awaitRemoteClient(appContext, endpoint, waitTimeout)
        repeat(MAX_CALL_ATTEMPTS) { attempt ->
            try {
                return withTimeout(callTimeout) { block(client) }
            } catch (_: TimeoutCancellationException) {
                currentCoroutineContext().ensureActive()
                error("进程端点 ${endpoint.id} 调用超时（$callTimeout）")
            } catch (error: DeadObjectException) {
                if (attempt + 1 < MAX_CALL_ATTEMPTS) {
                    val replacement = find(appContext, endpoint)
                    if (replacement != null) {
                        client = replacement
                        return@repeat
                    }
                }
                throw IllegalStateException("进程端点 ${endpoint.id} 所在进程已退出", error)
            }
        }
        error("进程端点 ${endpoint.id} 调用失败")
    }

    private suspend fun <T : Any> awaitRemoteClient(
        appContext: Context,
        endpoint: ProcessEndpoint<T>,
        timeout: Duration,
    ): T {
        find(appContext, endpoint)?.let { return it }
        val found = withTimeoutOrNull(timeout) {
            while (true) {
                delay(REMOTE_POLL_DELAY)
                find(appContext, endpoint)?.let { return@withTimeoutOrNull it }
            }
            @Suppress("UNREACHABLE_CODE")
            null
        }
        return checkNotNull(found) {
            "进程端点 ${endpoint.id} 未注册（宿主进程未就绪或页面未打开）"
        }
    }

    private fun <T : Any> wrapVerifiedClient(endpoint: ProcessEndpoint<T>, binder: IBinder): T? {
        if (!binder.isBinderAlive) return null
        val descriptor = try {
            binder.interfaceDescriptor
        } catch (_: RemoteException) {
            return null
        }
        check(descriptor == endpoint.descriptor) {
            "端点 ${endpoint.id} 接口不匹配: 期望 ${endpoint.descriptor}，实际 $descriptor"
        }
        return endpoint.asClient(binder)
    }

    private fun resolveRemoteBinder(appContext: Context, endpointId: String): IBinder? {
        val reply = callProvider(
            appContext = appContext,
            method = ProcessEndpointProvider.METHOD_RESOLVE,
            endpointId = endpointId,
            extras = Bundle.EMPTY,
        )
        return reply?.getBinder(ProcessEndpointProvider.EXTRA_BINDER)
    }

    private fun callProvider(
        appContext: Context,
        method: String,
        endpointId: String,
        extras: Bundle,
    ): Bundle? {
        val authority = ProcessEndpointProvider.authority(appContext)
        val client = appContext.contentResolver.acquireUnstableContentProviderClient(authority)
            ?: throw IllegalStateException("无法连接 ProcessEndpointProvider: $authority")
        return client.use { it.call(method, endpointId, extras) }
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
        private val endpointId: String,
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
                    putBinder(ProcessEndpointProvider.EXTRA_BINDER, binder)
                }
                val reply = try {
                    callProvider(
                        appContext = appContext,
                        method = ProcessEndpointProvider.METHOD_REGISTER,
                        endpointId = endpointId,
                        extras = extras,
                    )
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (error: Exception) {
                    Log.w(TAG, "注册进程端点 $endpointId 失败，等待 Provider 就绪后重试", error)
                    return
                }
                val token = reply?.getBinder(ProcessEndpointProvider.EXTRA_PROVIDER)
                if (token == null) {
                    Log.w(TAG, "ProcessEndpointProvider 未返回会话令牌: $endpointId")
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

        // Best-effort cleanup when closing a handle; never crash the caller if :boss is gone.
        @Suppress("TooGenericExceptionCaught")
        private suspend fun remove() {
            mutex.withLock {
                val alive = providerToken?.pingBinder() == true
                providerToken = null
                if (!alive) return
                val extras = Bundle(1).apply {
                    putBinder(ProcessEndpointProvider.EXTRA_BINDER, binder)
                }
                try {
                    callProvider(
                        appContext = appContext,
                        method = ProcessEndpointProvider.METHOD_UNREGISTER,
                        endpointId = endpointId,
                        extras = extras,
                    )
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (error: Exception) {
                    Log.w(TAG, "注销进程端点 $endpointId 失败", error)
                }
            }
        }
    }
}
