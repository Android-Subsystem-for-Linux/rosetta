package com.github.rosetta.core

import android.content.ComponentName
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.database.Cursor
import android.net.Uri
import android.os.Binder
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.ProxyFileDescriptorCallback
import android.util.Log
import com.github.rosetta.core.runsc.RunscEdgeProto
import io.grpc.Status
import java.io.ByteArrayInputStream
import java.io.FileNotFoundException
import java.io.PrintWriter
import java.io.StringWriter
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TimeSource
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.isActive
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Process-owned CLI bootstrap, host tool download and shared Supervisor binding;
 * the host starts the FGS. Both paths hand out pipes, so a compressed asset of the
 * APK and the attach result travel the same way.
 */
class RoseProvider : ContentProvider() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val mutex = Mutex()
    private val sessions = mutableMapOf<Pair<Int, String>, Job>()
    private lateinit var application: Context

    // Accessed only on Main, including all ServiceConnection callbacks.
    private var binding: Binding? = null

    override fun onCreate(): Boolean {
        application = requireNotNull(context).applicationContext
        return true
    }

    internal suspend fun connectSupervisor(requestStart: suspend () -> Unit): ISupervisor {
        while (true) {
            val current = withContext(Dispatchers.Main.immediate) {
                binding ?: Binding().also {
                    binding = it
                    it.open()
                }
            }
            val (endpoint, waiting) = withContext(Dispatchers.Main.immediate) {
                current.failure?.let { if (it !is RetryBinding) throw it }
                current.endpoint() to current.connected
            }
            if (endpoint != null) return endpoint
            requestStart()
            try {
                val connected = waiting.await()
                val valid = withContext(Dispatchers.Main.immediate) {
                    current.failure?.let { throw it }
                    binding === current && current.endpoint() === connected
                }
                if (valid) return connected
            } catch (_: RetryBinding) {
                // A false/dead binding is no longer registered. Retry within the session deadline.
                delay(RETRY_DELAY)
            }
        }
    }

    private inner class Binding : ServiceConnection {
        var connected = CompletableDeferred<ISupervisor>(scope.coroutineContext.job)
            private set
        private var value: ISupervisor? = null
        private var registered = false
        var failure: Exception? = null
            private set

        fun open() {
            registered = true
            try {
                if (!application.bindService(
                        Intent(application, SupervisorService::class.java),
                        this,
                        0,
                    )
                ) {
                    close(RetryBinding("Supervisor 绑定请求被拒绝"))
                }
            } catch (error: SecurityException) {
                close(error)
            }
        }

        fun endpoint(): ISupervisor? = value?.takeIf { it.asBinder().isBinderAlive }

        override fun onServiceConnected(name: ComponentName, binder: IBinder) {
            if (binding !== this) return
            value = ISupervisor.Stub.asInterface(binder)
            connected.complete(requireNotNull(value))
        }

        override fun onServiceDisconnected(name: ComponentName) {
            if (binding !== this) return
            value = null
            if (connected.isCompleted) connected = CompletableDeferred(scope.coroutineContext.job)
        }

        override fun onBindingDied(name: ComponentName) {
            if (binding === this) close(RetryBinding("Supervisor 绑定已失效"))
        }

        override fun onNullBinding(name: ComponentName) {
            if (binding === this) close(IllegalStateException("Supervisor 未提供管理接口"))
        }

        fun close(error: Exception) {
            failure = error
            value = null
            connected.completeExceptionally(error)
            if (binding === this) binding = null
            if (registered) {
                registered = false
                try {
                    application.unbindService(this)
                } catch (_: IllegalArgumentException) {
                    // A rejected SDK bind may already have removed its registration.
                }
            }
        }
    }

    private class RetryBinding(message: String) : Exception(message)

    // Synchronous Provider boundary; validate Binder identity before entering the process scope.
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        require(mode == "r") { "仅支持只读读取: $mode" }
        val caller = Binder.getCallingUid()
        check(caller == Process.myUid() || caller == SHELL_UID || caller == 0) {
            "CLI 调用者无权限: $caller"
        }
        return when (uri.pathSegments.firstOrNull()) {
            ATTACH -> attachResult(uri)
            HOST -> hostBinary(uri)
            HELP -> help(uri)
            else -> throw FileNotFoundException("未知路径: ${uri.path}")
        }
    }

    // A failed attach is part of the protobuf result, never a binary stream error.
    @Suppress("TooGenericExceptionCaught")
    private fun attachResult(uri: Uri): ParcelFileDescriptor {
        val result = try {
            val segments = uri.pathSegments
            require(uri.query == null && uri.fragment == null) { "引导路径不接受参数: $uri" }
            require(segments.size == 3 && uri.path == "/$ATTACH/${segments[1]}/${segments[2]}") {
                "非法引导路径: ${uri.path}"
            }
            val port = requireNotNull(segments[1].toIntOrNull()) { "非法接入端口: ${segments[1]}" }
            require(port in MIN_PORT..MAX_PORT) { "非法接入端口: ${segments[1]}" }
            runBlocking(scope.coroutineContext) { attach(port, segments[2]) }
            RunscEdgeProto.AttachResult.newBuilder()
                .setAccepted(RunscEdgeProto.AttachAccepted.getDefaultInstance())
                .build()
        } catch (error: Exception) {
            RunscEdgeProto.AttachResult.newBuilder().setError(errorText(error)).build()
        }
        return IOUtils.openPipe(ByteArrayInputStream(result.toByteArray()))
    }

    // The Fat APE host binary stays compressed in the APK, so it is read as a stream and
    // written into a fresh pipe: no cache, no shared offset, one open per download.
    private fun hostBinary(uri: Uri): ParcelFileDescriptor {
        val segments = uri.pathSegments
        require(
            segments.size == 2 && segments[1] == HOST_BINARY &&
                uri.path == "/$HOST/$HOST_BINARY" && uri.query == null &&
                uri.fragment == null,
        ) {
            "非法下载路径: ${uri.path}"
        }
        val path = "$HOST/$HOST_BINARY"
        val asset = try {
            application.assets.open(path)
        } catch (error: FileNotFoundException) {
            throw FileNotFoundException("APK 缺少 $path: ${error.message}")
        }
        return IOUtils.openPipe(asset)
    }

    // The adb surface is also read by people, not only by rose: `/help` repeats the two paths the
    // dispatch above accepts, so a shell caller can use them without the binary in hand. Its text
    // is a string resource, so it follows the device locale like the rest of the app.
    private fun help(uri: Uri): ParcelFileDescriptor {
        require(uri.path == "/$HELP" && uri.query == null && uri.fragment == null) {
            "非法帮助路径: ${uri.path}"
        }
        val authority = "${application.packageName}.rose"
        val text = application.getString(R.string.rose_provider_help, authority)
        return IOUtils.openProxyFd(
            application,
            ParcelFileDescriptor.MODE_READ_ONLY,
            TextCallback(text.toByteArray()),
        )
    }

    // Help text is a fixed byte range, so a proxy FD can answer pread at any offset; the binary
    // download and the attach receipt cannot, and keep using a pipe.
    private class TextCallback(private val bytes: ByteArray) : ProxyFileDescriptorCallback() {
        override fun onGetSize(): Long = bytes.size.toLong()

        override fun onRead(offset: Long, size: Int, data: ByteArray): Int {
            if (offset >= bytes.size) return 0
            val count = minOf(size, bytes.size - offset.toInt())
            System.arraycopy(bytes, offset.toInt(), data, 0, count)
            return count
        }

        override fun onRelease() = Unit
    }

    private fun errorText(error: Exception): String {
        val writer = StringWriter()
        PrintWriter(writer).use { error.printStackTrace(it) }
        return writer.toString()
    }

    private suspend fun attach(port: Int, token: String) {
        val key = port to token
        val task = mutex.withLock {
            check(scope.isActive) { "Provider 已关闭" }
            sessions[key] ?: scope.launch(start = CoroutineStart.LAZY) {
                serve(port, token)
            }.also { sessions[key] = it }
        }
        task.start()
    }

    // A session failure must not cancel other CLI clients or management work.
    @Suppress("TooGenericExceptionCaught")
    private suspend fun serve(port: Int, token: String) {
        val started = TimeSource.Monotonic.markNow()
        try {
            while (true) {
                val remaining = STARTUP_TIMEOUT - started.elapsedNow()
                if (remaining <= Duration.ZERO) return
                val session = RunscSession(this, port, token)
                try {
                    session.run(remaining)
                    return
                } catch (error: Exception) {
                    currentCoroutineContext().ensureActive()
                    val code = Status.fromThrowable(error).code
                    if (session.commandStarted || code !in RETRY_CODES) throw error
                    delay(RETRY_DELAY)
                }
            }
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            Log.w(TAG, "CLI 接入终止", error)
        } finally {
            val task = currentCoroutineContext().job
            withContext(NonCancellable) { mutex.withLock { sessions.remove(port to token, task) } }
        }
    }

    override fun shutdown() {
        scope.cancel("Provider 已关闭")
        runBlocking(Dispatchers.Main.immediate) {
            binding?.close(CancellationException("Provider 已关闭"))
        }
        super.shutdown()
    }

    override fun query(
        uri: Uri,
        projection: Array<out String>?,
        selection: String?,
        selectionArgs: Array<out String>?,
        sortOrder: String?,
    ): Cursor = throw UnsupportedOperationException("仅支持接入回执、宿主下载与帮助")

    override fun getType(uri: Uri): String = throw UnsupportedOperationException("仅支持接入回执、宿主下载与帮助")

    override fun insert(uri: Uri, values: ContentValues?): Uri =
        throw UnsupportedOperationException("仅支持接入回执、宿主下载与帮助")

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int =
        throw UnsupportedOperationException("仅支持接入回执、宿主下载与帮助")

    override fun update(
        uri: Uri,
        values: ContentValues?,
        selection: String?,
        selectionArgs: Array<out String>?,
    ): Int = throw UnsupportedOperationException("仅支持接入回执、宿主下载与帮助")

    companion object {
        private val STARTUP_TIMEOUT = 90.seconds
        private val RETRY_DELAY = 0.25.seconds
        private val RETRY_CODES =
            setOf(Status.Code.UNAVAILABLE, Status.Code.ABORTED, Status.Code.DEADLINE_EXCEEDED)
        private const val TAG = "RoseProvider"
        private const val SHELL_UID = 2000 // Process.SHELL_UID is unavailable on API26.
        private const val ATTACH = "attach"
        private const val HOST = "host"
        private const val HOST_BINARY = "rose"
        private const val HELP = "help"
        private const val MIN_PORT = 1
        private const val MAX_PORT = 65535
    }
}
