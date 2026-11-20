package com.github.rosetta.workers

import android.annotation.SuppressLint
import android.content.Context
import android.content.res.AssetManager
import android.os.Handler
import android.os.HandlerThread
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.ProxyFileDescriptorCallback
import android.os.storage.StorageManager
import android.util.Log
import java.io.FileNotFoundException
import java.io.InputStream

@SuppressLint("PrivateApi", "DiscouragedPrivateApi")
object IOUtils {
    private const val TAG = "IOUtils"
    val workerHandler = runCatching {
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

    fun openReadOnlyProxyFd(
        context: Context,
        callback: ProxyFileDescriptorCallback,
    ): ParcelFileDescriptor {
        val storage = context.getSystemService(StorageManager::class.java)
            ?: throw FileNotFoundException("StorageManager 不可用")
        return storage.openProxyFileDescriptor(
            ParcelFileDescriptor.MODE_READ_ONLY,
            callback,
            workerHandler,
        )
    }

    // Android can hide this streaming API at runtime. Discovery then uses ServiceLoader.
    fun openNonAsset(context: Context, path: String): InputStream =
        AssetManager::class.java.getMethod("openNonAsset", String::class.java)
            .invoke(context.assets, path) as InputStream
}
