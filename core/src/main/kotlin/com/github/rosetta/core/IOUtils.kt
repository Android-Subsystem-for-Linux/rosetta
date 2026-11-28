package com.github.rosetta.core

import android.annotation.SuppressLint
import android.content.Context
import android.content.res.AssetManager
import android.os.Handler
import android.os.HandlerThread
import android.os.MessageQueue.OnFileDescriptorEventListener
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.ProxyFileDescriptorCallback
import android.os.storage.StorageManager
import android.util.Log
import java.io.FileDescriptor
import java.io.FileNotFoundException
import java.io.InputStream

@SuppressLint("PrivateApi", "DiscouragedPrivateApi")
object IOUtils {
    private const val TAG = "IOUtils"
    private val workerHandler by lazy {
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

    fun addFdEventListener(
        fd: FileDescriptor,
        events: Int,
        listener: OnFileDescriptorEventListener,
    ) {
        workerHandler.looper.queue.addOnFileDescriptorEventListener(
            fd,
            events,
            listener,
        )
    }

    fun removeFdEventListener(fd: FileDescriptor) {
        workerHandler.looper.queue.removeOnFileDescriptorEventListener(fd)
    }

    fun openProxyFd(
        context: Context,
        mode: Int,
        callback: ProxyFileDescriptorCallback,
    ): ParcelFileDescriptor {
        val storage = context.getSystemService(StorageManager::class.java)
            ?: throw FileNotFoundException("StorageManager 不可用")
        return storage.openProxyFileDescriptor(
            mode,
            callback,
            workerHandler,
        )
    }

    // Android can hide this streaming API at runtime. Discovery then uses ServiceLoader.
    val openNonAsset by lazy<(Context, String) -> InputStream> {
        val method = AssetManager::class.java.getMethod(
            "openNonAsset",
            String::class.java,
        ).apply {
            isAccessible = true
        }
        return@lazy { context, path ->
            method(context.assets, path) as InputStream
        }
    }
}
