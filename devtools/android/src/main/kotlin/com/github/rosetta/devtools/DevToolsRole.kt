package com.github.rosetta.devtools

import android.os.IBinder
import android.os.Parcelable
import android.util.Log
import com.github.rosetta.worker.ISupervisor
import com.github.rosetta.worker.Role
import com.github.rosetta.worker.RoleFactory
import com.github.rosetta.worker.WorkerEnvironment
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.RoleKey
import com.google.auto.service.AutoService
import io.grpc.Status
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TimeSource
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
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
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/**
 * On-demand named top-level Worker hosting active CLI gRPC sessions in its own `:workerN` process.
 * Bound by SupervisorService with `BIND_IMPORTANT`, so sessions inherit FGS importance and are
 * exempt from Cached App Freezer while keeping `:supervisor` and `:devtools` isolated.
 */
class DevToolsRole(arguments: Arguments, environment: WorkerEnvironment) :
    Role<DevToolsRole.Arguments, IDevTools>(arguments, environment) {
    @Parcelize
    @Serializable
    data object Arguments : Parcelable

    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : RoleFactory<Arguments, IDevTools> {
        override val key = KEY
        override val argumentsType = Arguments::class.java
        override val argumentsSerializer = Arguments.serializer()
        override fun create(arguments: Arguments, environment: WorkerEnvironment) =
            DevToolsRole(arguments, environment)
        override fun asInterface(binder: IBinder): IDevTools = IDevTools.Stub.asInterface(binder)
    }

    private val sessionsScope = CoroutineScope(
        scope.coroutineContext + SupervisorJob(scope.coroutineContext.job),
    )
    private val mutex = Mutex()
    private val sessions = mutableMapOf<Pair<Int, String>, Job>()

    override val endpoint: IDevTools = object : IDevTools.Stub() {
        override fun attach(
            port: Int,
            token: String,
            supervisor: ISupervisor,
            reply: AsyncReply<Unit>,
        ) = asyncBinder(reply) {
            require(port in MIN_PORT..MAX_PORT) { "非法接入端口: $port" }
            require(token.isNotEmpty()) { "接入令牌为空" }
            attachSession(port, token, supervisor)
        }
    }

    override suspend fun trim() {
        val idle = mutex.withLock { sessions.isEmpty() }
        if (idle) environment.terminate()
    }

    override suspend fun close() {
        sessionsScope.cancel("DevToolsRole 已关闭")
    }

    private suspend fun attachSession(port: Int, token: String, supervisor: ISupervisor) {
        val key = port to token
        val task = mutex.withLock {
            check(sessionsScope.isActive) { "DevToolsRole 已关闭" }
            sessions[key] ?: sessionsScope.launch(start = CoroutineStart.LAZY) {
                serve(port, token, supervisor)
            }.also { sessions[key] = it }
        }
        task.start()
    }

    // A session failure must not cancel sibling CLI clients or management work.
    @Suppress("TooGenericExceptionCaught")
    private suspend fun serve(port: Int, token: String, supervisor: ISupervisor) {
        val started = TimeSource.Monotonic.markNow()
        try {
            while (true) {
                val remaining = STARTUP_TIMEOUT - started.elapsedNow()
                if (remaining <= Duration.ZERO || !supervisor.asBinder().isBinderAlive) return
                val session = RunscSession(supervisor, port, token)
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

    companion object {
        val KEY = RoleKey("devtools")
        const val WORKER_NAME = "devtools:worker"
        private val STARTUP_TIMEOUT = 90.seconds
        private val RETRY_DELAY = 0.25.seconds
        private val RETRY_CODES =
            setOf(Status.Code.UNAVAILABLE, Status.Code.ABORTED, Status.Code.DEADLINE_EXCEEDED)
        private const val MIN_PORT = 1
        private const val MAX_PORT = 65535
        private const val TAG = "DevToolsRole"
    }
}
