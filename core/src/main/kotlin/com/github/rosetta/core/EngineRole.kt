package com.github.rosetta.core

import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.rosetta.core.gobind.bind.Bind
import com.github.rosetta.core.gobind.engine.Daemon
import com.github.rosetta.core.gobind.engine.ExecSession
import com.github.rosetta.core.gobind.engine.ExecSessionListener
import com.github.rosetta.core.gobind.engine.Host
import com.github.rosetta.core.parcel.Envelope
import com.github.rosetta.core.parcel.RoleKey
import com.github.rosetta.core.parcel.SpawnedWorker
import com.github.rosetta.core.parcel.WorkerInfo
import com.github.rosetta.core.parcel.WorkerRef
import com.github.rosetta.core.parcel.WorkerRequest
import com.github.rosetta.proto.hosted.ExecRequest
import com.github.rosetta.proto.hosted.ExtractOptions
import com.github.rosetta.proto.hosted.NetworkInterface
import com.github.rosetta.proto.hosted.Rootfs
import com.github.rosetta.proto.hosted.Route
import com.google.auto.service.AutoService
import go.Seq
import java.io.File
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CompletableDeferred
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/**
 * The Docker Engine: dockerd and its embedded containerd run in Go in this Worker. Each
 * containerd task is a Sentry child of this Worker, so the containers stop with the engine, as
 * a daemon restart without live-restore stops them.
 */
