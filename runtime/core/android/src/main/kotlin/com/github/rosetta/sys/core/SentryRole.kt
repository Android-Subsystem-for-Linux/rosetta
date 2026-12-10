package com.github.rosetta.sys.core

import android.os.IBinder
import android.os.Parcel
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import android.os.Process
import android.util.Log
import com.github.rosetta.proto.hosted.ContainerStatus
import com.github.rosetta.proto.hosted.ExecutorPhase
import com.github.rosetta.proto.hosted.ExecutorUsageSnapshot
import com.github.rosetta.proto.hosted.Rootfs
import com.github.rosetta.sys.core.gobind.bind.sentryBoot
import com.github.rosetta.sys.core.gobind.proxy.toGobind
import com.github.rosetta.sys.core.gobind.sentry.Sentry_ as NativeSentry
import com.github.rosetta.sys.core.gobind.sentry.StreamDescriptors
import com.github.rosetta.sys.core.gobind.sentry.stop
import com.github.rosetta.sys.core.gobind.sentry.trimIdleExecutors
import com.github.rosetta.sys.core.gobind.sentry.waitDone
import com.github.rosetta.sys.core.parcel.SentryState
import com.github.rosetta.worker.IWorkerHost
import com.github.rosetta.worker.Role
import com.github.rosetta.worker.RoleFactory
import com.github.rosetta.worker.WorkerEnvironment
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.ParcelUnit
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.SharedByteStream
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
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.parcelize.Parceler
import kotlinx.parcelize.Parcelize
import kotlinx.parcelize.TypeParceler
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
    @TypeParceler<Rootfs, Arguments.RootfsParceler>
    @Serializable
    data class Arguments(
        val containerId: String,
        val specJson: String,
        @Serializable(with = RootfsSerializer::class)
        val rootfs: Rootfs = Rootfs.getDefaultInstance(),
        /** The OCI bundle that `runsc state` reports; null for containers of the engine. */
        val bundlePath: String? = null,
    ) : Parcelable {
        /** Writes raw protobuf bytes into Parcel instead of Java Serializable reflection. */
        object RootfsParceler : Parceler<Rootfs> {
            override fun create(parcel: Parcel): Rootfs =
                Rootfs.parseFrom(parcel.createByteArray() ?: ByteArray(0))

            override fun Rootfs.write(parcel: Parcel, flags: Int) =
                parcel.writeByteArray(toByteArray())
        }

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

    @Volatile private var exitReportJob: Job? = null

    override val retainSelf: Boolean = true

    override val endpoint: ISentry = SentryEndpoint(this)

    internal val roleScope: CoroutineScope get() = scope

    internal fun <Result : Parcelable?> runAsync(
        reply: AsyncReply<Result>,
        onRejected: () -> Unit = {},
        action: suspend () -> Result,
    ) = asyncBinder(reply, onRejected, action)

    internal fun runAsyncUnit(
        reply: AsyncReply<ParcelUnit>,
        onRejected: () -> Unit = {},
        action: suspend () -> Unit,
    ) = asyncUnit(reply, onRejected, action)

    internal fun <Result> runSync(action: () -> Result): Result = syncBinder(action)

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

    internal fun addExitListener(listener: ISentryListener) {
        val code = synchronized(listeners) {
            exited.also { if (it == null) listeners.add(listener) }
        }
        code?.let { runCatching { listener.onExit(it) }.onFailure {} }
    }

    internal fun removeExitListener(listener: ISentryListener) {
        synchronized(listeners) { listeners.remove(listener) }
    }

    internal fun currentState(): SentryState = stateOf(native)

    internal fun requireNative(): NativeSentry =
        requireNotNull(native) { "Sentry has not been initialized" }

    internal fun adoptStream(descriptors: StreamDescriptors) = SharedByteStream(
        ParcelFileDescriptor.adoptFd(descriptors.memoryFD().toInt()),
        ParcelFileDescriptor.adoptFd(descriptors.controlFD().toInt()),
        descriptors.capacity().toInt(),
        descriptors.slotBytes().toInt(),
    )

    internal suspend fun bootSentry(): SentryState {
        check(initialized.compareAndSet(false, true)) { "Sentry already initialized" }
        var created: NativeSentry? = null
        var displayWorkerId: WorkerId? = null
        val supervisor = checkNotNull(host) { "Sentry has no Supervisor host" }
        return runCatching {
            check(!closing.get()) { "Sentry is stopping" }
            val displayArg = resolveDisplayArgument(arguments.containerId, arguments.specJson)
            if (displayArg != null) {
                val displayFactory = checkNotNull(
                    environment.roles.find(DISPLAY_ROLE),
                ) { "Display role unavailable for dev.rosetta.display=true" }
                val spawned = AsyncReply.await(supervisor) {
                    spawn(
                        WorkerRequest(
                            displayFactory.key,
                            displayArg,
                            name = "display:${arguments.containerId}",
                        ),
                        it,
                    )
                }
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
                exitReportJob?.join()
                environment.terminate()
            }
            stateOf(runtime)
        }.onFailure { error ->
            ready.completeExceptionally(error)
            withContext(NonCancellable) {
                runCatching { created?.stop() }.onFailure {}
                displayWorkerId?.let { id ->
                    runCatching { AsyncReply.await(supervisor) { stop(id, it) } }.onFailure {}
                }
            }
        }.getOrThrow()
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
        val currentHost = host
        exitReportJob = scope.launch {
            // Supervisor keeps the code for runsc state after this process dies.
            if (currentHost != null) {
                runCatching { AsyncReply.await(currentHost) { exited(code, it) } }
                    .onFailure { error -> Log.w(TAG, "Reporting exit code $code failed", error) }
            }
            targets.forEach { runCatching { it.onExit(code) }.onFailure {} }
        }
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

    companion object {
        private const val TAG = "RosettaSentry"
        internal const val DISPLAY_ANNOTATION = "dev.rosetta.display"
        internal const val DISPLAY_VULKAN_DRIVER_ANNOTATION = "dev.rosetta.display.vulkan-driver"
        private val DISPLAY_ROLE = RoleKey("display")

        internal fun resolveDisplayArgument(
            containerId: String,
            specJson: String,
        ): StringArgument? {
            val annotations = JSONObject(specJson).optJSONObject("annotations") ?: return null
            val hasDriver = annotations.has(DISPLAY_VULKAN_DRIVER_ANNOTATION)
            val enabled = annotations.optString(DISPLAY_ANNOTATION) == "true"
            if (!enabled) {
                require(!hasDriver) {
                    "$DISPLAY_VULKAN_DRIVER_ANNOTATION requires $DISPLAY_ANNOTATION=true"
                }
                return null
            }
            val payload = JSONObject().put("containerId", containerId)
            if (hasDriver) {
                val driverPath = annotations.getString(DISPLAY_VULKAN_DRIVER_ANNOTATION)
                require(isValidAbsoluteFilePath(driverPath)) {
                    "Invalid $DISPLAY_VULKAN_DRIVER_ANNOTATION path: '$driverPath'"
                }
                payload.put("vulkanDriverPath", driverPath)
            }
            return StringArgument(payload.toString())
        }

        private fun isValidAbsoluteFilePath(path: String): Boolean {
            if (path.isEmpty() || path.indexOf('\u0000') >= 0) return false
            if (!path.startsWith('/') || path.endsWith('/')) return false
            val parts = path.split('/')
            if (parts.any { it == ".." }) return false
            val last = parts.last()
            return last.isNotEmpty() && last != "."
        }
    }
}
