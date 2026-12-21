// Sole sanctioned fallback HandlerThread when android.app.QueuedWork reflection is unavailable.
@file:Suppress("ForbiddenImport")

package com.github.asl.foundation.os

import android.annotation.SuppressLint
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.MessageQueue
import android.os.Process
import android.util.Log
import androidx.core.os.ExecutorCompat
import java.util.concurrent.Executor
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.android.asCoroutineDispatcher

/**
 * 刻意复用进程启动时必定初始化且在这些进程中几乎全程空闲的系统 `QueuedWork` Looper，
 * 避免额外常驻 `HandlerThread` 开销；仅在反射不可用时回退自建线程。
 */
@SuppressLint("PrivateApi", "DiscouragedPrivateApi")
object QueuedWork {
    private const val TAG = "QueuedWork"

    val handler: Handler by lazy {
        runCatching {
            Class.forName("android.app.QueuedWork")
                .getDeclaredMethod("getHandler")
                .apply {
                    isAccessible = true
                }
                .invoke(null)
                .let { it as Handler }
                .looper
        }.getOrElse {
            Log.w(TAG, it)
            HandlerThread(
                "queued-work-looper",
                Process.THREAD_PRIORITY_FOREGROUND,
            ).apply { start() }.looper
        }.let { Handler(it) }
    }

    val looper: Looper
        get() = handler.looper

    val queue: MessageQueue
        get() = looper.queue

    val dispatcher: CoroutineDispatcher by lazy {
        handler.asCoroutineDispatcher()
    }

    val executor: Executor by lazy {
        ExecutorCompat.create(handler)
    }
}
