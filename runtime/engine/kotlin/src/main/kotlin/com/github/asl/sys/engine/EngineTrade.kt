package com.github.asl.sys.engine

import android.os.IBinder
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.EmployeeHost
import com.github.asl.process.Trade
import com.github.asl.process.TradeFactory
import com.github.asl.process.TradeLaunchPolicy
import com.github.asl.sys.core.SentryTrade
import com.github.asl.sys.engine.gobind.engine.Daemon
import com.github.asl.sys.engine.gobind.engine.start
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * The Docker Engine: dockerd and its embedded containerd run in Go in this Employee. Each
 * containerd task is a Sentry child of this Employee, so the containers stop with the engine, as
 * a daemon restart without live-restore stops them.
 */
class EngineTrade(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    Trade<EmptyArgument, EngineControl>(arguments, environment) {
    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : TradeFactory<EmptyArgument, EngineControl> {
        override val key = TradeKey("engine")
        override val argumentsType = EmptyArgument::class.java
        override val argumentsSerializer = EmptyArgument.serializer()
        override val launchPolicy = TradeLaunchPolicy.Persistent(EmptyArgument)

        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            EngineTrade(arguments, environment)

        override fun asClient(binder: IBinder): EngineControl = EngineControlBinder.asClient(binder)

        override fun asBinder(endpoint: EngineControl, scope: CoroutineScope): IBinder =
            EngineControlBinder.asBinder(endpoint, scope)
    }

    private val sentryTrade = environment.trades.get(SentryTrade.Factory::class.java).key
    private val daemonReady = CompletableDeferred<Daemon>()
    private val containers =
        EngineContainerHost(applicationContext, sentryTrade, daemonReady, scope)
    private val lifecycleMutex = Mutex()
    private var stopped = false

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
        lifecycleMutex.withLock {
            if (daemonReady.isCompleted) return
            val daemon = try {
                start(
                    File(applicationContext.dataDir, "engine").path,
                    applicationContext.dataDir.path,
                    "${applicationContext.packageName}.docker",
                    PLATFORMS,
                    containers,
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
    }

    override suspend fun children(): List<EmployeeRef> = containers.employees()

    @OptIn(ExperimentalCoroutinesApi::class)
    override suspend fun close() {
        daemonReady.cancel()
        lifecycleMutex.withLock {
            if (
                !stopped &&
                daemonReady.isCompleted &&
                daemonReady.getCompletionExceptionOrNull() == null
            ) {
                stopped = true
                daemonReady.getCompleted().stop()
            }
        }
    }

    private companion object {
        /** Sentries run arm64 programs directly and x86_64 programs through xta64. */
        const val PLATFORMS = "linux/arm64,linux/amd64"
    }
}
