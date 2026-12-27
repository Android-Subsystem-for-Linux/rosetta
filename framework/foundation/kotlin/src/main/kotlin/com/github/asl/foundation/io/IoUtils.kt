package com.github.asl.foundation.io

import android.content.Context
import android.content.res.AssetManager
import android.os.ParcelFileDescriptor
import android.os.SystemClock
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.system.StructPollfd
import android.util.Log
import androidx.core.util.AtomicFile
import java.io.File
import java.io.FileDescriptor
import java.io.IOException
import java.io.InputStream
import java.lang.reflect.InvocationTargetException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch

private const val TAG = "FoundationUtils"
private const val PIPE_CHUNK_BYTES = 4096
private const val POLL_STEP_MS = 250
private const val IDLE_WRITE_TIMEOUT_MS = 30_000L

/**
 * Streams [source] into a pipe on [scope] and returns the read end. A compressed APK asset
 * has no descriptor of its own, and a pipe gives every open its own offset, so
 * concurrent readers never share one.
 *
 * Writes are paced in <= PIPE_BUF chunks after POLLOUT so scope cancellation or a stalled
 * reader cleanly exits instead of wedging a Dispatchers.IO worker thread.
 */
fun openPipe(scope: CoroutineScope, source: InputStream): ParcelFileDescriptor {
    val pipe = ParcelFileDescriptor.createPipe()
    val read = pipe[0]
    val write = pipe[1]
    scope.launch(Dispatchers.IO) {
        val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
        try {
            source.use { input ->
                while (isActive) {
                    val count = input.read(buffer)
                    if (count < 0) break
                    var written = 0
                    while (written < count && isActive) {
                        if (!awaitWritable(write.fileDescriptor) { isActive }) {
                            return@use
                        }
                        val chunk = minOf(count - written, PIPE_CHUNK_BYTES)
                        written += Os.write(
                            write.fileDescriptor,
                            buffer,
                            written,
                            chunk,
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

/**
 * Atomically writes [bytes] to [file] with mode `0600`.
 * When [privateParent] is true, creates the parent directory if missing and sets its mode to `0700`.
 */
fun writeAtomic0600(file: File, bytes: ByteArray, privateParent: Boolean = false) {
    if (privateParent) {
        ensurePrivateParent(file) { dir -> Os.chmod(dir.path, OsConstants.S_IRWXU) }
    }
    val atomicFile = AtomicFile(file)
    val stream = atomicFile.startWrite()
    try {
        Os.fchmod(stream.fd, OsConstants.S_IRUSR or OsConstants.S_IWUSR)
        stream.write(bytes)
        atomicFile.finishWrite(stream)
    } catch (error: Throwable) {
        atomicFile.failWrite(stream)
        throw error
    }
}

internal fun ensurePrivateParent(file: File, chmod0700: (File) -> Unit) {
    val parent = file.parentFile ?: return
    if (!parent.isDirectory) {
        check(parent.mkdirs() || parent.isDirectory) {
            "Cannot create parent directory ${parent.path}"
        }
    }
    chmod0700(parent)
}

// Android can hide this streaming API at runtime.
val openNonAsset by lazy<(Context, String) -> InputStream> {
    val method = try {
        AssetManager::class.java.getMethod(
            "openNonAsset",
            String::class.java,
        ).apply {
            isAccessible = true
        }
    } catch (error: ReflectiveOperationException) {
        return@lazy { _, _ -> throw IOException("AssetManager.openNonAsset 不可用", error) }
    } catch (error: SecurityException) {
        return@lazy { _, _ -> throw IOException("AssetManager.openNonAsset 不可用", error) }
    }
    return@lazy { context, path ->
        try {
            method(context.assets, path) as InputStream
        } catch (error: InvocationTargetException) {
            throw error.targetException ?: error
        } catch (error: IllegalAccessException) {
            throw IOException("AssetManager.openNonAsset 不可访问", error)
        }
    }
}

private fun awaitWritable(fd: FileDescriptor, isRunning: () -> Boolean): Boolean {
    val deadline = SystemClock.elapsedRealtime() + IDLE_WRITE_TIMEOUT_MS
    val pollfd = arrayOf(
        StructPollfd().apply {
            this.fd = fd
            events = OsConstants.POLLOUT.toShort()
        },
    )
    while (isRunning()) {
        val remaining = deadline - SystemClock.elapsedRealtime()
        if (remaining <= 0L) {
            Log.w(TAG, "管道写入超时，对端未读取")
            return false
        }
        val ready = try {
            Os.poll(pollfd, minOf(remaining, POLL_STEP_MS.toLong()).toInt())
        } catch (error: ErrnoException) {
            if (error.errno == OsConstants.EINTR) continue
            throw error
        }
        if (ready > 0) {
            val revents = pollfd[0].revents.toInt()
            val errMask = OsConstants.POLLERR or OsConstants.POLLHUP or OsConstants.POLLNVAL
            if (revents and errMask != 0) {
                return false
            }
            if (revents and OsConstants.POLLOUT != 0) {
                return true
            }
        }
    }
    return false
}

internal inline fun runQuietly(block: () -> Unit) {
    try {
        block()
    } catch (_: IOException) {
        // Best-effort descriptor cleanup.
    }
}
