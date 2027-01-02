package com.github.asl.sys.sentry

import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.util.Log
import com.github.asl.binder.BinderCallbackRegistry
import com.github.asl.container.ContainerAnnotations
import com.github.asl.container.ContainerDriver
import com.github.asl.container.ContainerDriverRegistry
import com.github.asl.container.HostFontImageRegistry
import com.github.asl.container.SentryControlBinder
import com.github.asl.container.SentryListener
import com.github.asl.foundation.io.AssetSlices
import com.github.asl.foundation.io.SharedReadableChannel
import com.github.asl.foundation.net.AndroidNetworkTracker
import com.github.asl.foundation.net.NetworkBindSpec
import com.github.asl.foundation.net.NetworkBindingLease
import com.github.asl.foundation.os.AndroidCaCertStore
import com.github.asl.parcel.hosted.SentryArguments
import com.github.asl.parcel.hosted.SentryState
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.process.EmployeeFactory
import com.github.asl.process.EmployeeHost
import com.github.asl.process.EmployeeService
import com.github.asl.proto.hosted.ContainerStatus
import com.github.asl.proto.hosted.ExecutorPhase
import com.github.asl.proto.hosted.ExecutorUsageSnapshot
import com.github.asl.sys.sentry.gobind.sentry.Sentry
import com.github.asl.sys.sentry.gobind.sentry.StreamDescriptors
import com.github.asl.sys.sentry.gobind.sentry.boot
import com.github.asl.sys.sentry.power.PowerSupplySession
import com.github.asl.sys.sentry.usb.UsbHostSession
import com.google.auto.service.AutoService
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

class SentryService : EmployeeService<SentryArguments>() {
    @AutoService(EmployeeFactory::class)
    class Factory :
        EmployeeFactory<SentryArguments>(
            type = TYPE,
            argumentsType = SentryArguments::class.java,
            argumentsSerializer = SentryArguments.serializer(),
            serviceFactory = ::SentryService,
        )

    private val initialized = AtomicBoolean(false)
    private val closing = AtomicBoolean(false)
    private val ready = CompletableDeferred<Sentry>()
    private val children by lazy { SentryChildBindings(applicationContext, scope) }
    private val assetPool = AssetSlices.Pool()
    private val drivers by lazy { ContainerDriverRegistry.discover() }
    private val fontImages by lazy { HostFontImageRegistry.discover() }
    private val executorType by lazy { factories.get(EXECUTOR_TYPE).type }
    private val listeners = BinderCallbackRegistry<SentryListener>()
    private val networkTracker by lazy { AndroidNetworkTracker() }
    private val caCertStore by lazy { AndroidCaCertStore() }
    private val caCertsMutex = Mutex()
    private val caCertsLock = Any()
    private var caCertsSession: AndroidCaCertStore.Session? = null
    private var caCertsClosed = false
    private val usbSessionLock = Any()
    private var usbSession: UsbHostSession? = null
    private var usbSessionClosed = false
    private val powerSupplyLock = Any()
    private var powerSupplySession: PowerSupplySession? = null
    private var powerSupplyClosed = false
    private val exitLock = Any()
    private var exited: Int? = null
    private var exitReportJob: Job? = null
    private val subcontainerDrivers by lazy {
        SubcontainerDriverTracker(drivers, factories, children)
    }
    private val hostAdapter = AtomicReference<SentryHostBinderAdapter?>(null)

    @Volatile private var host: EmployeeHost? = null

    @Volatile private var native: Sentry? = null

    @Volatile private var networkLease: NetworkBindingLease? = null

    @Volatile private var networkBindingJob: Job? = null

    override val retainSelf: Boolean = true
    override val enableDumpable: Boolean = true

    internal val serviceScope: CoroutineScope get() = scope

    override fun createEndpointBinder(): IBinder =
        SentryControlBinder.asBinder(SentryEndpoint(this), scope)

