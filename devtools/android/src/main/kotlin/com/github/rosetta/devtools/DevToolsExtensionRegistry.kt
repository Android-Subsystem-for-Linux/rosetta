package com.github.rosetta.devtools

import android.os.DeadObjectException
import android.os.IBinder
import android.os.RemoteException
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
 * In-process registry of cross-process `@BinderService` extensions owned by [DevToolsProvider].
 *
 * Preserves registration order per extension point so Activity recreation (new `onCreate` before
 * old `onDestroy`) never drops the active instance, and automatically evicts dead contributors via
 * [IBinder.linkToDeath].
 */
internal class DevToolsExtensionRegistry {
    private class Entry(
        val pointId: String,
        val binder: IBinder,
        val descriptor: String,
        onDied: (Entry) -> Unit,
    ) {
        val death = IBinder.DeathRecipient { onDied(this) }
    }

    private val lock = Any()
    private val points = HashMap<String, LinkedHashMap<IBinder, Entry>>()
    private val revision = MutableStateFlow(0L)
    private var closed = false

    fun register(pointId: String, binder: IBinder) {
        require(pointId.isNotBlank()) { "扩展点 id 不能为空" }
        val descriptor = try {
            binder.interfaceDescriptor
        } catch (error: RemoteException) {
            throw IllegalStateException("扩展点 $pointId 贡献者已失效", error)
        }
        require(!descriptor.isNullOrBlank()) { "扩展点 $pointId 缺少 Binder 接口描述符" }

        synchronized(lock) {
            check(!closed) { "DevTools 扩展注册表已关闭" }
            val bucket = points.getOrPut(pointId) { LinkedHashMap() }
            val existingDescriptor = bucket.values.firstOrNull()?.descriptor
            if (existingDescriptor != null && existingDescriptor != descriptor) {
                throw IllegalArgumentException(
                    "扩展点 $pointId 接口不匹配: 已注册 $existingDescriptor，收到 $descriptor",
                )
            }
            bucket.remove(binder)?.let { previous ->
                unlinkQuietly(previous.binder, previous.death)
            }
            val entry = Entry(pointId, binder, descriptor, ::onEntryDied)
            try {
                binder.linkToDeath(entry.death, 0)
            } catch (error: RemoteException) {
                if (bucket.isEmpty()) points.remove(pointId)
                throw IllegalStateException("扩展点 $pointId 贡献者已退出", error)
            }
            bucket[binder] = entry
            revision.value += 1
        }
    }

    fun unregister(pointId: String, binder: IBinder): Boolean {
        synchronized(lock) {
            val bucket = points[pointId] ?: return false
            val removed = bucket.remove(binder) ?: return false
            unlinkQuietly(removed.binder, removed.death)
            if (bucket.isEmpty()) points.remove(pointId)
            revision.value += 1
            return true
        }
    }

    fun <T : Any> find(point: DevToolsExtensionPoint<T>): T? =
        latestAliveEntry(point)?.let { point.asClient(it.binder) }

    suspend fun <T : Any, R> invoke(
        point: DevToolsExtensionPoint<T>,
        waitTimeout: Duration = DEFAULT_WAIT_TIMEOUT,
        callTimeout: Duration = DEFAULT_CALL_TIMEOUT,
        block: suspend (T) -> R,
    ): R {
        var entry = awaitEntry(point, waitTimeout)
        repeat(MAX_CALL_ATTEMPTS) { attempt ->
            val client = point.asClient(entry.binder)
            try {
                return withTimeout(callTimeout) { block(client) }
            } catch (_: TimeoutCancellationException) {
                currentCoroutineContext().ensureActive()
                error("devtools 扩展点 ${point.id} 调用超时（$callTimeout）")
            } catch (error: DeadObjectException) {
                evictEntry(entry)
                if (attempt + 1 < MAX_CALL_ATTEMPTS) {
                    val replacement = latestAliveEntry(point)
                    if (replacement != null) {
                        entry = replacement
                        return@repeat
                    }
                }
                throw IllegalStateException("devtools 扩展点 ${point.id} 所在进程已退出", error)
            }
        }
        error("devtools 扩展点 ${point.id} 调用失败")
    }

    fun close() {
        synchronized(lock) {
            if (closed) return
            closed = true
            for (bucket in points.values) {
                for (entry in bucket.values) {
                    unlinkQuietly(entry.binder, entry.death)
                }
            }
            points.clear()
            revision.value += 1
        }
    }

    private suspend fun <T : Any> awaitEntry(
        point: DevToolsExtensionPoint<T>,
        timeout: Duration,
    ): Entry {
        latestAliveEntry(point)?.let { return it }
        val found = withTimeoutOrNull(timeout) {
            var resolved: Entry? = null
            revision.first {
                synchronized(lock) {
                    check(!closed) { "DevTools 扩展注册表已关闭" }
                }
                resolved = latestAliveEntry(point)
                resolved != null
            }
            resolved
        }
        return checkNotNull(found) {
            "devtools 扩展点 ${point.id} 未注册（宿主进程未就绪或页面未打开）"
        }
    }

    private fun <T : Any> latestAliveEntry(point: DevToolsExtensionPoint<T>): Entry? {
        synchronized(lock) {
            val bucket = points[point.id] ?: return null
            val iterator = bucket.values.iterator()
            var latest: Entry? = null
            while (iterator.hasNext()) {
                val entry = iterator.next()
                if (!entry.binder.isBinderAlive) {
                    unlinkQuietly(entry.binder, entry.death)
                    iterator.remove()
                    continue
                }
                check(entry.descriptor == point.descriptor) {
                    "扩展点 ${point.id} 接口不匹配: 期望 ${point.descriptor}，实际 ${entry.descriptor}"
                }
                latest = entry
            }
            if (bucket.isEmpty()) points.remove(point.id)
            return latest
        }
    }

    private fun onEntryDied(entry: Entry) {
        evictEntry(entry)
    }

    private fun evictEntry(entry: Entry) {
        synchronized(lock) {
            val bucket = points[entry.pointId] ?: return
            if (bucket[entry.binder] !== entry) return
            bucket.remove(entry.binder)
            unlinkQuietly(entry.binder, entry.death)
            if (bucket.isEmpty()) points.remove(entry.pointId)
            revision.value += 1
        }
    }

    companion object {
        private const val MAX_CALL_ATTEMPTS = 2
        val DEFAULT_WAIT_TIMEOUT: Duration = 3.seconds
        val DEFAULT_CALL_TIMEOUT: Duration = 10.seconds

        private fun unlinkQuietly(binder: IBinder, recipient: IBinder.DeathRecipient) {
            try {
                binder.unlinkToDeath(recipient, 0)
            } catch (_: NoSuchElementException) {
                // Already unlinked.
            }
        }
    }
}
