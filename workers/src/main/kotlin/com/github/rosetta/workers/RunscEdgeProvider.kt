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
import android.os.Bundle
import android.os.IBinder
import android.os.Looper
import android.os.MessageQueue
import android.os.ParcelFileDescriptor
import android.os.Process
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import io.grpc.Status
import java.io.IOException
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
import kotlinx.coroutines.cancelAndJoin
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

    // Accessed only on Main, including all ServiceConnection callbacks.
    private var binding: Binding? = null

    // Setup/launch failures propagate; later drain failures are logged at this boundary.
    @Suppress("TooGenericExceptionCaught")
    internal suspend fun withDetachedStdio(action: (Array<ParcelFileDescriptor?>) -> Unit) {
        val ready = CompletableDeferred<DetachedStdio>()
        val owner = scope.launch(start = CoroutineStart.UNDISPATCHED) {
            try {
                withContext(Dispatchers.Main.immediate) {
                    DetachedStdio().use { it.consume(ready) }
                }
            } catch (error: CancellationException) {
                ready.completeExceptionally(error)
                throw error
            } catch (error: Exception) {
                if (!ready.completeExceptionally(error)) {
                    Log.w(TAG, "Detached stdio consumption failed", error)
                }
            }
        }
        try {
            ready.await().pipes.handoff(action)
        } catch (error: Exception) {
            withContext(NonCancellable) { owner.cancelAndJoin() }
            throw error
        }
    }

    /** FD callbacks, pending outputs and cleanup are confined to the main Looper. */
    private class DetachedStdio : AutoCloseable {
        val pipes = RunscPipes()
        private val queue = Looper.myQueue()
        private val pending = pipes.outputs.toMutableSet()
        private val complete = CompletableDeferred<Unit>()
        private val buffer = ByteArray(DISCARD_BUFFER_BYTES)

        suspend fun consume(ready: CompletableDeferred<DetachedStdio>) {
            pipes.input.close()
            for (pipe in pending) {
                queue.addOnFileDescriptorEventListener(pipe.fd, INPUT) { _, events ->
                    discard(pipe, events)
                }
            }
            ready.complete(this)
            complete.await()
        }

        private fun discard(pipe: ParcelFileDescriptor.AutoCloseInputStream, events: Int): Int {
            // HUP is reported as EVENT_ERROR. Consume readable bytes before closing.
            if (events and INPUT == 0) return finishOutput(pipe)
            return try {
                // This owner is the only reader. One read per readiness event cannot
                // lose available bytes to another reader or starve the main Looper.
                if (Os.read(pipe.fd, buffer, 0, buffer.size) > 0) INPUT else finishOutput(pipe)
            } catch (error: ErrnoException) {
                if (error.errno == OsConstants.EINTR) {
                    INPUT
                } else {
                    complete.completeExceptionally(
                        IOException(
                            "Detached stdio FD ${pipes.outputs.indexOf(pipe) + 1} read failed",
                            error,
                        ),
                    )
                    0
                }
            }
        }

        private fun finishOutput(pipe: ParcelFileDescriptor.AutoCloseInputStream): Int {
            queue.removeOnFileDescriptorEventListener(pipe.fd)
            pending.remove(pipe)
            runCatching { pipe.close() }
            if (pending.isEmpty()) complete.complete(Unit)
            return 0
        }

        override fun close() {
            pending.forEach { queue.removeOnFileDescriptorEventListener(it.fd) }
            pending.clear()
            pipes.close()
        }

        companion object {
            private const val INPUT = MessageQueue.OnFileDescriptorEventListener.EVENT_INPUT
            private const val DISCARD_BUFFER_BYTES = 16 * 1024
        }
    }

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
    @Suppress("TooGenericExceptionCaught")
    override fun call(method: String, arg: String?, extras: Bundle?): Bundle {
        val caller = Binder.getCallingUid()
        check(caller == Process.myUid() || caller == SHELL_UID || caller == 0) { "CLI 调用者无权限" }
        return try {
            require(method == "attach") { "未知引导方法: $method" }
            require(arg == null) { "引导参数必须放在 extras" }
            val values = requireNotNull(extras) { "缺少引导参数" }
            val port = values.getLong("port")
            val token = requireNotNull(values.getString("token")) { "缺少接入令牌" }
            require(port in MIN_PORT.toLong()..MAX_PORT.toLong() && token.isNotEmpty()) { "非法接入参数" }
            runBlocking(scope.coroutineContext) { attach(port.toInt(), token) }
            Bundle().apply { putBoolean("accepted", true) }
        } catch (error: Exception) {
            Bundle().apply {
                putBoolean("accepted", false)
                putString("error", error.message ?: error.javaClass.simpleName)
            }
        }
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
        private const val MIN_PORT = 1
        private const val MAX_PORT = 65535
    }
}
