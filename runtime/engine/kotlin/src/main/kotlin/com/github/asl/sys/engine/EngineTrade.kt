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
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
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
    private val lifecycle: DaemonLifecycle<Daemon> = DaemonLifecycle(
        startDaemon = {
            start(
                File(applicationContext.dataDir, "engine").path,
                applicationContext.dataDir.path,
                "${applicationContext.packageName}.docker",
                PLATFORMS,
                containers,
            )
        },
        stopDaemon = { it.stop() },
    )
    private val containers: EngineContainerHost =
        EngineContainerHost(applicationContext, sentryTrade, lifecycle.ready, scope)

    // Keeps dockerd and its containers running while Boss restarts.
    override val retainSelf: Boolean = true

    override val endpoint: EngineControl = object : EngineControl {
        override suspend fun socketPath(): String = lifecycle.ready.await().socketPath()

        override suspend fun readConfig(): String = lifecycle.ready.await().readConfig()

        override suspend fun updateConfig(configJson: String) {
            lifecycle.ready.await().updateConfig(configJson)
        }

        override suspend fun probeRegistry(target: String): String =
            lifecycle.ready.await().probeRegistry(target)
    }

    override suspend fun attachHost(host: EmployeeHost) {
        containers.attachHost(host)
        lifecycle.ensureStarted()
    }

    override suspend fun children(): List<EmployeeRef> = containers.employees()

    override suspend fun close() {
        lifecycle.close()
    }

    /**
     * Coordinates one-shot daemon startup against [close] so closing during an in-flight startup
     * always waits for startup and shutdown to finish before returning.
     */
    internal class DaemonLifecycle<T>(
        private val startDaemon: suspend () -> T,
        private val stopDaemon: suspend (T) -> Unit,
    ) {
        val ready = CompletableDeferred<T>()
        private val started = AtomicBoolean(false)
        private val closing = AtomicBoolean(false)
        private val stopped = AtomicBoolean(false)
        private val startupDone = CompletableDeferred<Unit>()

        suspend fun ensureStarted() {
            if (closing.get() || !started.compareAndSet(false, true)) return
            if (closing.get()) {
                ready.cancel()
                startupDone.complete(Unit)
                return
            }
            try {
                val daemon = startDaemon()
                if (closing.get() || !ready.complete(daemon)) {
                    if (stopped.compareAndSet(false, true)) {
                        withContext(NonCancellable) {
                            runCatching { stopDaemon(daemon) }.onFailure {}
                        }
                    }
                }
            } catch (error: Throwable) {
                ready.completeExceptionally(error)
                throw error
            } finally {
                startupDone.complete(Unit)
            }
        }

        @OptIn(ExperimentalCoroutinesApi::class)
        suspend fun close() {
            closing.set(true)
            ready.cancel()
            if (started.get()) {
                startupDone.await()
            }
            if (
                ready.isCompleted &&
                ready.getCompletionExceptionOrNull() == null &&
                stopped.compareAndSet(false, true)
            ) {
                stopDaemon(ready.getCompleted())
            }
        }
    }

    private companion object {
        /** Sentries run arm64 programs directly and x86_64 programs through xta64. */
        const val PLATFORMS = "linux/arm64,linux/amd64"
    }
}
