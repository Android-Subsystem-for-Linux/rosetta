package com.github.asl.sys.core

import android.os.IBinder
import android.os.Parcelable
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.EmployeeHost
import com.github.asl.process.Trade
import com.github.asl.process.TradeFactory
import com.github.asl.process.parcel.EmployeeRef
import com.github.asl.process.parcel.TradeKey
import com.github.asl.sys.core.gobind.bind.engineStart
import com.github.asl.sys.core.gobind.engine.Daemon
import com.github.asl.sys.core.gobind.engine.probeRegistry
import com.github.asl.sys.core.gobind.engine.readConfig
import com.github.asl.sys.core.gobind.engine.stop
import com.github.asl.sys.core.gobind.engine.toGobind
import com.github.asl.sys.core.gobind.engine.updateConfig
import com.google.auto.service.AutoService
import go.Seq
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/**
 * The Docker Engine: dockerd and its embedded containerd run in Go in this Employee. Each
 * containerd task is a Sentry child of this Employee, so the containers stop with the engine, as
 * a daemon restart without live-restore stops them.
 */
class EngineTrade(arguments: Arguments, environment: EmployeeEnvironment) :
    Trade<EngineTrade.Arguments, EngineControl>(arguments, environment) {
    @Parcelize
    @Serializable
    data object Arguments : Parcelable

    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : TradeFactory<Arguments, EngineControl> {
        override val key = TradeKey("engine")
        override val argumentsType = Arguments::class.java
        override val argumentsSerializer = Arguments.serializer()
        override val persistentArguments = Arguments

        override fun create(arguments: Arguments, environment: EmployeeEnvironment) =
            EngineTrade(arguments, environment)

        override fun asClient(binder: IBinder): EngineControl = EngineControlBinder.asClient(binder)

        override fun asBinder(endpoint: EngineControl, scope: CoroutineScope): IBinder =
            EngineControlBinder.asBinder(endpoint, scope)
    }

    private val sentryTrade = environment.trades.get(SentryTrade.Factory::class.java).key
    private val daemonReady = CompletableDeferred<Daemon>()
    private val containers = EngineContainerHost(sentryTrade, daemonReady, scope)
    private val started = AtomicBoolean(false)

    // Keeps dockerd and its containers running while Boss restarts.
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

    override suspend fun attachHost(host: EmployeeHost) {
        containers.attachHost(host)
        if (daemonReady.isCancelled || !started.compareAndSet(false, true)) return
        Seq.setContext(applicationContext)
        val daemon = try {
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
        if (!daemonReady.complete(daemon)) {
            withContext(NonCancellable) {
                runCatching { daemon.stop() }.onFailure {}
            }
        }
    }

    override suspend fun children(): List<EmployeeRef> = containers.employees()

    @OptIn(ExperimentalCoroutinesApi::class)
    override suspend fun close() {
        daemonReady.cancel()
        if (daemonReady.isCompleted && !daemonReady.isCancelled) {
            daemonReady.getCompleted().stop()
        }
    }

    private companion object {
        /** Sentries run arm64 programs directly and x86_64 programs through xta64. */
        const val PLATFORMS = "linux/arm64,linux/amd64"
    }
}
