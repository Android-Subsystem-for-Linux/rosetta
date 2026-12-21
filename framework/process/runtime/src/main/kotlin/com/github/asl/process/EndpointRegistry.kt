package com.github.asl.process

import android.os.IBinder
import android.os.RemoteException
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull

/**
 * In-memory registry of cross-process same-UID `@BinderService` endpoints hosted by [BossService].
 *
 * Preserves registration order per endpoint so Activity recreation (new `onCreate` before old
 * `onDestroy`) never drops the active instance, and automatically evicts dead contributors via
 * [IBinder.linkToDeath].
 */
internal class EndpointRegistry {
    private class Entry(
        val name: String,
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

    fun register(name: String, binder: IBinder) {
        require(name.isNotBlank()) { "端点名称不能为空" }
        val descriptor = try {
            binder.interfaceDescriptor
        } catch (error: RemoteException) {
            throw IllegalStateException("端点 $name 贡献者已失效", error)
        }
        require(!descriptor.isNullOrBlank()) { "端点 $name 缺少 Binder 接口描述符" }

        synchronized(lock) {
            check(!closed) { "EndpointRegistry 已关闭" }
            val bucket = endpoints.getOrPut(name) { LinkedHashMap() }
            val existingDescriptor = bucket.values.firstOrNull()?.descriptor
            if (existingDescriptor != null && existingDescriptor != descriptor) {
                throw IllegalArgumentException(
                    "端点 $name 接口不匹配: 已注册 $existingDescriptor，收到 $descriptor",
                )
            }
            bucket.remove(binder)?.death?.close()
            val entry = try {
                Entry(name, binder, descriptor, ::onEntryDied)
            } catch (error: RemoteException) {
                if (bucket.isEmpty()) endpoints.remove(name)
                throw IllegalStateException("端点 $name 贡献者已退出", error)
            }
            bucket[binder] = entry
            revision.value += 1
        }
    }

    fun unregister(name: String, binder: IBinder) {
        synchronized(lock) {
            val bucket = endpoints[name] ?: return
            val removed = bucket.remove(binder) ?: return
            removed.death.close()
            if (bucket.isEmpty()) endpoints.remove(name)
            revision.value += 1
        }
    }

    suspend fun await(name: String, timeoutMs: Long): IBinder? {
        require(name.isNotBlank()) { "端点名称不能为空" }
        require(timeoutMs >= 0L) { "端点等待超时不能为负数: $timeoutMs" }
        latestAlive(name)?.let { return it }
        if (timeoutMs == 0L) return null
        return withTimeoutOrNull(timeoutMs.milliseconds) {
            var resolved: IBinder? = null
            revision.first {
                if (synchronized(lock) { closed }) return@first true
                resolved = latestAlive(name)
                resolved != null
            }
            resolved
        }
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

    private fun latestAlive(name: String): IBinder? {
        synchronized(lock) {
            val bucket = endpoints[name] ?: return null
            val iterator = bucket.values.iterator()
            var latest: Entry? = null
            while (iterator.hasNext()) {
                val entry = iterator.next()
                if (entry.binder.isBinderAlive) {
                    latest = entry
                } else {
                    iterator.remove()
                    entry.death.close()
                }
            }
            if (bucket.isEmpty()) endpoints.remove(name)
            return latest?.binder
        }
    }

    private fun onEntryDied(entry: Entry) {
        synchronized(lock) {
            val bucket = endpoints[entry.name] ?: return
            if (bucket[entry.binder] !== entry) return
            bucket.remove(entry.binder)
            entry.death.close()
            if (bucket.isEmpty()) endpoints.remove(entry.name)
            revision.value += 1
        }
    }
}
