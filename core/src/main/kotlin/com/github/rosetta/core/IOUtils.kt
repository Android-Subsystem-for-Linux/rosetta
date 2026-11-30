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
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import java.io.FileDescriptor
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream
import kotlinx.coroutines.DelicateCoroutinesApi
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.GlobalScope
import kotlinx.coroutines.launch

@SuppressLint("PrivateApi", "DiscouragedPrivateApi")
object IOUtils {
    private const val TAG = "IOUtils"
    private const val PIPE_BUFFER_BYTES = 64 * 1024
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

    /**
     * Streams [source] into a pipe and returns the read end. A compressed APK asset
     * has no descriptor of its own, and a pipe gives every open its own offset, so
     * concurrent readers never share one.
     *
     * The pipe owns the copy: a reader that closes early makes the writes fail with
     * EPIPE and ends the copy.
     */
    @OptIn(DelicateCoroutinesApi::class)
    fun openPipe(source: InputStream): ParcelFileDescriptor {
        val pipe = ParcelFileDescriptor.createPipe()
        val read = pipe[0]
        val write = pipe[1]
        GlobalScope.launch(Dispatchers.IO) {
            val buffer = ByteArray(PIPE_BUFFER_BYTES)
            try {
                source.use { input ->
                    while (true) {
                        val count = input.read(buffer)
                        if (count < 0) break
                        var written = 0
                        while (written < count) {
                            written += Os.write(
                                write.fileDescriptor,
                                buffer,
                                written,
                                count - written,
                            )
                        }
                    }
                }
            } catch (error: ErrnoException) {
                // EPIPE means the reader is gone, which is how every early close looks.
                if (error.errno != OsConstants.EPIPE) Log.w(TAG, "管道写入失败", error)
            } catch (error: IOException) {
                Log.w(TAG, "读取待发送内容失败", error)
            } finally {
                try {
                    write.close()
                } catch (error: IOException) {
                    Log.w(TAG, "关闭管道写入端失败", error)
                }
            }
        }
        return read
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
