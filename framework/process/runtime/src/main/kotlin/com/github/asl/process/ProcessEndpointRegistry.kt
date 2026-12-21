package com.github.asl.process

import android.os.DeadObjectException
import android.os.IBinder
import android.os.RemoteException
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull

/**
 * In-process registry of cross-process same-UID `@BinderService` endpoints hosted by
 * [ProcessEndpointProvider].
 *
 * Preserves registration order per endpoint so Activity recreation (new `onCreate` before old
 * `onDestroy`) never drops the active instance, and automatically evicts dead contributors via
 * [IBinder.linkToDeath].
 */
class ProcessEndpointRegistry {
    private class Entry(
        val endpointId: String,
        val binder: IBinder,
        val descriptor: String,
        onDied: (Entry) -> Unit,
    ) {
        val death: DeathHandle = binder.linkDeathHandle { onDied(this) }
    }

    private val lock = Any()
    private val endpoints = HashMap<String, LinkedHashMap<IBinder, Entry>>()
    private val revision = MutableStateFlow(0L)
    private var closed = false

    fun register(endpointId: String, binder: IBinder) {
        require(endpointId.isNotBlank()) { "端点 id 不能为空" }
        val descriptor = try {
            binder.interfaceDescriptor
        } catch (error: RemoteException) {
            throw IllegalStateException("端点 $endpointId 贡献者已失效", error)
        }
        require(!descriptor.isNullOrBlank()) { "端点 $endpointId 缺少 Binder 接口描述符" }

        synchronized(lock) {
            check(!closed) { "进程端点注册表已关闭" }
            val bucket = endpoints.getOrPut(endpointId) { LinkedHashMap() }
            val existingDescriptor = bucket.values.firstOrNull()?.descriptor
            if (existingDescriptor != null && existingDescriptor != descriptor) {
                throw IllegalArgumentException(
                    "端点 $endpointId 接口不匹配: 已注册 $existingDescriptor，收到 $descriptor",
                )
            }
            bucket.remove(binder)?.death?.close()
            val entry = try {
                Entry(endpointId, binder, descriptor, ::onEntryDied)
            } catch (error: RemoteException) {
                if (bucket.isEmpty()) endpoints.remove(endpointId)
                throw IllegalStateException("端点 $endpointId 贡献者已退出", error)
            }
            bucket[binder] = entry
            revision.value += 1
        }
    }

    fun unregister(endpointId: String, binder: IBinder): Boolean {
        synchronized(lock) {
            val bucket = endpoints[endpointId] ?: return false
            val removed = bucket.remove(binder) ?: return false
            removed.death.close()
            if (bucket.isEmpty()) endpoints.remove(endpointId)
            revision.value += 1
            return true
        }
    }

    fun findBinder(endpointId: String): IBinder? {
        require(endpointId.isNotBlank()) { "端点 id 不能为空" }
        return latestAliveEntry(endpointId, expectedDescriptor = null)?.binder
    }

    fun <T : Any> find(endpoint: ProcessEndpoint<T>): T? =
        latestAliveEntry(endpoint.id, endpoint.descriptor)?.let { endpoint.asClient(it.binder) }

    suspend fun <T : Any, R> invoke(
        endpoint: ProcessEndpoint<T>,
        waitTimeout: Duration = DEFAULT_WAIT_TIMEOUT,
        callTimeout: Duration = DEFAULT_CALL_TIMEOUT,
        block: suspend (T) -> R,
    ): R {
        var entry = awaitEntry(endpoint, waitTimeout)
        repeat(MAX_CALL_ATTEMPTS) { attempt ->
            val client = endpoint.asClient(entry.binder)
            try {
                return withTimeout(callTimeout) { block(client) }
            } catch (_: TimeoutCancellationException) {
                currentCoroutineContext().ensureActive()
                error("进程端点 ${endpoint.id} 调用超时（$callTimeout）")
            } catch (error: DeadObjectException) {
                evictEntry(entry)
                if (attempt + 1 < MAX_CALL_ATTEMPTS) {
                    val replacement = latestAliveEntry(endpoint.id, endpoint.descriptor)
                    if (replacement != null) {
                        entry = replacement
                        return@repeat
                    }
                }
                throw IllegalStateException("进程端点 ${endpoint.id} 所在进程已退出", error)
            }
        }
        error("进程端点 ${endpoint.id} 调用失败")
    }

    fun close() {
        synchronized(lock) {
            if (closed) return
            closed = true
            for (bucket in endpoints.values) {
                for (entry in bucket.values) {
                    entry.death.close()
                }
            }
            endpoints.clear()
            revision.value += 1
        }
    }

    private suspend fun <T : Any> awaitEntry(
        endpoint: ProcessEndpoint<T>,
        timeout: Duration,
    ): Entry {
        latestAliveEntry(endpoint.id, endpoint.descriptor)?.let { return it }
        val found = withTimeoutOrNull(timeout) {
            var resolved: Entry? = null
            revision.first {
                synchronized(lock) {
                    check(!closed) { "进程端点注册表已关闭" }
                }
                resolved = latestAliveEntry(endpoint.id, endpoint.descriptor)
                resolved != null
            }
            resolved
        }
        return checkNotNull(found) {
            "进程端点 ${endpoint.id} 未注册（宿主进程未就绪或页面未打开）"
        }
    }

    private fun latestAliveEntry(endpointId: String, expectedDescriptor: String?): Entry? {
        synchronized(lock) {
            val bucket = endpoints[endpointId] ?: return null
            val iterator = bucket.values.iterator()
            var latest: Entry? = null
            while (iterator.hasNext()) {
                val entry = iterator.next()
                if (!entry.binder.isBinderAlive) {
                    entry.death.close()
                    iterator.remove()
                    continue
                }
                if (expectedDescriptor != null) {
                    check(entry.descriptor == expectedDescriptor) {
                        "端点 $endpointId 接口不匹配: 期望 $expectedDescriptor，实际 ${entry.descriptor}"
                    }
                }
                latest = entry
            }
            if (bucket.isEmpty()) endpoints.remove(endpointId)
            return latest
        }
    }

    private fun onEntryDied(entry: Entry) {
        evictEntry(entry)
    }

    private fun evictEntry(entry: Entry) {
        synchronized(lock) {
            val bucket = endpoints[entry.endpointId] ?: return
            if (bucket[entry.binder] !== entry) return
            bucket.remove(entry.binder)
            entry.death.close()
            if (bucket.isEmpty()) endpoints.remove(entry.endpointId)
            revision.value += 1
        }
    }

    companion object {
        private const val MAX_CALL_ATTEMPTS = 2
        val DEFAULT_WAIT_TIMEOUT: Duration = 3.seconds
        val DEFAULT_CALL_TIMEOUT: Duration = 10.seconds
    }
}
