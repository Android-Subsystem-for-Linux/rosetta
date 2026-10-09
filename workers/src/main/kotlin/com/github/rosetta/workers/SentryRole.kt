package com.github.rosetta.workers

import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import android.util.Log
import com.github.rosetta.gobind.bind.Bind
import com.github.rosetta.gobind.sentry.Sentry_ as NativeSentry
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ExecutorUsage
import com.github.rosetta.workers.parcel.RoleKey
import com.github.rosetta.workers.parcel.SentryBootstrap
import com.github.rosetta.workers.parcel.SentryChildren
import com.github.rosetta.workers.parcel.SentryState
import com.github.rosetta.workers.parcel.WorkerId
import com.google.auto.service.AutoService
import go.Seq
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.launch
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable
import org.json.JSONArray
import org.json.JSONObject

class SentryRole(arguments: Arguments, environment: WorkerEnvironment) :
    Role<SentryRole.Arguments, ISentry>(arguments, environment) {
    @Parcelize
    @Serializable
    data class Arguments(val containerId: String, val specJson: String) : Parcelable

    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : RoleFactory<Arguments, ISentry> {
        override val key = RoleKey("sentry")
        override val argumentsType = Arguments::class.java
        override val argumentsSerializer = Arguments.serializer()
        override fun create(arguments: Arguments, environment: WorkerEnvironment) =
            SentryRole(arguments, environment)
        override fun asInterface(binder: IBinder): ISentry = ISentry.Stub.asInterface(binder)
    }

    private val initialized = AtomicBoolean(false)
    private val closing = AtomicBoolean(false)
    private val ready = CompletableDeferred<NativeSentry>()
    private val children = SentryChildBindings(applicationContext, scope)
    private var selfHold: AutoCloseable? = null

    @Volatile private var native: NativeSentry? = null

    override suspend fun bound() {
        selfHold = environment.retainSelf()
    }

    override suspend fun close() {
        closing.set(true)
        selfHold?.close()
        selfHold = null
        if (initialized.get()) {
            runCatching { ready.await() }.getOrNull()?.stop()
        }
        children.close()
    }

    private fun adapter(host: ISentryHost) = SentryHostBinderAdapter(
        host,
        children,
        { Log.w(TAG, "Waiting for Supervisor adoption") },
        { native?.peerLost("gofer") },
        scope,
    )

    private fun stateOf(runtime: NativeSentry): SentryState {
        val value = JSONObject(runtime.state())
        val state = when (value.getString("status")) {
            "created" -> ContainerInfo.STATE_CREATED
            "running" -> ContainerInfo.STATE_RUNNING
            "paused" -> ContainerInfo.STATE_PAUSED
            "stopped" -> ContainerInfo.STATE_STOPPED
            else -> ContainerInfo.STATE_CREATING
        }
        return SentryState(state, value.getInt("exitCode"), value.getLong("logicalCapacity"))
    }

    private fun requireNative(): NativeSentry =
        requireNotNull(native) { "Sentry has not been initialized" }

    private fun fdOf(files: Array<ParcelFileDescriptor?>, index: Int): Long =
        files.getOrNull(index)?.detachFd()?.toLong() ?: -1L

    override val endpoint: ISentry = object : ISentry.Stub() {
        override fun initialize(resources: SentryBootstrap, host: ISentryHost): SentryState =
            fromBinder {
                check(initialized.compareAndSet(false, true)) { "Sentry already initialized" }
                var created: NativeSentry? = null
                runCatching {
                    check(!closing.get()) { "Sentry is stopping" }
                    Seq.setContext(applicationContext)
                    val params = JSONObject()
                        .put("containerId", arguments.containerId)
                        .put("specJson", arguments.specJson)
                        .put("cacheRoot", resources.cacheRoot)
                        .put("dbFile", resources.dbFile)
                        .toString()
                    val runtime = Bind.sentryBoot(params, adapter(host))
                    created = runtime
                    check(!closing.get()) { "Sentry stopped during initialization" }
                    native = runtime
                    ready.complete(runtime)
                    scope.launch {
                        runtime.waitDone()
                        children.close()
                        environment.terminate()
                    }
                    stateOf(runtime)
                }.onFailure { error ->
                    ready.completeExceptionally(error)
                    runCatching { created?.stop() }
                }.getOrThrow()
            }

        override fun reconnectHost(host: ISentryHost): SentryState = fromBinder {
            val runtime = requireNative()
            runtime.swapHost(adapter(host))
            stateOf(runtime)
        }

        override fun children(): SentryChildren = fromBinder {
            val values = JSONObject(requireNative().executorUsage())
            children.snapshot(
                values.keys().asSequence().associateWith {
                    ExecutorUsage.valueOf(values.getString(it))
                },
            )
        }

        override fun trimIdleExecutors() = fromBinder { requireNative().trimIdleExecutors() }
        override fun releaseGofer(id: WorkerId) = fromBinder { children.releaseGofer(id) }
        override fun releaseExecutor(id: WorkerId) = fromBinder { children.releaseExecutor(id) }

        override fun start(stdio: Array<ParcelFileDescriptor?>) = fromBinder {
            requireNative().start(fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        }
        override fun pause() = fromBinder { requireNative().pause() }
        override fun resume() = fromBinder { requireNative().resume() }
        override fun signal(signo: Int, all: Boolean) = fromBinder {
            requireNative().signal(signo.toLong(), all)
        }
        override fun stop() = fromBinder {
            native?.stop() ?: environment.terminate()
        }
        override fun state(): SentryState = fromBinder {
            native?.let(::stateOf) ?: SentryState(ContainerInfo.STATE_CREATING, 0, 0)
        }

        override fun exec(argv: Array<String>, stdio: Array<ParcelFileDescriptor?>): IExecSession =
            fromBinder {
                val params = JSONObject()
                    .put("user", JSONObject().put("uid", 0).put("gid", 0))
                    .put("args", JSONArray(argv.toList()))
                    .put("env", JSONArray(listOf("PATH=/bin")))
                    .put("cwd", "/")
                    .toString()
                val session = requireNative().exec(
                    params,
                    fdOf(stdio, 0),
                    fdOf(stdio, 1),
                    fdOf(stdio, 2),
                )
                object : IExecSession.Stub() {
                    override fun signal(signo: Int) = fromBinder {
                        runCatching { session.signal(signo.toLong()) }
                        Unit
                    }
                    override fun addListener(listener: IExecSessionListener) = fromBinder {
                        session.addExitListener { code ->
                            runCatching { listener.onExit(code.toInt()) }
                        }
                    }
                }
            }
    }

    private companion object {
        const val TAG = "RosettaSentry"
    }
}
