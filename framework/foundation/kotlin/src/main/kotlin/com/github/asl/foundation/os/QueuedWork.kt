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
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.android.asCoroutineDispatcher

/**
 * 进程内唯一共享的后台 `Looper`/`Handler` 底座（配合 Android Lint `ForbiddenImport` 约束各模块不私建
 * `HandlerThread`，避免多进程架构下每个进程累积闲置常驻线程）。
 *
 * 通过反射仅借用系统 `android.app.QueuedWork` 线程的 `Looper` 构造独立 `Handler(looper)`，
 * 不向 `QueuedWork` 内部的 `sWork`/`sFinishers` 队列入队，因此不会将业务回调纳入
 * `QueuedWork.waitToFinish()` 的等待集合；反射受限时自动回退为同名同优先级的 `HandlerThread`。
 */
@SuppressLint("PrivateApi", "DiscouragedPrivateApi")
object QueuedWork {
    private const val TAG = "QueuedWork"

    /**
     * 共享于全进程中需要绑定 `Handler`/`Looper` 的平台回调（如 AppFuse、异步 `MediaCodec`、
     * 动态广播接收器、音频焦点、轻量定时器派发）以及只需单线程串行执行的短耗时工作。
     *
     * 契约：禁止在此线程执行无界阻塞 I/O 或长时同步等待（此类工作须切至 `Dispatchers.IO` /
     * `Dispatchers.Default`）；短耗时且无需跨实例并行化的回调直接复用此线程即可。
     */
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
}