    override suspend fun onClose() {
        closing.set(true)
        synchronized(usbSessionLock) { usbSession }?.beginShutdown()
        try {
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
        } finally {
            withContext(NonCancellable) {
                subcontainerDrivers.drainAll()
                releaseUsbSession()
            }
            releasePowerSupplySession()
            releaseCaCertsSession()
            releaseNetworkBinding()
            hostAdapter.getAndSet(null)?.close()
            assetPool.close()
            listeners.clear()
        }
    }

    override suspend fun onHostAttached(host: EmployeeHost) {
        this.host = host
        native?.swapHost(installAdapter(host))
    }

    override suspend fun collectChildren(): List<EmployeeRef> {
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

    override suspend fun onTrim() {
        native?.trimIdleExecutors()
    }

    internal fun addExitListener(listener: SentryListener) {
        val code = synchronized(exitLock) {
            exited.also { if (it == null) listeners.register(listener) }
        }
        code?.let { runCatching { listener.onExit(it) }.onFailure {} }
    }

    internal fun removeExitListener(listener: SentryListener) {
        listeners.unregister(listener)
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
        val readySingletons = mutableListOf<ContainerDriver>()
        val supervisorHost = checkNotNull(host) { "Sentry has no Supervisor host" }
        return runCatching {
            check(!closing.get()) { "Sentry is stopping" }
            val annotations = parseSpecAnnotations(arguments.specJson).annotations.orEmpty()
            val caCertsEnabled = parseCaCertsEnabled(annotations)
            val usbEnabled = parseUsbEnabled(annotations)
            ensureAuxiliaryEmployees(
                annotations,
                supervisorHost,
                spawnedAuxiliaryIds,
                readySingletons,
            )
            val lease = acquireNetworkBinding(annotations)
            lease?.awaitInitial()
            check(!closing.get()) { "Sentry stopped while awaiting bound network" }
            val caSession = if (caCertsEnabled) {
                openCaCertsSessionForBoot()
            } else {
                null
            }
            val activeUsbSession = if (usbEnabled) {
                openUsbSessionForBoot()
            } else {
                null
            }
            val activePowerSession = openPowerSupplySessionForBoot()
            val runtime = boot(
                arguments.containerId,
                applicationContext.dataDir.absolutePath,
                arguments.specJson,
                arguments.rootfs.toByteArray(),
                fontImages.encodeJson(),
                caSession?.initialPem ?: ByteArray(0),
                activeUsbSession?.initialDevices.orEmpty(),
                activePowerSession.initialSnapshot,
                installAdapter(supervisorHost),
            )
            created = runtime
            check(!closing.get()) { "Sentry stopped during initialization" }
            if (lease != null) {
                runtime.setNetworkBinding(true, lease.state.value.handle)
                networkBindingJob = scope.launch {
                    lease.state.collect { state ->
                        runtime.setNetworkBinding(true, state.handle)
                    }
                }
            }
            native = runtime
            ready.complete(runtime)
            caSession?.startObserving(scope) { pem ->
                runtime.updateCACerts(pem)
            }
            activeUsbSession?.startObserving(
                scope = scope,
                onAttached = runtime::usbDeviceAttached,
                onDetached = runtime::usbDeviceDetached,
            )
            activePowerSession.startObserving(scope) { snap ->
                runtime.updatePowerSupply(snap)
            }
            scope.launch {
                runtime.waitDone()
                releasePowerSupplySession()
                releaseUsbSession()
                releaseCaCertsSession()
                releaseNetworkBinding()
                val pending = synchronized(exitLock) { exitReportJob }
                    ?: runtime.state()
                        .takeIf {
                            ContainerStatus.forNumber(it.status.toInt()) ==
                                ContainerStatus.CONTAINER_STOPPED &&
                                it.exitCode >= 0L
                        }
                        ?.exitCode
                        ?.toInt()
                        ?.let(::reportExit)
                pending?.join()
                terminate()
            }
            stateOf(runtime)
        }.onFailure { error ->
            ready.completeExceptionally(error)
            withContext(NonCancellable) {
                releasePowerSupplySession()
                releaseUsbSession()
                releaseCaCertsSession()
                releaseNetworkBinding()
                try {
                    created?.stop()
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Throwable) {
                }
                subcontainerDrivers.rollbackDrivers(
                    containerId = arguments.containerId,
                    supervisorHost = supervisorHost,
                    spawnedAuxiliaryIds = spawnedAuxiliaryIds,
                    readySingletons = readySingletons,
                )
            }
        }.getOrThrow()
    }

    private suspend fun ensureAuxiliaryEmployees(
        annotations: Map<String, String>,
        supervisorHost: EmployeeHost,
        spawnedAuxiliaryIds: MutableList<EmployeeId>,
        readySingletons: MutableList<ContainerDriver>,
    ) {
        subcontainerDrivers.executePlans(
            containerId = arguments.containerId,
            plans = drivers.planAll(arguments.containerId, annotations, isSubcontainer = false),
            supervisorHost = supervisorHost,
            spawnedAuxiliaryIds = spawnedAuxiliaryIds,
            readySingletons = readySingletons,
        )
    }

    private fun acquireNetworkBinding(annotations: Map<String, String>): NetworkBindingLease? {
        val raw = annotations[NetworkBindSpec.ANNOTATION_KEY] ?: return null
        val spec = NetworkBindSpec.parse(raw)
        val mode = annotations[NETWORK_ANNOTATION] ?: "sandbox"
        if (mode != "sandbox" && mode != "host") return null
        return networkTracker.acquire(spec).also { networkLease = it }
    }

    private fun releaseNetworkBinding() {
        networkBindingJob?.cancel()
        networkBindingJob = null
        val lease = networkLease ?: return
        networkLease = null
        lease.close()
    }

    private suspend fun openCaCertsSessionForBoot(): AndroidCaCertStore.Session =
        installCaCertsSession(caCertStore.open())

    private suspend fun ensureCaCertsSessionForSubcontainer() {
        caCertsMutex.withLock {
            val alreadyOpen = synchronized(caCertsLock) {
                check(!caCertsClosed && !closing.get()) { "Sentry is stopping" }
                caCertsSession != null
            }
            if (alreadyOpen) return
            val runtime = requireNative()
            val session = caCertStore.open()
            try {
                runtime.updateCACerts(session.initialPem)
            } catch (error: Throwable) {
                session.close()
                throw error
            }
            installCaCertsSession(session).startObserving(scope) { pem ->
                runtime.updateCACerts(pem)
            }
        }
    }

    private fun installCaCertsSession(
        session: AndroidCaCertStore.Session,
    ): AndroidCaCertStore.Session {
        val installed = synchronized(caCertsLock) {
            if (caCertsClosed || closing.get()) {
                false
            } else {
                caCertsSession = session
                true
            }
        }
        if (!installed) {
            session.close()
            error("Sentry stopped while initializing CA certificate store")
        }
        return session
    }

    private fun releaseCaCertsSession() {
        val session = synchronized(caCertsLock) {
            caCertsClosed = true
            caCertsSession.also { caCertsSession = null }
        }
        session?.close()
    }

    private suspend fun openUsbSessionForBoot(): UsbHostSession {
        val session = UsbHostSession.open(
            context = applicationContext,
            parentScope = scope,
            acquireForegroundService = ::acquireForegroundService,
        )
        val installed = synchronized(usbSessionLock) {
            if (usbSessionClosed || closing.get()) {
                false
            } else {
                usbSession = session
                true
            }
        }
        if (!installed) {
            session.close()
            error("Sentry stopped while initializing USB host session")
        }
        return session
    }

    private suspend fun releaseUsbSession() {
        val session = synchronized(usbSessionLock) {
            usbSessionClosed = true
            usbSession.also { usbSession = null }
        }
        session?.close()
    }

    private suspend fun openPowerSupplySessionForBoot(): PowerSupplySession {
        val session = PowerSupplySession.open(applicationContext)
        val installed = synchronized(powerSupplyLock) {
            if (powerSupplyClosed || closing.get()) {
                false
            } else {
                powerSupplySession = session
                true
            }
        }
        if (!installed) {
            session.close()
            error("Sentry stopped while initializing power supply session")
        }
        return session
    }

    private fun releasePowerSupplySession() {
        val session = synchronized(powerSupplyLock) {
            powerSupplyClosed = true
            powerSupplySession.also { powerSupplySession = null }
        }
        session?.close()
    }

    internal suspend fun prepareSubcontainer(
        containerId: String,
        specJson: String,
    ): SubcontainerDriverTracker.Prepared {
        val annotations = parseSpecAnnotations(specJson).annotations.orEmpty()
        val caCertsEnabled = parseCaCertsEnabled(annotations)
        require(!parseUsbEnabled(annotations)) {
            "共享网络子容器不支持单独设置 ${ContainerAnnotations.USB}"
        }
        require(NetworkBindSpec.ANNOTATION_KEY !in annotations) {
            "共享网络子容器不支持单独设置 ${NetworkBindSpec.ANNOTATION_KEY}"
        }
        if (caCertsEnabled) {
            ensureCaCertsSessionForSubcontainer()
        }
        return subcontainerDrivers.prepare(containerId, annotations, host)
    }

    internal fun commitSubcontainer(
        containerId: String,
        prepared: SubcontainerDriverTracker.Prepared,
    ) {
        subcontainerDrivers.commit(containerId, prepared)
    }

    internal suspend fun rollbackSubcontainer(
        containerId: String,
        prepared: SubcontainerDriverTracker.Prepared,
    ) {
        subcontainerDrivers.rollback(containerId, prepared)
    }

    internal suspend fun releaseSubcontainer(containerId: String) {
        subcontainerDrivers.release(containerId)
    }

    private fun installAdapter(host: EmployeeHost): SentryHostBinderAdapter {
        val next = SentryHostBinderAdapter(
            context = applicationContext,
            assetPool = assetPool,
            host = host,
            children = children,
            executorType = executorType,
            usbSessionProvider = { synchronized(usbSessionLock) { usbSession } },
            onExit = ::exitedWith,
            onSupervisorLost = { Log.w(TAG, "Waiting for Supervisor adoption") },
        )
        hostAdapter.getAndSet(next)?.close()
        return next
    }

    private fun exitedWith(code: Int) {
        reportExit(code)
    }

    private fun reportExit(code: Int): Job {
        val job = synchronized(exitLock) {
            exitReportJob ?: run {
                exited = code
                val currentHost = host
                scope.launch(start = CoroutineStart.LAZY) {
                    // Supervisor keeps the code for runsc state after this process dies.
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
                }.also { exitReportJob = it }
            }
        }
        job.start()
        return job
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
    private data class SpecAnnotations(val annotations: Map<String, String>? = null)

    companion object {
        val TYPE = EmployeeType("sentry")
        private val EXECUTOR_TYPE = EmployeeType("executor")
        private const val TAG = "AslSentry"
        private const val NETWORK_ANNOTATION = "dev.gvisor.flag.network"
        private val specJsonFormat = Json { ignoreUnknownKeys = true }

        private fun parseSpecAnnotations(specJson: String): SpecAnnotations =
            specJsonFormat.decodeFromString(specJson)

        private fun parseCaCertsEnabled(annotations: Map<String, String>): Boolean =
            parseBoolAnnotation(annotations, ContainerAnnotations.CA_CERTS)

        private fun parseUsbEnabled(annotations: Map<String, String>): Boolean =
            parseBoolAnnotation(annotations, ContainerAnnotations.USB)

        private fun parseBoolAnnotation(annotations: Map<String, String>, key: String): Boolean =
            when (val raw = annotations[key]) {
                null, "false" -> false

                "true" -> true

                else -> throw IllegalArgumentException(
                    "Invalid $key annotation value: $raw",
                )
            }
    }
}
