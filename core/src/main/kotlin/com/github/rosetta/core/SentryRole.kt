package com.github.rosetta.core

import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Parcelable
import android.util.Log
import com.github.rosetta.core.gobind.bind.Bind
import com.github.rosetta.core.gobind.sentry.Sentry_ as NativeSentry
import com.github.rosetta.core.gobind.sentry.StreamDescriptors
import com.github.rosetta.core.parcel.ContainerInfo
import com.github.rosetta.core.parcel.ExecutorUsage
import com.github.rosetta.core.parcel.ParcelProtobufMessage
import com.github.rosetta.core.parcel.RoleKey
import com.github.rosetta.core.parcel.SentryChildren
import com.github.rosetta.core.parcel.SentryState
import com.github.rosetta.core.parcel.SharedByteStream
import com.github.rosetta.proto.hosted.ContainerStats
import com.github.rosetta.proto.hosted.ContainerStatus
import com.github.rosetta.proto.hosted.CpuFeatures
import com.github.rosetta.proto.hosted.ExecRequest
import com.github.rosetta.proto.hosted.ExecutorPhase
import com.github.rosetta.proto.hosted.ExecutorUsageSnapshot
import com.github.rosetta.proto.hosted.MemoryUsage
import com.github.rosetta.proto.hosted.NetworkInterface
import com.github.rosetta.proto.hosted.ProcessList
import com.github.rosetta.proto.hosted.ProfileRequest
import com.github.rosetta.proto.hosted.Rootfs
import com.github.rosetta.proto.hosted.Route
import com.github.rosetta.proto.hosted.SyscallCompatibility
import com.github.rosetta.proto.hosted.TraceCreateRequest
import com.github.rosetta.proto.hosted.TraceSessionList
import com.google.auto.service.AutoService
import go.Seq
import java.util.Base64
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.launch
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.KSerializer
import kotlinx.serialization.Serializable
import kotlinx.serialization.descriptors.PrimitiveKind
import kotlinx.serialization.descriptors.PrimitiveSerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder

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
        applicationContext.assets,
        { Log.w(TAG, "Waiting for Supervisor adoption") },
        scope,
    )

    private fun stateOf(runtime: NativeSentry): SentryState {
        val value = runtime.state()
        val state = when (ContainerStatus.forNumber(value.status().toInt())) {
            ContainerStatus.CONTAINER_CREATED -> ContainerInfo.STATE_CREATED

            ContainerStatus.CONTAINER_RUNNING -> ContainerInfo.STATE_RUNNING

            ContainerStatus.CONTAINER_PAUSED -> ContainerInfo.STATE_PAUSED

            ContainerStatus.CONTAINER_STOPPED -> ContainerInfo.STATE_STOPPED

            ContainerStatus.CONTAINER_STATUS_UNSPECIFIED, ContainerStatus.UNRECOGNIZED, null ->
                error("Unknown container status: ${value.status()}")
        }
        return SentryState(state, value.exitCode().toInt(), value.logicalCapacity())
    }

    private fun requireNative(): NativeSentry =
        requireNotNull(native) { "Sentry has not been initialized" }

    private fun fdOf(files: Array<ParcelFileDescriptor?>, index: Int): Long =
        files.getOrNull(index)?.detachFd()?.toLong() ?: -1L

    private fun adoptStream(descriptors: StreamDescriptors) = SharedByteStream(
        ParcelFileDescriptor.adoptFd(descriptors.memoryFD().toInt()),
        ParcelFileDescriptor.adoptFd(descriptors.controlFD().toInt()),
        descriptors.capacity().toInt(),
        descriptors.slotBytes().toInt(),
    )

    override val endpoint: ISentry = object : ISentry.Stub() {
        override fun initialize(host: ISentryHost): SentryState = fromBinder {
            check(initialized.compareAndSet(false, true)) { "Sentry already initialized" }
            var created: NativeSentry? = null
            runCatching {
                check(!closing.get()) { "Sentry is stopping" }
                Seq.setContext(applicationContext)
                val runtime = Bind.sentryBoot(
                    arguments.containerId,
                    applicationContext.dataDir.absolutePath,
                    arguments.specJson,
                    arguments.rootfs.toByteArray(),
                    adapter(host),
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
                runCatching { created?.stop() }
            }.getOrThrow()
        }

        override fun reconnectHost(host: ISentryHost): SentryState = fromBinder {
            val runtime = requireNative()
            runtime.swapHost(adapter(host))
            stateOf(runtime)
        }

        override fun children(): SentryChildren = fromBinder {
            val values = ExecutorUsageSnapshot.parseFrom(requireNative().executorUsage())
            children.snapshot(
                values.executorsList.associate { entry ->
                    entry.workerId to when (requireNotNull(entry.phase)) {
                        ExecutorPhase.ACTIVE -> ExecutorUsage.ACTIVE

                        ExecutorPhase.CLEANING -> ExecutorUsage.CLEANING

                        ExecutorPhase.IDLE -> ExecutorUsage.IDLE

                        ExecutorPhase.RETIRING -> ExecutorUsage.RETIRING

                        ExecutorPhase.UNSPECIFIED, ExecutorPhase.UNRECOGNIZED ->
                            error("Unknown executor phase: ${entry.phaseValue}")
                    }
                },
            )
        }

        override fun trimIdleExecutors() = fromBinder { requireNative().trimIdleExecutors() }

        override fun start(stdio: Array<ParcelFileDescriptor?>) = fromBinder {
            requireNative().start(fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        }
        override fun pause() = fromBinder { requireNative().pause() }
        override fun resume() = fromBinder { requireNative().resume() }
        override fun checkpoint(imagePath: String, leaveRunning: Boolean) = fromBinder {
            requireNative().checkpoint(imagePath, leaveRunning)
        }
        override fun restore(imagePath: String, stdio: Array<ParcelFileDescriptor?>) = fromBinder {
            requireNative().restore(imagePath, fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        }
        override fun signal(signo: Int, all: Boolean) = fromBinder {
            requireNative().signal(signo.toLong(), all)
        }
        override fun stop() = fromBinder {
            native?.stop() ?: environment.terminate()
        }
        override fun state(): SentryState = fromBinder {
            native?.let(::stateOf) ?: SentryState(ContainerInfo.STATE_CREATING, 0, 0)
        }
        override fun processes(): ParcelProtobufMessage<ProcessList> = fromBinder {
            ParcelProtobufMessage(ProcessList.parseFrom(requireNative().processes()))
        }
        override fun memoryUsage(full: Boolean): ParcelProtobufMessage<MemoryUsage> = fromBinder {
            ParcelProtobufMessage(MemoryUsage.parseFrom(requireNative().memoryUsage(full)))
        }
        override fun stats(): ParcelProtobufMessage<ContainerStats> = fromBinder {
            ParcelProtobufMessage(ContainerStats.parseFrom(requireNative().stats()))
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

        override fun profile(request: ParcelProtobufMessage<ProfileRequest>): SharedByteStream =
            fromBinder { adoptStream(requireNative().profile(request.protobuf().toByteArray())) }

        override fun metricMetadata(): SharedByteStream =
            fromBinder { adoptStream(requireNative().metricMetadata()) }

        override fun exportMetrics(prefix: String, filter: String): SharedByteStream =
            fromBinder { adoptStream(requireNative().exportMetrics(prefix, filter)) }

        override fun createTrace(request: ParcelProtobufMessage<TraceCreateRequest>) = fromBinder {
            requireNative().createTrace(request.protobuf().toByteArray())
        }

        override fun deleteTrace(name: String) = fromBinder { requireNative().deleteTrace(name) }

        override fun listTrace(): ParcelProtobufMessage<TraceSessionList> = fromBinder {
            // gomobile delivers a zero-byte Protobuf as null.
            val encoded = requireNative().listTrace() ?: ByteArray(0)
            ParcelProtobufMessage(TraceSessionList.parseFrom(encoded))
        }

        override fun traceMetadata(): SharedByteStream =
            fromBinder { adoptStream(requireNative().traceMetadata()) }

        override fun streamTrace(): SharedByteStream =
            fromBinder { adoptStream(requireNative().streamTrace()) }

        override fun cpuFeatures(): ParcelProtobufMessage<CpuFeatures> = fromBinder {
            ParcelProtobufMessage(CpuFeatures.parseFrom(requireNative().cpuFeatures()))
        }

        override fun syscallCompatibility(
            os: String,
            arch: String,
        ): ParcelProtobufMessage<SyscallCompatibility> = fromBinder {
            ParcelProtobufMessage(
                SyscallCompatibility.parseFrom(requireNative().syscallCompatibility(os, arch)),
            )
        }

        override fun setLogLevel(level: Int) = fromBinder {
            requireNative().setLogLevel(level.toLong())
        }

        override fun connectLoopbackTcp(port: Int): ParcelFileDescriptor = fromBinder {
            ParcelFileDescriptor.adoptFd(requireNative().connectLoopbackTCP(port.toLong()).toInt())
        }

        override fun addNetworkInterface(
            link: ParcelFileDescriptor,
            config: ParcelProtobufMessage<NetworkInterface>,
        ) = fromBinder {
            requireNative().addNetworkInterface(
                config.protobuf().toByteArray(),
                link.detachFd().toLong(),
            )
        }

        override fun removeNetworkInterface(name: String) = fromBinder {
            requireNative().removeNetworkInterface(name)
        }

        override fun addRoute(route: ParcelProtobufMessage<Route>) = fromBinder {
            requireNative().addRoute(route.protobuf().toByteArray())
        }

        override fun removeRoute(route: ParcelProtobufMessage<Route>) = fromBinder {
            requireNative().removeRoute(route.protobuf().toByteArray())
        }

        override fun exec(
            request: ParcelProtobufMessage<ExecRequest>,
            stdio: Array<ParcelFileDescriptor?>,
        ): IExecSession = fromBinder {
            val session = requireNative().exec(
                request.protobuf().toByteArray(),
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
