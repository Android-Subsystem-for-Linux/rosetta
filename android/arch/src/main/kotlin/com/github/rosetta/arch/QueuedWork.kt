package com.github.rosetta.arch

import android.annotation.SuppressLint
import android.os.Handler
import android.os.HandlerThread
import android.os.Process
import android.util.Log
import androidx.core.os.ExecutorCompat
import kotlinx.coroutines.android.asCoroutineDispatcher

@SuppressLint("PrivateApi", "DiscouragedPrivateApi")
object QueuedWork {
    private const val TAG = "QueuedWork"

    val handler by lazy {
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

    val looper
        get() = handler.looper

    val queue
        get() = looper.queue

    val dispatcher by lazy {
        handler.asCoroutineDispatcher()
    }

    val executor by lazy {
        ExecutorCompat.create(handler)
    }
}
