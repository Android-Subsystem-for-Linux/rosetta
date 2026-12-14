package com.github.rosetta.sys.core

import android.os.IBinder
import android.os.Parcelable
import com.github.rosetta.sys.core.gobind.bind.engineStart
import com.github.rosetta.sys.core.gobind.engine.Daemon
import com.github.rosetta.sys.core.gobind.engine.probeRegistry
import com.github.rosetta.sys.core.gobind.engine.readConfig
import com.github.rosetta.sys.core.gobind.engine.stop
import com.github.rosetta.sys.core.gobind.engine.toGobind
import com.github.rosetta.sys.core.gobind.engine.updateConfig
import com.github.rosetta.worker.Role
import com.github.rosetta.worker.RoleFactory
import com.github.rosetta.worker.WorkerEnvironment
import com.github.rosetta.worker.WorkerHost
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.WorkerRef
import com.google.auto.service.AutoService
import go.Seq
import java.io.File
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/**
 * The Docker Engine: dockerd and its embedded containerd run in Go in this Worker. Each
 * containerd task is a Sentry child of this Worker, so the containers stop with the engine, as
 * a daemon restart without live-restore stops them.
 */
class EngineRole(arguments: Arguments, environment: WorkerEnvironment) :
    Role<EngineRole.Arguments, EngineControl>(arguments, environment) {
    @Parcelize
    @Serializable
    data object Arguments : Parcelable

    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : RoleFactory<Arguments, EngineControl> {
        override val key = RoleKey("engine")
        override val argumentsType = Arguments::class.java
        override val argumentsSerializer = Arguments.serializer()
        override val persistentArguments = Arguments

        override fun create(arguments: Arguments, environment: WorkerEnvironment) =
            EngineRole(arguments, environment)

        override fun asClient(binder: IBinder): EngineControl = EngineControlBinder.asClient(binder)

        override fun asBinder(endpoint: EngineControl, scope: CoroutineScope): IBinder =
            EngineControlBinder.asBinder(endpoint, scope)
    }

    private val sentryRole = environment.roles.get(SentryRole.Factory::class.java).key
    private val containers = EngineContainerHost(sentryRole)
    private val daemonReady = CompletableDeferred<Daemon>()
    private var daemon: Daemon? = null

    // Keeps dockerd and its containers running while Supervisor restarts.
    override val retainSelf: Boolean = true

    override val endpoint: EngineControl = object : EngineControl {
        override suspend fun socketPath(): String = daemonReady.await().socketPath()

        override suspend fun readConfig(): String = daemonReady.await().readConfig()

        override suspend fun updateConfig(configJson: String) {
            daemonReady.await().updateConfig(configJson)
        }

        override suspend fun probeRegistry(target: String): String =
            daemonReady.await().probeRegistry(target)
    }

    override suspend fun attachHost(host: WorkerHost) {
        containers.host = host
        if (daemon != null) return
        Seq.setContext(applicationContext)
        val started = try {
            engineStart(
                File(applicationContext.dataDir, "engine").path,
                applicationContext.dataDir.path,
                "${applicationContext.packageName}.docker",
                PLATFORMS,
                containers.toGobind(scope),
            )
        } catch (error: Throwable) {
            daemonReady.completeExceptionally(error)
            throw error
        }
        containers.daemon = started
        daemon = started
        daemonReady.complete(started)
    }

    override suspend fun children(): List<WorkerRef> = containers.workers()

    override suspend fun close() {
        daemonReady.cancel()
        daemon?.stop()
    }

    private companion object {
        /** Sentries run arm64 programs directly and x86_64 programs through xta64. */
        const val PLATFORMS = "linux/arm64,linux/amd64"
    }
}