class EngineRole(arguments: Arguments, environment: WorkerEnvironment) :
    Role<EngineRole.Arguments, IEngine>(arguments, environment) {
    @Parcelize
    @Serializable
    data object Arguments : Parcelable

    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : RoleFactory<Arguments, IEngine> {
        override val key = RoleKey("engine")
        override val argumentsType = Arguments::class.java
        override val argumentsSerializer = Arguments.serializer()
        override val persistentArguments = Arguments
        override fun create(arguments: Arguments, environment: WorkerEnvironment) =
            EngineRole(arguments, environment)
        override fun asInterface(binder: IBinder): IEngine = IEngine.Stub.asInterface(binder)
    }

    private val sentryRole =
        RoleFactoryRegistry.getInstance(applicationContext).get(SentryRole.Factory::class.java).key
    private val containers = ContainerHost()
    private val daemonReady = CompletableDeferred<Daemon>()
    private var daemon: Daemon? = null
    private var selfHold: AutoCloseable? = null

    override val endpoint: IEngine = object : IEngine.Stub() {
        override fun socketPath(): String = fromBinder { daemonReady.await().socketPath() }

        override fun readConfig(): String = fromBinder { daemonReady.await().readConfig() }

        override fun updateConfig(configJson: String) = fromBinder {
            daemonReady.await().updateConfig(configJson)
        }

        override fun probeRegistry(target: String): String = fromBinder {
            daemonReady.await().probeRegistry(target)
        }
    }

    // Keeps dockerd and its containers running while Supervisor restarts.
    override suspend fun bound() {
        selfHold = environment.retainSelf()
    }

    override suspend fun attachHost(host: IWorkerHost) {
        containers.host = host
        if (daemon != null) return
        Seq.setContext(applicationContext)
        val started = try {
            Bind.engineStart(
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
        containers.daemon = started
        daemon = started
        daemonReady.complete(started)
    }

    override suspend fun children(): List<WorkerRef> = containers.workers()

    override suspend fun close() {
        daemonReady.cancel()
        try {
            daemon?.stop()
        } finally {
            selfHold?.close()
            selfHold = null
        }
    }

    /** Runs the containers of containerd tasks; FDs from Go belong to the callee. */
    private inner class ContainerHost : Host {
        @Volatile lateinit var host: IWorkerHost

        @Volatile lateinit var daemon: Daemon
        private val running = ConcurrentHashMap<String, Child>()

        // A Sentry that dies without reporting init's exit was killed. The task keeps the first
        // exit, and a normal exit reaches the listener long before the process ends.
        private inner class Child(val containerID: String, val spawned: SpawnedWorker) :
            IBinder.DeathRecipient {
            val sentry: ISentry = ISentry.Stub.asInterface(spawned.endpoint)

            override fun binderDied() =
                daemon.containerExited(containerID, WorkerInfo.KILLED_EXIT_CODE)
        }

        fun workers(): List<WorkerRef> = running.values.map { it.spawned.worker }

        override fun create(containerID: String, specJSON: String, rootfs: ByteArray?): Long {
            // gomobile delivers a zero-byte Protobuf as null.
            val parsedRootfs = Rootfs.parseFrom(rootfs ?: ByteArray(0))
            val arguments = SentryRole.Arguments(containerID, specJSON, parsedRootfs)
            val child = Child(containerID, host.spawn(WorkerRequest(sentryRole, arguments)))
            var created = false
            try {
                check(running.putIfAbsent(containerID, child) == null) {
                    "Container $containerID already exists"
                }
                child.spawned.endpoint.linkToDeath(child, 0)
                child.sentry.addListener(
                    object : ISentryListener.Stub() {
                        override fun onExit(code: Int) = daemon.containerExited(containerID, code)
                    },
                )
                val pid = child.sentry.initialize().pid.toLong()
                created = true
                return pid
            } finally {
                if (!created) {
                    running.remove(containerID, child)
                    runCatching { stop(child) }
                }
            }
        }

        override fun start(containerID: String, stdin: Long, stdout: Long, stderr: Long): Long {
            val stdio = longArrayOf(stdin, stdout, stderr)
                .map { ParcelFileDescriptor.adoptFd(it.toInt()) }
                .toTypedArray()
            try {
                val sentry = sentry(containerID)
                sentry.start(stdio)
                return sentry.state().pid.toLong()
            } finally {
                // Binder hands copies to the Sentry; these are this side's.
                stdio.forEach(ParcelFileDescriptor::close)
            }
        }

        override fun signal(containerID: String, signal: Int, all: Boolean) =
            sentry(containerID).signal(signal, all)

        override fun signalForeground(containerID: String, signal: Int) =
            sentry(containerID).signalForeground(signal)

        override fun pause(containerID: String) = sentry(containerID).pause()

        override fun resume(containerID: String) = sentry(containerID).resume()

        override fun checkpoint(containerID: String, imagePath: String, leaveRunning: Boolean) =
            sentry(containerID).checkpoint(imagePath, leaveRunning)

        override fun restore(
            containerID: String,
            imagePath: String,
            stdin: Long,
            stdout: Long,
            stderr: Long,
        ): Long {
            val stdio = longArrayOf(stdin, stdout, stderr)
                .map { ParcelFileDescriptor.adoptFd(it.toInt()) }
                .toTypedArray()
            try {
                val sentry = sentry(containerID)
                sentry.restore(imagePath, stdio)
                return sentry.state().pid.toLong()
            } finally {
                // Binder hands copies to the Sentry; these are this side's.
                stdio.forEach(ParcelFileDescriptor::close)
            }
        }

        override fun writeCgroupControl(
            containerID: String,
            controller: String,
            groupPath: String,
            name: String,
            value: String,
        ) = sentry(containerID).writeCgroupControl(controller, groupPath, name, value)

        override fun delete(containerID: String) {
            val child = running[containerID] ?: error("No container $containerID")
            stop(child)
            running.remove(containerID, child)
        }

        private fun stop(child: Child) {
            // A deleted task has no exit to report. The link is gone if the Sentry already died.
            runCatching { child.spawned.endpoint.unlinkToDeath(child, 0) }
            host.stop(child.spawned.id)
        }

        override fun addNetworkInterface(containerID: String, link: Long, config: ByteArray) =
            ParcelFileDescriptor.adoptFd(link.toInt()).use {
                sentry(containerID).addNetworkInterface(
                    it,
                    Envelope(NetworkInterface.parseFrom(config)),
                )
            }

        override fun removeNetworkInterface(containerID: String, name: String) =
            sentry(containerID).removeNetworkInterface(name)

        override fun addRoute(containerID: String, route: ByteArray) =
            sentry(containerID).addRoute(Envelope(Route.parseFrom(route)))

        override fun removeRoute(containerID: String, route: ByteArray) =
            sentry(containerID).removeRoute(Envelope(Route.parseFrom(route)))

        override fun connect(containerID: String, network: String, address: String): Long =
            sentry(containerID).connect(network, address).detachFd().toLong()

        override fun redirect(
            containerID: String,
            network: String,
            guestAddress: String,
            hostAddress: String,
        ) = sentry(containerID).redirect(network, guestAddress, hostAddress)

        override fun exec(
            containerID: String,
            processJSON: String,
            stdin: Long,
            stdout: Long,
            stderr: Long,
            listener: ExecSessionListener,
        ): ExecSession {
            val stdio = longArrayOf(stdin, stdout, stderr)
                .map { ParcelFileDescriptor.adoptFd(it.toInt()) }
                .toTypedArray()
            try {
                val request = ExecRequest.newBuilder().setProcessJson(processJSON).build()
                val session = sentry(containerID).exec(Envelope(request), stdio)
                session.addListener(
                    object : IExecSessionListener.Stub() {
                        override fun onExit(code: Int) = listener.onExit(code)
                    },
                )
                return object : ExecSession {
                    override fun signal(signal: Int) = session.signal(signal)
                    override fun signalForeground(signal: Int) = session.signalForeground(signal)
                }
            } finally {
                // Binder hands copies to the Sentry; these are this side's.
                stdio.forEach(ParcelFileDescriptor::close)
            }
        }

        override fun processes(containerID: String): ByteArray =
            sentry(containerID).processes().payload.toByteArray()

        override fun stats(containerID: String): ByteArray =
            sentry(containerID).stats().payload.toByteArray()

        override fun statPath(containerID: String, path: String): ByteArray =
            sentry(containerID).statPath(path).payload.toByteArray()

        override fun archivePath(containerID: String, path: String, outputFD: Long): ByteArray =
            ParcelFileDescriptor.adoptFd(outputFD.toInt()).use {
                sentry(containerID).archivePath(path, it).payload.toByteArray()
            }

        override fun extractToDir(
            containerID: String,
            path: String,
            options: ByteArray?,
            inputFD: Long,
        ): ByteArray = ParcelFileDescriptor.adoptFd(inputFD.toInt()).use {
            // gomobile delivers a zero-byte Protobuf as null.
            val parsedOptions = ExtractOptions.parseFrom(options ?: ByteArray(0))
            sentry(containerID).extractToDir(
                path,
                Envelope(parsedOptions),
                it,
            ).payload.toByteArray()
        }

        private fun sentry(containerID: String): ISentry =
            (running[containerID] ?: error("No container $containerID")).sentry
    }

    private companion object {
        /** Sentries run arm64 programs directly and x86_64 programs through xta64. */
        const val PLATFORMS = "linux/arm64,linux/amd64"
    }
}
