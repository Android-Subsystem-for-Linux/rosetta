package com.github.rosetta.workers

import android.annotation.SuppressLint
import android.os.Handler
import android.os.HandlerThread
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.ProxyFileDescriptorCallback
import android.os.storage.StorageManager
import android.util.Log

/** The Supervisor's CLI reply files and packaged assets share a process-lifetime looper. */
internal object ProxyFileDescriptors {
    private const val TAG = "ProxyFileDescriptors"

    @SuppressLint("PrivateApi", "DiscouragedPrivateApi")
    private val handler = runCatching {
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

    fun openReadOnly(
        storage: StorageManager,
        callback: ProxyFileDescriptorCallback,
    ): ParcelFileDescriptor = storage.openProxyFileDescriptor(
        ParcelFileDescriptor.MODE_READ_ONLY,
        callback,
        handler,
    )
}
