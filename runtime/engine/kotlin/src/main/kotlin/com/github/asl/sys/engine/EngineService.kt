package com.github.asl.sys.engine

import android.os.IBinder
import android.util.Log
import com.github.asl.foundation.os.AndroidCaCertStore
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.process.EmployeeFactory
import com.github.asl.process.EmployeeHost
import com.github.asl.process.EmployeeLaunchPolicy
import com.github.asl.process.EmployeeService
import com.github.asl.sys.engine.gobind.engine.Daemon
import com.github.asl.sys.engine.gobind.engine.start
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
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
class EngineService : EmployeeService<EmptyArgument>() {
    @AutoService(EmployeeFactory::class)
    class Factory :
        EmployeeFactory<EmptyArgument>(
            type = TYPE,
            argumentsType = EmptyArgument::class.java,
            argumentsSerializer = EmptyArgument.serializer(),
            launchPolicy = EmployeeLaunchPolicy.Persistent(EmptyArgument),
            serviceFactory = ::EngineService,
        )

    private val sentryType by lazy { factories.get(SENTRY_TYPE).type }
    private val daemonReady = CompletableDeferred<Daemon>()
    private val containers by lazy { EngineContainerHost(sentryType, daemonReady, scope) }
    private val lifecycleMutex = Mutex()
    private var stopped = false

    // Keeps dockerd and its containers running while Supervisor restarts.
    override val retainSelf: Boolean = true
    override val enableDumpable: Boolean = true

    override fun createEndpointBinder(): IBinder = EngineControlBinder.asBinder(
        object : EngineControl {
            override suspend fun socketPath(): String = daemonReady.await().socketPath()

            override suspend fun readConfig(): String = daemonReady.await().readConfig()

            override suspend fun updateConfig(configJson: String) {
                daemonReady.await().updateConfig(configJson)
            }

            override suspend fun probeRegistry(target: String): String =
                daemonReady.await().probeRegistry(target)
        },
        scope,
    )

    override suspend fun onHostAttached(host: EmployeeHost) {
        containers.attachHost(host)
        lifecycleMutex.withLock {
            if (daemonReady.isCompleted) return
            val caCertsPem = withContext(Dispatchers.IO) {
                try {
                    AndroidCaCertStore().loadPemBundle()
                } catch (cancel: CancellationException) {
                    throw cancel
                } catch (error: Throwable) {
                    Log.w(TAG, "加载 AndroidCAStore 失败，dockerd 将回退至 Go 默认证书扫描", error)
                    ByteArray(0)
                }
            }
            val daemon = try {
                start(
                    File(applicationContext.dataDir, "engine").path,
                    applicationContext.dataDir.path,
                    "${applicationContext.packageName}.docker",
                    PLATFORMS,
                    caCertsPem,
                    containers,
                )
            } catch (error: Throwable) {
                daemonReady.completeExceptionally(error)
                throw error
            }
            if (!daemonReady.complete(daemon)) {
                withContext(NonCancellable) {
                    runCatching { daemon.stop() }.onFailure {
                        Log.w(TAG, "Failed to stop unused dockerd instance", it)
                    }
                }
            }
        }
    }

    override suspend fun collectChildren(): List<EmployeeRef> = containers.employees()

    @OptIn(ExperimentalCoroutinesApi::class)
    override suspend fun onClose() {
        containers.close()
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
        const val TAG = "AslEngine"
        val TYPE = EmployeeType("engine")
        val SENTRY_TYPE = EmployeeType("sentry")

        /** Sentries run arm64 programs directly and x86/x86_64 programs through xta64. */
        const val PLATFORMS = "linux/arm64,linux/amd64,linux/386"
    }
}
