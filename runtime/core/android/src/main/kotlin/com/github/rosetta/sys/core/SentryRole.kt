package com.github.rosetta.sys.core

import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import android.os.Process
import android.util.Log
import com.github.rosetta.proto.hosted.ContainerStats
import com.github.rosetta.proto.hosted.ContainerStatus
import com.github.rosetta.proto.hosted.CpuFeatures
import com.github.rosetta.proto.hosted.ExecRequest
import com.github.rosetta.proto.hosted.ExecutorPhase
import com.github.rosetta.proto.hosted.ExecutorUsageSnapshot
import com.github.rosetta.proto.hosted.ExtractOptions
import com.github.rosetta.proto.hosted.FileOpResult
import com.github.rosetta.proto.hosted.MemoryUsage
import com.github.rosetta.proto.hosted.NetworkInterface
import com.github.rosetta.proto.hosted.PathStat
import com.github.rosetta.proto.hosted.ProcessList
import com.github.rosetta.proto.hosted.ProfileRequest
import com.github.rosetta.proto.hosted.Rootfs
import com.github.rosetta.proto.hosted.Route
import com.github.rosetta.proto.hosted.SyscallCompatibility
import com.github.rosetta.proto.hosted.TraceCreateRequest
import com.github.rosetta.proto.hosted.TraceSessionList
import com.github.rosetta.sys.core.gobind.bind.sentryBoot
import com.github.rosetta.sys.core.gobind.proxy.toGobind
import com.github.rosetta.sys.core.gobind.sentry.Sentry_ as NativeSentry
import com.github.rosetta.sys.core.gobind.sentry.StreamDescriptors
import com.github.rosetta.sys.core.gobind.sentry.archivePath
import com.github.rosetta.sys.core.gobind.sentry.checkpoint
import com.github.rosetta.sys.core.gobind.sentry.connect
import com.github.rosetta.sys.core.gobind.sentry.createSubcontainer
import com.github.rosetta.sys.core.gobind.sentry.destroySubcontainer
import com.github.rosetta.sys.core.gobind.sentry.exec
import com.github.rosetta.sys.core.gobind.sentry.extractToDir
import com.github.rosetta.sys.core.gobind.sentry.memoryUsage
import com.github.rosetta.sys.core.gobind.sentry.pause
import com.github.rosetta.sys.core.gobind.sentry.processes
import com.github.rosetta.sys.core.gobind.sentry.restore
import com.github.rosetta.sys.core.gobind.sentry.resume
import com.github.rosetta.sys.core.gobind.sentry.start
import com.github.rosetta.sys.core.gobind.sentry.startSubcontainer
import com.github.rosetta.sys.core.gobind.sentry.statPath
import com.github.rosetta.sys.core.gobind.sentry.stats
import com.github.rosetta.sys.core.gobind.sentry.stop
import com.github.rosetta.sys.core.gobind.sentry.trimIdleExecutors
import com.github.rosetta.sys.core.gobind.sentry.waitDone
import com.github.rosetta.sys.core.gobind.sentry.waitExit
import com.github.rosetta.sys.core.gobind.sentry.waitSubcontainer
import com.github.rosetta.sys.core.parcel.Envelope
import com.github.rosetta.sys.core.parcel.SentryState
import com.github.rosetta.sys.core.parcel.SharedByteStream
import com.github.rosetta.worker.IWorkerHost
import com.github.rosetta.worker.Role
import com.github.rosetta.worker.RoleFactory
import com.github.rosetta.worker.WorkerEnvironment
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.StringArgument
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerRef
import com.github.rosetta.worker.parcel.WorkerRequest
import com.google.auto.service.AutoService
import go.Seq
import java.util.Base64
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.KSerializer
import kotlinx.serialization.Serializable
import kotlinx.serialization.descriptors.PrimitiveKind
import kotlinx.serialization.descriptors.PrimitiveSerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder
import org.json.JSONObject

