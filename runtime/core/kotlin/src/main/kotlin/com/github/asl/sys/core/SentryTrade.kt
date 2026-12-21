package com.github.asl.sys.core

import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.util.Log
import com.github.asl.binder.BinderCallbackRegistry
import com.github.asl.foundation.io.SharedReadableChannel
import com.github.asl.parcel.display.DisplayArguments
import com.github.asl.parcel.hosted.SentryArguments
import com.github.asl.parcel.hosted.SentryState
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.TradeKey
import com.github.asl.parcel.tpm.TpmArguments
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.EmployeeHost
import com.github.asl.process.Trade
import com.github.asl.process.TradeFactory
import com.github.asl.proto.hosted.ContainerStatus
import com.github.asl.proto.hosted.ExecutorPhase
import com.github.asl.proto.hosted.ExecutorUsageSnapshot
import com.github.asl.sys.core.sentry.gobind.sentry.Sentry
import com.github.asl.sys.core.sentry.gobind.sentry.StreamDescriptors
import com.github.asl.sys.core.sentry.gobind.sentry.boot
import com.google.auto.service.AutoService
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

class SentryTrade(arguments: SentryArguments, environment: EmployeeEnvironment) :
    Trade<SentryArguments, SentryControl>(arguments, environment) {
    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : TradeFactory<SentryArguments, SentryControl> {
        override val key = TradeKey("sentry")
        override val argumentsType = SentryArguments::class.java
        override val argumentsSerializer = SentryArguments.serializer()

        override fun create(arguments: SentryArguments, environment: EmployeeEnvironment) =
            SentryTrade(arguments, environment)

        override fun asClient(binder: IBinder): SentryControl = SentryControlBinder.asClient(binder)

        override fun asBinder(endpoint: SentryControl, scope: CoroutineScope): IBinder =
            SentryControlBinder.asBinder(endpoint, scope)
    }

    private val initialized = AtomicBoolean(false)
    private val closing = AtomicBoolean(false)
    private val ready = CompletableDeferred<Sentry>()
    private val children = SentryChildBindings(applicationContext, scope)
    private val executorTrade = environment.trades.get(ExecutorTrade.Factory::class.java).key
    private val exitCoordinator = ExitCoordinator(scope, { host })

    @Volatile private var host: EmployeeHost? = null

    @Volatile private var hostAdapter: SentryHostBinderAdapter? = null

    @Volatile private var native: Sentry? = null

    override val retainSelf: Boolean = true

    override val endpoint: SentryControl = SentryEndpoint(this)

    internal val tradeScope: CoroutineScope get() = scope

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
        hostAdapter?.close()
        hostAdapter = null
        exitCoordinator.clearListeners()
    }

    override suspend fun attachHost(host: EmployeeHost) {
        this.host = host
        native?.swapHost(installAdapter(host))
    }

    override suspend fun children(): List<EmployeeRef> {
        val runtime = native
        val retiring = if (runtime != null) {
            ExecutorUsageSnapshot.parseFrom(runtime.executorUsage()).executorsList
                .filter { it.phase == ExecutorPhase.RETIRING }
                .map { it.employeeId }
                .toSet()
        } else {
            emptySet()
        }
        return children.adoptable(retiring)
    }

    override suspend fun trim() {
        native?.trimIdleExecutors()
    }

    internal fun addExitListener(listener: SentryListener) {
        exitCoordinator.addListener(listener)
    }

    internal fun removeExitListener(listener: SentryListener) {
        exitCoordinator.removeListener(listener)
    }

    internal fun currentState(): SentryState = stateOf(native)

    internal fun requireNative(): Sentry =
        requireNotNull(native) { "Sentry has not been initialized" }

    internal fun adoptStream(descriptors: StreamDescriptors) = SharedReadableChannel(
        ParcelFileDescriptor.adoptFd(descriptors.memoryFD),
        ParcelFileDescriptor.adoptFd(descriptors.controlFD),
        descriptors.capacity,
        descriptors.slotBytes,
    )

    internal suspend fun bootSentry(): SentryState {
        check(initialized.compareAndSet(false, true)) { "Sentry already initialized" }
        var created: Sentry? = null
        val spawnedAuxiliaryIds = mutableListOf<EmployeeId>()
        val bossHost = checkNotNull(host) { "Sentry has no Boss host" }
        return runCatching {
            check(!closing.get()) { "Sentry is stopping" }
            ensureAuxiliaryTrades(bossHost, spawnedAuxiliaryIds)
            val runtime = boot(
                arguments.containerId,
                applicationContext.dataDir.absolutePath,
                arguments.specJson,
                arguments.rootfs.toByteArray(),
                installAdapter(bossHost),
            )
            created = runtime
            check(!closing.get()) { "Sentry stopped during initialization" }
            native = runtime
            ready.complete(runtime)
            scope.launch {
                runtime.waitDone()
                awaitExitReport(runtime)
                environment.terminate()
            }
            stateOf(runtime)
        }.onFailure { error ->
            ready.completeExceptionally(error)
            withContext(NonCancellable) {
                runCatching { created?.stop() }.onFailure {}
                for (id in spawnedAuxiliaryIds) {
                    runCatching { bossHost.stop(id) }.onFailure {}
                }
            }
        }.getOrThrow()
    }

    private suspend fun ensureAuxiliaryTrades(
        bossHost: EmployeeHost,
        spawnedAuxiliaryIds: MutableList<EmployeeId>,
    ) {
        val spec = parseSpecAnnotations(arguments.specJson)
        val displayArg = spec.displayArgument(arguments.containerId)
        if (displayArg != null) {
            val displayFactory = checkNotNull(
                environment.trades.find(DISPLAY_TRADE),
            ) { "Display trade unavailable for dev.asl.display=true" }
            val spawned = bossHost.spawn(
                EmployeeRequest(
                    displayFactory.key,
                    displayArg,
                    name = "display:${arguments.containerId}",
                ),
            )
            spawnedAuxiliaryIds += spawned.id
            children.retainAuxiliary(spawned.employee)
        }
        val tpmArg = spec.tpmArgument(arguments.containerId)
        if (tpmArg != null) {
            val tpmFactory = checkNotNull(
                environment.trades.find(TPM_TRADE),
            ) { "TPM trade unavailable for dev.asl.tpm=true" }
            val spawned = bossHost.spawn(
                EmployeeRequest(
                    tpmFactory.key,
                    tpmArg,
                    name = "tpm:${arguments.containerId}",
                ),
            )
            spawnedAuxiliaryIds += spawned.id
            children.retainAuxiliary(spawned.employee)
        }
        if (spec.audioEnabled()) {
            ensureAudioSingleton(bossHost)
        }
        if (spec.bluetoothEnabled()) {
            val bluetoothFactory = checkNotNull(
                environment.trades.find(BLUETOOTH_TRADE),
            ) { "Bluetooth trade unavailable for dev.asl.bluetooth=true" }
            bossHost.ensureSingleton(bluetoothFactory.key)
        }
        when (spec.codecMode(displayEnabled = displayArg != null)) {
            CodecMode.EXPLICIT -> {
                val codecFactory = checkNotNull(
                    environment.trades.find(CODEC_TRADE),
                ) { "Codec trade unavailable for dev.asl.codec=true" }
                bossHost.ensureSingleton(codecFactory.key)
            }

            CodecMode.AUTO -> {
                environment.trades.find(CODEC_TRADE)?.let { bossHost.ensureSingleton(it.key) }
            }

            CodecMode.DISABLED -> Unit
        }
        if (spec.cameraEnabled()) {
            val cameraFactory = checkNotNull(
                environment.trades.find(CAMERA_TRADE),
            ) { "Camera trade unavailable for dev.asl.camera=true" }
            bossHost.ensureSingleton(cameraFactory.key)
        }
    }

    internal suspend fun prepareSubcontainer(containerId: String, specJson: String) {
        val spec = parseSpecAnnotations(specJson)
        require(spec.displayArgument(containerId) == null) {
            "Subcontainers cannot enable $DISPLAY_ANNOTATION"
        }
        require(spec.tpmArgument(containerId) == null) {
            "Subcontainers cannot enable $TPM_ANNOTATION"
        }
        if (!spec.audioEnabled()) return
        val bossHost = checkNotNull(host) { "Sentry has no Boss host" }
        ensureAudioSingleton(bossHost)
    }

    private suspend fun ensureAudioSingleton(bossHost: EmployeeHost) {
        val audioFactory = checkNotNull(
            environment.trades.find(AUDIO_TRADE),
        ) { "Audio trade unavailable for dev.asl.audio=true" }
        bossHost.ensureSingleton(audioFactory.key)
    }

    private fun installAdapter(host: EmployeeHost): SentryHostBinderAdapter {
        val next = SentryHostBinderAdapter(
            applicationContext,
            host,
            children,
            executorTrade,
            ::exitedWith,
            { Log.w(TAG, "Waiting for Boss adoption") },
        )
        hostAdapter?.close()
        hostAdapter = next
        return next
    }

    private suspend fun awaitExitReport(runtime: Sentry) {
        exitCoordinator.awaitReport {
            runtime.state()
                .takeIf {
                    ContainerStatus.forNumber(it.status.toInt()) ==
                        ContainerStatus.CONTAINER_STOPPED
                }
                ?.exitCode
                ?.toInt()
        }
    }

    private fun exitedWith(code: Int) {
        exitCoordinator.reportExit(code)
    }

    internal class ExitCoordinator(
        private val scope: CoroutineScope,
        private val hostProvider: () -> EmployeeHost?,
        private val listeners: BinderCallbackRegistry<SentryListener> = BinderCallbackRegistry(),
    ) {
        private val lock = Any()
        private var exited: Int? = null
        private var reportJob: Job? = null

        fun addListener(listener: SentryListener) {
            val code = synchronized(lock) {
                exited.also { if (it == null) listeners.register(listener) }
            }
            code?.let { runCatching { listener.onExit(it) }.onFailure {} }
        }

        fun removeListener(listener: SentryListener) {
            listeners.unregister(listener)
        }

        fun clearListeners() {
            listeners.clear()
        }

        fun reportExit(code: Int): Job {
            val job = synchronized(lock) {
                reportJob ?: run {
                    exited = code
                    val currentHost = hostProvider()
                    scope.launch(start = CoroutineStart.LAZY) {
                        // Boss keeps the code for runsc state after this process dies.
                        if (currentHost != null) {
                            try {
                                currentHost.exited(code)
                            } catch (cancel: CancellationException) {
                                throw cancel
                            } catch (error: Throwable) {
                                Log.w(TAG, "Reporting exit code $code failed", error)
                            }
                        }
                        listeners.broadcast { it.onExit(code) }
                        listeners.clear()
                    }.also { reportJob = it }
                }
            }
            job.start()
            return job
        }

        suspend fun awaitReport(fallbackStoppedCode: () -> Int?) {
            val pending = synchronized(lock) { reportJob }
                ?: fallbackStoppedCode()?.let(::reportExit)
            pending?.join()
        }
    }

    private fun stateOf(runtime: Sentry?): SentryState {
        val value = runtime?.state()
            ?: return SentryState(SentryState.STATE_CREATING, 0, Process.myPid())
        val state = when (ContainerStatus.forNumber(value.status.toInt())) {
            ContainerStatus.CONTAINER_CREATED -> SentryState.STATE_CREATED

            ContainerStatus.CONTAINER_RUNNING -> SentryState.STATE_RUNNING

            ContainerStatus.CONTAINER_PAUSED -> SentryState.STATE_PAUSED

            ContainerStatus.CONTAINER_STOPPED -> SentryState.STATE_STOPPED

            ContainerStatus.CONTAINER_STATUS_UNSPECIFIED, ContainerStatus.UNRECOGNIZED, null ->
                error("Unknown container status: ${value.status}")
        }
        return SentryState(state, value.exitCode.toInt(), Process.myPid())
    }

    @Serializable
    private data class SpecAnnotations(val annotations: Map<String, String>? = null) {
        fun displayArgument(containerId: String): DisplayArguments? {
            val entries = annotations ?: return null
            val driverPath = entries[DISPLAY_VULKAN_DRIVER_ANNOTATION]
            val enabled = entries[DISPLAY_ANNOTATION] == "true"
            if (!enabled) {
                require(driverPath == null) {
                    "$DISPLAY_VULKAN_DRIVER_ANNOTATION requires $DISPLAY_ANNOTATION=true"
                }
                return null
            }
            return DisplayArguments(containerId, driverPath)
        }

        fun tpmArgument(containerId: String): TpmArguments? {
            val entries = annotations ?: return null
            val stateName = entries[TPM_NAME_ANNOTATION]
            val enabled = entries[TPM_ANNOTATION] == "true"
            if (!enabled) {
                require(stateName == null) {
                    "$TPM_NAME_ANNOTATION requires $TPM_ANNOTATION=true"
                }
                return null
            }
            return TpmArguments(containerId, stateName)
        }

        fun audioEnabled(): Boolean = when (val raw = annotations?.get(AUDIO_ANNOTATION)) {
            "true" -> true
            "false", null -> false
            else -> error("Invalid $AUDIO_ANNOTATION value: $raw")
        }

        fun bluetoothEnabled(): Boolean = annotations?.get(BLUETOOTH_ANNOTATION) == "true"

        fun codecMode(displayEnabled: Boolean): CodecMode =
            when (val raw = annotations?.get(CODEC_ANNOTATION)) {
                "true" -> CodecMode.EXPLICIT
                "false" -> CodecMode.DISABLED
                null -> if (displayEnabled) CodecMode.AUTO else CodecMode.DISABLED
                else -> error("Invalid $CODEC_ANNOTATION value: $raw")
            }

        fun cameraEnabled(): Boolean = annotations?.get(CAMERA_ANNOTATION) == "true"
    }

    private enum class CodecMode { DISABLED, AUTO, EXPLICIT }

    companion object {
        private const val TAG = "AslSentry"
        private const val DISPLAY_ANNOTATION = "dev.asl.display"
        private const val DISPLAY_VULKAN_DRIVER_ANNOTATION = "dev.asl.display.vulkan-driver"
        private const val TPM_ANNOTATION = "dev.asl.tpm"
        private const val TPM_NAME_ANNOTATION = "dev.asl.tpm.name"
        private const val AUDIO_ANNOTATION = "dev.asl.audio"
        private const val BLUETOOTH_ANNOTATION = "dev.asl.bluetooth"
        private const val CODEC_ANNOTATION = "dev.asl.codec"
        private const val CAMERA_ANNOTATION = "dev.asl.camera"
        private val DISPLAY_TRADE = TradeKey("display")
        private val TPM_TRADE = TradeKey("tpm")
        private val AUDIO_TRADE = TradeKey("audio")
        private val BLUETOOTH_TRADE = TradeKey("bluetooth")
        private val CODEC_TRADE = TradeKey("codec")
        private val CAMERA_TRADE = TradeKey("camera")
        private val specJsonFormat = Json { ignoreUnknownKeys = true }

        private fun parseSpecAnnotations(specJson: String): SpecAnnotations =
            specJsonFormat.decodeFromString(specJson)
    }
}
