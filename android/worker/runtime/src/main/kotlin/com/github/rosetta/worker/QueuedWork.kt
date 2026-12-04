package com.github.rosetta.worker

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