class SentryRole(arguments: Arguments, environment: WorkerEnvironment) :
    Role<SentryRole.Arguments, ISentry>(arguments, environment) {
    // A rootfs without mounts uses the spec's root path.
    @Parcelize
    @Serializable
    data class Arguments(
        val containerId: String,
        val specJson: String,
        @Serializable(with = RootfsSerializer::class)
        val rootfs: Rootfs = Rootfs.getDefaultInstance(),
        /** The OCI bundle that `runsc state` reports; null for containers of the engine. */
        val bundlePath: String? = null,
    ) : Parcelable {
        /** Stores the protobuf encoding as Base64 in the persisted arguments. */
        object RootfsSerializer : KSerializer<Rootfs> {
            override val descriptor =
                PrimitiveSerialDescriptor("rosetta.hosted.Rootfs", PrimitiveKind.STRING)
            override fun serialize(encoder: Encoder, value: Rootfs) =
                encoder.encodeString(Base64.getEncoder().encodeToString(value.toByteArray()))
            override fun deserialize(decoder: Decoder): Rootfs =
                Rootfs.parseFrom(Base64.getDecoder().decode(decoder.decodeString()))
        }
    }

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
    private val executorRole = environment.roles.get(ExecutorRole.Factory::class.java).key
    private val listeners = mutableListOf<ISentryListener>()
    private var exited: Int? = null

    @Volatile private var host: IWorkerHost? = null

    @Volatile private var native: NativeSentry? = null

    override val retainSelf: Boolean = true

    override suspend fun close() {
        closing.set(true)
        if (initialized.get()) {
            val runtime = try {
                ready.await()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Throwable) {
                null
            }
            runtime?.stop()
        }
        children.close()
    }

    override suspend fun attachHost(host: IWorkerHost) {
        this.host = host
        native?.swapHost(adapter(host).toGobind(scope))
    }

    override suspend fun children(): List<WorkerRef> {
        val runtime = native
        val retiring = if (runtime != null) {
            ExecutorUsageSnapshot.parseFrom(runtime.executorUsage()).executorsList
                .filter { it.phase == ExecutorPhase.RETIRING }
                .map { it.workerId }
                .toSet()
        } else {
            emptySet()
        }
        return children.adoptable(retiring)
    }

    override suspend fun trim() {
        native?.trimIdleExecutors()
    }

    private fun adapter(host: IWorkerHost) = SentryHostBinderAdapter(
        host,
        children,
        applicationContext.assets,
        executorRole,
        ::exitedWith,
        { Log.w(TAG, "Waiting for Supervisor adoption") },
        scope,
    )

    private fun exitedWith(code: Int) {
        val targets = synchronized(listeners) {
            if (exited != null) return
            exited = code
            listeners.toList().also { listeners.clear() }
        }
        // Supervisor keeps the code for runsc state after this process dies.
        runCatching { host?.exited(code) }
            .onFailure { error -> Log.w(TAG, "Reporting exit code $code failed", error) }
        targets.forEach { runCatching { it.onExit(code) }.onFailure {} }
    }

    private fun stateOf(runtime: NativeSentry?): SentryState {
        val value = runtime?.state()
            ?: return SentryState(SentryState.STATE_CREATING, 0, Process.myPid())
        val state = when (ContainerStatus.forNumber(value.status().toInt())) {
            ContainerStatus.CONTAINER_CREATED -> SentryState.STATE_CREATED

            ContainerStatus.CONTAINER_RUNNING -> SentryState.STATE_RUNNING

            ContainerStatus.CONTAINER_PAUSED -> SentryState.STATE_PAUSED

            ContainerStatus.CONTAINER_STOPPED -> SentryState.STATE_STOPPED

            ContainerStatus.CONTAINER_STATUS_UNSPECIFIED, ContainerStatus.UNRECOGNIZED, null ->
                error("Unknown container status: ${value.status()}")
        }
        return SentryState(state, value.exitCode().toInt(), Process.myPid())
    }

    private fun requireNative(): NativeSentry =
        requireNotNull(native) { "Sentry has not been initialized" }

    private fun fdOf(files: Array<ParcelFileDescriptor?>, index: Int): Long =
        files.getOrNull(index)?.detachFd()?.toLong() ?: -1L

    /** Go owns the FDs that it took; a rejected call closes the rest at once. */
    private fun <Result> withStdio(
        files: Array<ParcelFileDescriptor?>,
        action: () -> Result,
    ): Result = try {
        action()
    } finally {
        files.forEach { runCatching { it?.close() }.onFailure {} }
    }

    private fun adoptStream(descriptors: StreamDescriptors) = SharedByteStream(
        ParcelFileDescriptor.adoptFd(descriptors.memoryFD().toInt()),
        ParcelFileDescriptor.adoptFd(descriptors.controlFD().toInt()),
        descriptors.capacity().toInt(),
        descriptors.slotBytes().toInt(),
    )

    override val endpoint: ISentry = object : ISentry.Stub() {
        override fun initialize(): SentryState = fromBinder {
            check(initialized.compareAndSet(false, true)) { "Sentry already initialized" }
            var created: NativeSentry? = null
            var displayWorkerId: WorkerId? = null
            val supervisor = checkNotNull(host) { "Sentry has no Supervisor host" }
            runCatching {
                check(!closing.get()) { "Sentry is stopping" }
                if (hasDisplayEnabled(arguments.specJson)) {
                    val displayFactory = checkNotNull(
                        environment.roles.find(DISPLAY_ROLE),
                    ) { "Display role unavailable for dev.rosetta.display=true" }
                    val spawned = supervisor.spawn(
                        WorkerRequest(
                            displayFactory.key,
                            StringArgument(arguments.containerId),
                            name = "display:${arguments.containerId}",
                        ),
                    )
                    displayWorkerId = spawned.id
                    children.retainAuxiliary(spawned.worker)
                }
                Seq.setContext(applicationContext)
                val runtime = sentryBoot(
                    arguments.containerId,
                    applicationContext.dataDir.absolutePath,
                    arguments.specJson,
                    arguments.rootfs.toByteArray(),
                    adapter(supervisor).toGobind(scope),
                )
                created = runtime
                check(!closing.get()) { "Sentry stopped during initialization" }
                native = runtime
                ready.complete(runtime)
                scope.launch {
                    runtime.waitDone()
                    environment.terminate()
                }
                stateOf(runtime)
            }.onFailure { error ->
                ready.completeExceptionally(error)
                withContext(NonCancellable) {
                    runCatching { created?.stop() }.onFailure {}
                    displayWorkerId?.let { id -> runCatching { supervisor.stop(id) }.onFailure {} }
                }
            }.getOrThrow()
        }

        override fun addListener(listener: ISentryListener) {
            val code = synchronized(listeners) {
                exited.also { if (it == null) listeners.add(listener) }
            }
            code?.let { runCatching { listener.onExit(it) }.onFailure {} }
        }

        override fun removeListener(listener: ISentryListener) {
            synchronized(listeners) { listeners.remove(listener) }
        }

        override fun start(stdio: Array<ParcelFileDescriptor?>) = withStdio(stdio) {
            fromBinder { requireNative().start(fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2)) }
        }
        override fun createSubcontainer(
            containerId: String,
            specJson: String,
            rootfs: Envelope<Rootfs>,
            pidTargetId: String,
            ipcTargetId: String,
        ) = fromBinder {
            require(!hasDisplayEnabled(specJson)) {
                "Subcontainers cannot enable $DISPLAY_ANNOTATION"
            }
            requireNative().createSubcontainer(
                containerId,
                specJson,
                rootfs.payload.toByteArray(),
                pidTargetId,
                ipcTargetId,
            )
        }
        override fun startSubcontainer(
            containerId: String,
            stdio: Array<ParcelFileDescriptor?>,
            listener: ISentryListener?,
        ) = withStdio(stdio) {
            fromBinder {
                val runtime = requireNative()
                runtime.startSubcontainer(
                    containerId,
                    fdOf(stdio, 0),
                    fdOf(stdio, 1),
                    fdOf(stdio, 2),
                )
                if (listener != null) {
                    scope.launch {
                        val code = try {
                            runtime.waitSubcontainer(containerId)
                        } catch (cancel: CancellationException) {
                            throw cancel
                        } catch (_: Throwable) {
                            -1L
                        }
                        runCatching { listener.onExit(code.toInt()) }.onFailure {}
                    }
                }
            }
        }
        override fun destroySubcontainer(containerId: String) = fromBinder {
            requireNative().destroySubcontainer(containerId)
        }
        override fun pause() = fromBinder { requireNative().pause() }
        override fun resume() = fromBinder { requireNative().resume() }
        override fun checkpoint(imagePath: String, leaveRunning: Boolean) = fromBinder {
            requireNative().checkpoint(imagePath, leaveRunning)
        }
        override fun restore(imagePath: String, stdio: Array<ParcelFileDescriptor?>) =
            withStdio(stdio) {
                fromBinder {
                    val runtime = requireNative()
                    runtime.restore(imagePath, fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
                }
            }
        override fun signal(containerId: String, signo: Int, all: Boolean) = fromBinder {
            requireNative().signal(containerId, signo.toLong(), all)
        }
        override fun signalForeground(containerId: String, signo: Int) = fromBinder {
            requireNative().signalForeground(containerId, signo.toLong())
        }
        override fun state(): SentryState = fromBinder { stateOf(native) }
        override fun executorUsage(): Envelope<ExecutorUsageSnapshot> = fromBinder {
            Envelope(ExecutorUsageSnapshot.parseFrom(requireNative().executorUsage()))
        }
        override fun processes(containerId: String): Envelope<ProcessList> = fromBinder {
            Envelope(ProcessList.parseFrom(requireNative().processes(containerId)))
        }
        override fun memoryUsage(full: Boolean): Envelope<MemoryUsage> = fromBinder {
            Envelope(MemoryUsage.parseFrom(requireNative().memoryUsage(full)))
        }
        override fun stats(containerId: String): Envelope<ContainerStats> = fromBinder {
            Envelope(ContainerStats.parseFrom(requireNative().stats(containerId)))
        }
        override fun readCgroupControl(
            controller: String,
            groupPath: String,
            name: String,
        ): String = fromBinder {
            requireNative().readCgroupControl(controller, groupPath, name)
        }

        override fun writeCgroupControl(
            controller: String,
            groupPath: String,
            name: String,
            value: String,
        ) = fromBinder {
            requireNative().writeCgroupControl(controller, groupPath, name, value)
        }

        override fun updatePidsLimit(limit: Long) = fromBinder {
            requireNative().updatePidsLimit(limit)
        }

        override fun readFile(path: String, offset: Long, size: Long): SharedByteStream =
            fromBinder { adoptStream(requireNative().readFile(path, offset, size)) }

        override fun dumpStacks(): SharedByteStream =
            fromBinder { adoptStream(requireNative().dumpStacks()) }

        override fun profile(request: Envelope<ProfileRequest>): SharedByteStream =
            fromBinder { adoptStream(requireNative().profile(request.payload.toByteArray())) }

        override fun metricMetadata(): SharedByteStream =
            fromBinder { adoptStream(requireNative().metricMetadata()) }

        override fun exportMetrics(prefix: String, filter: String): SharedByteStream =
            fromBinder { adoptStream(requireNative().exportMetrics(prefix, filter)) }

        override fun createTrace(request: Envelope<TraceCreateRequest>) = fromBinder {
            requireNative().createTrace(request.payload.toByteArray())
        }

        override fun deleteTrace(name: String) = fromBinder { requireNative().deleteTrace(name) }

        override fun listTrace(): Envelope<TraceSessionList> = fromBinder {
            // gomobile delivers a zero-byte Protobuf as null.
            val encoded = requireNative().listTrace() ?: ByteArray(0)
            Envelope(TraceSessionList.parseFrom(encoded))
        }

        override fun traceMetadata(): SharedByteStream =
            fromBinder { adoptStream(requireNative().traceMetadata()) }

        override fun streamTrace(): SharedByteStream =
            fromBinder { adoptStream(requireNative().streamTrace()) }

        override fun cpuFeatures(): Envelope<CpuFeatures> = fromBinder {
            Envelope(CpuFeatures.parseFrom(requireNative().cpuFeatures()))
        }

        override fun syscallCompatibility(
            os: String,
            arch: String,
        ): Envelope<SyscallCompatibility> = fromBinder {
            Envelope(
                SyscallCompatibility.parseFrom(requireNative().syscallCompatibility(os, arch)),
            )
        }

        override fun setLogLevel(level: Int) = fromBinder {
            requireNative().setLogLevel(level.toLong())
        }

        override fun statPath(containerId: String, path: String): Envelope<PathStat> = fromBinder {
            Envelope(PathStat.parseFrom(requireNative().statPath(containerId, path)))
        }

        override fun archivePath(
            containerId: String,
            path: String,
            output: ParcelFileDescriptor,
        ): Envelope<FileOpResult> = output.use { pfd ->
            fromBinder {
                val runtime = requireNative()
                Envelope(
                    FileOpResult.parseFrom(
                        runtime.archivePath(containerId, path, pfd.detachFd().toLong()),
                    ),
                )
            }
        }

        override fun extractToDir(
            containerId: String,
            path: String,
            options: Envelope<ExtractOptions>,
            input: ParcelFileDescriptor,
        ): Envelope<FileOpResult> = input.use { pfd ->
            fromBinder {
                val runtime = requireNative()
                val encoded = options.payload.toByteArray()
                Envelope(
                    FileOpResult.parseFrom(
                        runtime.extractToDir(containerId, path, encoded, pfd.detachFd().toLong()),
                    ),
                )
            }
        }

        override fun connect(network: String, address: String): ParcelFileDescriptor = fromBinder {
            ParcelFileDescriptor.adoptFd(requireNative().connect(network, address).toInt())
        }

        override fun redirect(network: String, guestAddress: String, hostAddress: String) =
            fromBinder {
                requireNative().redirect(network, guestAddress, hostAddress)
            }

        override fun addNetworkInterface(
            link: ParcelFileDescriptor,
            config: Envelope<NetworkInterface>,
        ) = fromBinder {
            requireNative().addNetworkInterface(
                config.payload.toByteArray(),
                link.detachFd().toLong(),
            )
        }

        override fun removeNetworkInterface(name: String) = fromBinder {
            requireNative().removeNetworkInterface(name)
        }

        override fun addRoute(route: Envelope<Route>) = fromBinder {
            requireNative().addRoute(route.payload.toByteArray())
        }

        override fun removeRoute(route: Envelope<Route>) = fromBinder {
            requireNative().removeRoute(route.payload.toByteArray())
        }

        override fun exec(
            containerId: String,
            request: Envelope<ExecRequest>,
            stdio: Array<ParcelFileDescriptor?>,
        ): IExecSession = withStdio(stdio) {
            fromBinder {
                val session = requireNative().exec(
                    containerId,
                    request.payload.toByteArray(),
                    fdOf(stdio, 0),
                    fdOf(stdio, 1),
                    fdOf(stdio, 2),
                )
                object : IExecSession.Stub() {
                    override fun signal(signo: Int) = fromBinder {
                        runCatching { session.signal(signo.toLong()) }.onFailure {}
                        Unit
                    }
                    override fun signalForeground(signo: Int) = fromBinder {
                        runCatching { session.signalForeground(signo.toLong()) }.onFailure {}
                        Unit
                    }
                    override fun addListener(listener: IExecSessionListener) = fromBinder {
                        scope.launch {
                            val code = try {
                                session.waitExit()
                            } catch (cancel: CancellationException) {
                                throw cancel
                            } catch (_: Throwable) {
                                -1L
                            }
                            runCatching { listener.onExit(code.toInt()) }.onFailure {}
                        }
                        Unit
                    }
                }
            }
        }
    }

    companion object {
        private const val TAG = "RosettaSentry"
        private const val DISPLAY_ANNOTATION = "dev.rosetta.display"
        private val DISPLAY_ROLE = RoleKey("display")

        private fun hasDisplayEnabled(specJson: String): Boolean {
            val annotations = JSONObject(specJson).optJSONObject("annotations") ?: return false
            return annotations.optString(DISPLAY_ANNOTATION) == "true"
        }
    }
}
