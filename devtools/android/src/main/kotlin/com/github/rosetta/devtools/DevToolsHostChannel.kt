package com.github.rosetta.devtools

import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import androidx.core.content.ContextCompat
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withTimeout

/**
 * Same-UID cross-process notification bus from `:supervisor` (`DevToolsCommand`) to the main
 * application process. The main process registers handlers dynamically via [register] using
 * `RECEIVER_NOT_EXPORTED`, keeping third-party apps blocked on API 29–37 without manifest
 * components or Hilt dependencies.
 */
object DevToolsHostChannel {
    private const val ACTION_EVENT = "com.github.rosetta.devtools.action.APP_EVENT"
    private const val EXTRA_PAYLOAD = "com.github.rosetta.devtools.extra.PAYLOAD"
    private const val RESULT_ERROR = Activity.RESULT_FIRST_USER
    private val DEFAULT_TIMEOUT = 5.seconds

    private val lock = Any()
    private val handlers = LinkedHashSet<DevToolsEventHandler>()

    private val receiver = object : BroadcastReceiver() {
        // Cross-process boundary: surface handler failures back through ordered broadcast result.
        @Suppress("TooGenericExceptionCaught")
        override fun onReceive(context: Context, intent: Intent) {
            val payload = intent.getByteArrayExtra(EXTRA_PAYLOAD)
            if (payload == null) {
                resultCode = RESULT_ERROR
                resultData = "devtools app_event 缺少载荷"
                return
            }
            val event = try {
                AppEvent.parseFrom(payload)
            } catch (error: Exception) {
                resultCode = RESULT_ERROR
                resultData = "解析 AppEvent 失败: ${error.message ?: error.javaClass.simpleName}"
                return
            }
            val snapshot = synchronized(lock) { handlers.toList() }
            for (handler in snapshot) {
                try {
                    if (handler.onEvent(event)) {
                        resultCode = Activity.RESULT_OK
                        resultData = null
                        return
                    }
                } catch (error: Exception) {
                    resultCode = RESULT_ERROR
                    resultData = error.message ?: error.javaClass.simpleName
                    return
                }
            }
        }
    }

    /** Registers [handler] on the calling process and returns an idempotent handle to unregister. */
    fun register(context: Context, handler: DevToolsEventHandler): AutoCloseable {
        val appContext = context.applicationContext
        synchronized(lock) {
            check(handler !in handlers) { "DevToolsEventHandler 已注册" }
            if (handlers.isEmpty()) {
                ContextCompat.registerReceiver(
                    appContext,
                    receiver,
                    IntentFilter(ACTION_EVENT),
                    ContextCompat.RECEIVER_NOT_EXPORTED,
                )
            }
            handlers.add(handler)
        }
        val closed = AtomicBoolean(false)
        return AutoCloseable {
            if (!closed.compareAndSet(false, true)) return@AutoCloseable
            synchronized(lock) {
                if (handlers.remove(handler) && handlers.isEmpty()) {
                    appContext.unregisterReceiver(receiver)
                }
            }
        }
    }

    internal suspend fun dispatch(
        context: Context,
        event: AppEvent,
        timeout: Duration = DEFAULT_TIMEOUT,
    ) {
        require(event.eventCase != AppEvent.EventCase.EVENT_NOT_SET) {
            "devtools app_event 缺少事件类型"
        }
        val appContext = context.applicationContext
        val reply = CompletableDeferred<Pair<Int, String?>>()
        val intent = Intent(ACTION_EVENT)
            .setPackage(appContext.packageName)
            .putExtra(EXTRA_PAYLOAD, event.toByteArray())
        val resultReceiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                reply.complete(resultCode to resultData)
            }
        }
        appContext.sendOrderedBroadcast(
            intent,
            null,
            resultReceiver,
            null,
            Activity.RESULT_CANCELED,
            null,
            null,
        )
        val (code, data) = try {
            withTimeout(timeout) { reply.await() }
        } catch (_: TimeoutCancellationException) {
            currentCoroutineContext().ensureActive()
            error("devtools app_event 超时（$timeout）: ${event.eventCase}")
        }
        when (code) {
            Activity.RESULT_OK -> Unit

            Activity.RESULT_CANCELED ->
                error("devtools app_event 无人消费（主进程未就绪或未注册处理器）: ${event.eventCase}")

            else ->
                error(
                    "devtools app_event 执行失败: ${data?.takeIf(String::isNotBlank) ?: "code=$code"}",
                )
        }
    }
}
