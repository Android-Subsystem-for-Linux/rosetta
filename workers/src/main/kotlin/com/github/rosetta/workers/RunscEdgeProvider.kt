package com.github.rosetta.workers

import android.content.ComponentName
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.database.Cursor
import android.net.Uri
import android.os.Binder
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.ProxyFileDescriptorCallback
import android.os.storage.StorageManager
import android.util.Log
import com.github.rosetta.workers.runsc.v1.RunscEdgeProto
import io.grpc.Status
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

/** Process-owned CLI bootstrap and shared Supervisor binding; the host starts the FGS. */
class RunscEdgeProvider : ContentProvider() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val mutex = Mutex()
    private val sessions = mutableMapOf<Pair<Int, String>, Job>()
    private lateinit var application: Context

    // Proxy file descriptor callbacks share one IO thread for the whole Provider.
    private lateinit var ioThread: HandlerThread
    private lateinit var ioHandler: Handler

    // Accessed only on Main, including all ServiceConnection callbacks.
    private var binding: Binding? = null

    override fun onCreate(): Boolean {
        application = requireNotNull(context).applicationContext
        ioThread = HandlerThread("RunscEdgeProvider-io").apply { start() }
        ioHandler = Handler(ioThread.looper)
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
    @Suppress("TooGenericExceptionCaught")
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        require(mode == "r") { "仅支持只读接入: $mode" }
        val result = try {
            val caller = Binder.getCallingUid()
            check(caller == Process.myUid() || caller == SHELL_UID || caller == 0) {
                "CLI 调用者无权限: $caller"
            }
            require(uri.path == ATTACH_PATH) { "未知引导路径: ${uri.path}" }
            require(uri.queryParameterNames == setOf(PORT_PARAMETER, TOKEN_PARAMETER)) {
                "引导参数必须为 $PORT_PARAMETER 和 $TOKEN_PARAMETER: ${uri.queryParameterNames}"
            }
            val rawPort = uri.getQueryParameter(PORT_PARAMETER)
            val port = requireNotNull(rawPort?.toIntOrNull()) { "非法接入端口: $rawPort" }
            require(port in MIN_PORT..MAX_PORT) { "非法接入端口: $rawPort" }
            val token = uri.getQueryParameter(TOKEN_PARAMETER)
            require(!token.isNullOrEmpty()) { "缺少接入令牌" }
            runBlocking(scope.coroutineContext) { attach(port, token) }
            RunscEdgeProto.AttachResult.newBuilder()
                .setAccepted(RunscEdgeProto.AttachAccepted.getDefaultInstance())
                .build()
        } catch (error: Exception) {
            RunscEdgeProto.AttachResult.newBuilder().setError(errorText(error)).build()
        }
        val storage = requireNotNull(application.getSystemService(StorageManager::class.java)) {
            "StorageManager 不可用"
        }
        return storage.openProxyFileDescriptor(
            ParcelFileDescriptor.MODE_READ_ONLY,
            BytesCallback(result.toByteArray()),
            ioHandler,
        )
    }

    private fun errorText(error: Exception): String {
        val writer = StringWriter()
        PrintWriter(writer).use { error.printStackTrace(it) }
        return writer.toString()
    }

    private class BytesCallback(private val content: ByteArray) : ProxyFileDescriptorCallback() {
        override fun onGetSize(): Long = content.size.toLong()

        override fun onRead(offset: Long, size: Int, data: ByteArray): Int {
            if (offset >= content.size) return 0
            val start = offset.toInt()
            val count = minOf(size, content.size - start)
            System.arraycopy(content, start, data, 0, count)
            return count
        }

        override fun onRelease() = Unit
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
        ioThread.quitSafely()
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
    ): Cursor = throw UnsupportedOperationException("仅支持 attach 引导")

    override fun getType(uri: Uri): String = throw UnsupportedOperationException("仅支持 attach 引导")

    override fun insert(uri: Uri, values: ContentValues?): Uri =
        throw UnsupportedOperationException("仅支持 attach 引导")

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int =
        throw UnsupportedOperationException("仅支持 attach 引导")

    override fun update(
        uri: Uri,
        values: ContentValues?,
        selection: String?,
        selectionArgs: Array<out String>?,
    ): Int = throw UnsupportedOperationException("仅支持 attach 引导")

    companion object {
        private val STARTUP_TIMEOUT = 90.seconds
        private val RETRY_DELAY = 0.25.seconds
        private val RETRY_CODES =
            setOf(Status.Code.UNAVAILABLE, Status.Code.ABORTED, Status.Code.DEADLINE_EXCEEDED)
        private const val TAG = "RunscEdgeProvider"
        private const val SHELL_UID = 2000 // Process.SHELL_UID is unavailable on API26.
        private const val ATTACH_PATH = "/attach"
        private const val PORT_PARAMETER = "port"
        private const val TOKEN_PARAMETER = "token"
        private const val MIN_PORT = 1
        private const val MAX_PORT = 65535
    }
}
