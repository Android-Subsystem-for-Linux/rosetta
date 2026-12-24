package com.github.asl.sys.engine

import android.os.IBinder
import android.util.Log
import com.github.asl.foundation.os.AndroidCaCertStore
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.RoleKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.EmployeeHost
import com.github.asl.process.Role
import com.github.asl.process.RoleFactory
import com.github.asl.process.RoleLaunchPolicy
import com.github.asl.sys.engine.gobind.engine.Daemon
import com.github.asl.sys.engine.gobind.engine.start
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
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
class EngineRole(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    Role<EmptyArgument, EngineControl>(arguments, environment) {
    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : RoleFactory<EmptyArgument, EngineControl> {
        override val key = RoleKey("engine")
        override val argumentsType = EmptyArgument::class.java
        override val argumentsSerializer = EmptyArgument.serializer()
        override val launchPolicy = RoleLaunchPolicy.Persistent(EmptyArgument)

        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            EngineRole(arguments, environment)

        override fun asBinder(endpoint: EngineControl, scope: CoroutineScope): IBinder =
            EngineControlBinder.asBinder(endpoint, scope)
    }

    private val sentryRole = environment.roles.get(SENTRY_ROLE_KEY).key
    private val daemonReady = CompletableDeferred<Daemon>()
    private val containers = EngineContainerHost(sentryRole, daemonReady, scope)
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
                    runCatching { daemon.stop() }.onFailure {}
                }
            }
        }
    }

    override suspend fun children(): List<EmployeeRef> = containers.employees()

    @OptIn(ExperimentalCoroutinesApi::class)
    override suspend fun close() {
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
        val SENTRY_ROLE_KEY = RoleKey("sentry")

        /** Sentries run arm64 programs directly and x86/x86_64 programs through xta64. */
        const val PLATFORMS = "linux/arm64,linux/amd64,linux/386"
    }
}
