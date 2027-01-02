package com.github.asl.sys.engine

import android.os.DeadObjectException
import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import com.github.asl.container.ContainerDriverRegistry
import com.github.asl.container.ExecSessionWatcher
import com.github.asl.container.SentryControl
import com.github.asl.container.SentryControlBinder
import com.github.asl.container.SentryListener
import com.github.asl.container.SingletonDispatcher
import com.github.asl.container.SingletonPeeker
import com.github.asl.foundation.net.AndroidNetworkTracker
import com.github.asl.foundation.net.NetworkBindSpec
import com.github.asl.foundation.net.NetworkBindingLease
import com.github.asl.parcel.hosted.SentryArguments
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.process.EmployeeHost
import com.github.asl.proto.hosted.Rootfs
import com.github.asl.sys.engine.gobind.engine.Daemon
import com.github.asl.sys.engine.gobind.engine.ExecSession
import com.github.asl.sys.engine.gobind.engine.ExecSessionListener as GobindExecSessionListener
import com.github.asl.sys.engine.gobind.engine.Host
import java.util.Collections
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONObject

/** Runs the containers of containerd tasks; FDs from Go belong to the callee. */
internal class EngineContainerHost(
    private val sentryType: EmployeeType,
    private val daemonReady: Deferred<Daemon>,
    private val scope: CoroutineScope,
) : Host {
    private val host = AtomicReference<EmployeeHost?>(null)
    private val containers = ConcurrentHashMap<String, Sandbox>()
    private val drivers = ContainerDriverRegistry.discover()
    private val networkTracker by lazy { AndroidNetworkTracker() }

    @Volatile private var closed = false
    private val singletonPeeker = SingletonPeeker { type ->
        host.get()?.peekSingleton(type)
    }
    private val singletonDispatcher = SingletonDispatcher { type, block ->
        scope.launch {
            val endpoint = try {
                host.get()?.peekSingleton(type)
            } catch (e: CancellationException) {
                throw e
            } catch (_: Throwable) {
                null
            } ?: return@launch
            try {
                block(endpoint)
            } catch (e: CancellationException) {
                throw e
            } catch (err: Throwable) {
                Log.w(TAG, "Async singleton cleanup for ${type.value} failed", err)
            }
        }
    }

    fun attachHost(host: EmployeeHost) {
        this.host.set(host)
    }

    // A Sentry that dies without reporting init's exit was killed. The task keeps the first
    // exit, and a normal exit reaches the listener long before the process ends.
    private class Sandbox(val rootID: String, val spawned: SpawnedEmployee) {
        val sentry: SentryControl = SentryControlBinder.asClient(spawned.endpoint)
        val members: MutableSet<String> = Collections.newSetFromMap(ConcurrentHashMap())
        val mutex = Mutex()
        val bindingLock = Any()

        @Volatile var deathHandle: DeathHandle? = null

        @Volatile var pid: Long = 0L

        var networkLease: NetworkBindingLease? = null
        var networkBindingJob: Job? = null
        var bindingReleased: Boolean = false
        var closed: Boolean = false

        init {
            members.add(rootID)
        }
    }

    fun employees(): List<EmployeeRef> =
        containers.values.distinctBy { it.rootID }.map { it.spawned.employee }

    override suspend fun create(
        containerID: String,
        sandboxID: String,
        pidTargetID: String,
        ipcTargetID: String,
        specJSON: String,
        rootfs: ByteArray,
    ): Long {
        if (sandboxID.isNotEmpty()) {
            return createSubcontainer(
                containerID,
                sandboxID,
                pidTargetID,
                ipcTargetID,
                specJSON,
                rootfs,
            )
        }
        val bindSpec = parseBridgeNetworkBind(specJSON)
        val arguments = SentryArguments(containerID, specJSON, Rootfs.parseFrom(rootfs))
        val spawned = requireHost().spawn(EmployeeRequest(sentryType, arguments))
        val sandbox = Sandbox(containerID, spawned)
        var created = false
        try {
            check(containers.putIfAbsent(containerID, sandbox) == null) {
                "Container $containerID already exists"
            }
            if (bindSpec != null) {
                attachBridgeNetworkBinding(sandbox, bindSpec)
            }
            sandbox.deathHandle = sandbox.spawned.endpoint.linkDeathHandle {
                notifyExited(sandbox.members.toList(), EmployeeInfo.KILLED_EXIT_CODE)
            }
            sandbox.sentry.addListener(
                object : SentryListener {
                    override fun onExit(code: Int) = notifyExited(containerID, code)
                },
            )
            val pid = sandbox.sentry.initialize().pid.toLong()
            sandbox.pid = pid
            created = true
            return pid
        } finally {
            if (!created) {
                containers.remove(containerID, sandbox)
                withContext(NonCancellable) {
                    runCatching { stop(sandbox) }.onFailure {
                        Log.w(
                            TAG,
                            "Failed to stop sandbox ${sandbox.rootID} after create failure",
                            it,
                        )
                    }
                }
            }
        }
    }

    private suspend fun createSubcontainer(
        containerID: String,
        sandboxID: String,
        pidTargetID: String,
        ipcTargetID: String,
        specJSON: String,
        rootfs: ByteArray,
    ): Long {
        val sandbox = containers[sandboxID] ?: error("No sandbox container $sandboxID")
        return sandbox.mutex.withLock {
            check(!sandbox.closed) { "Sandbox $sandboxID is closing" }
            check(!containers.containsKey(containerID)) {
                "Container $containerID already exists"
            }
            sandbox.sentry.createSubcontainer(
                containerID,
                specJSON,
                rootfs,
                pidTargetID,
                ipcTargetID,
            )
            sandbox.members.add(containerID)
            containers[containerID] = sandbox
            sandbox.pid
        }
    }

    override suspend fun start(containerID: String, stdin: Long, stdout: Long, stderr: Long): Long =
        withAdoptedStdio(stdin, stdout, stderr) { stdio ->
            val sandbox = sandbox(containerID)
            if (containerID == sandbox.rootID) {
                sandbox.sentry.start(stdio)
            } else {
                sandbox.sentry.startSubcontainer(
                    containerID,
                    stdio,
                    object : SentryListener {
                        override fun onExit(code: Int) = notifyExited(containerID, code)
                    },
                )
            }
            sandbox.pid
        }

    override fun signal(containerID: String, signal: Int, all: Boolean) =
        sentry(containerID).signal(containerID, signal, all)

    override fun signalForeground(containerID: String, signal: Int) =
        sentry(containerID).signalForeground(containerID, signal)

    override suspend fun pause(containerID: String) {
        sentry(containerID).pause()
    }

    override suspend fun resume(containerID: String) {
        sentry(containerID).resume()
    }

    override suspend fun checkpoint(
        containerID: String,
        imagePath: String,
        leaveRunning: Boolean,
    ) {
        sentry(containerID).checkpoint(imagePath, leaveRunning)
    }

    override suspend fun restore(
        containerID: String,
        imagePath: String,
        stdin: Long,
        stdout: Long,
        stderr: Long,
    ): Long = withAdoptedStdio(stdin, stdout, stderr) { stdio ->
        val sandbox = sandbox(containerID)
        sandbox.sentry.restore(imagePath, stdio)
        sandbox.pid
    }

    override suspend fun writeCgroupControl(
        containerID: String,
        controller: String,
        groupPath: String,
        name: String,
        value: String,
    ) {
        sentry(containerID).writeCgroupControl(controller, groupPath, name, value)
    }

    override suspend fun delete(containerID: String) {
        val sandbox = containers[containerID] ?: error("No container $containerID")
        val isSub = containerID != sandbox.rootID
        val lastMember = sandbox.mutex.withLock {
            containers.remove(containerID, sandbox)
            sandbox.members.remove(containerID)
            sandbox.members.isEmpty().also { empty ->
                if (empty) {
                    sandbox.closed = true
                }
            }
        }
        if (lastMember) {
            drivers.onContainerStopped(sandbox.rootID, singletonPeeker)
            stop(sandbox)
        } else if (isSub) {
            try {
                sandbox.sentry.destroySubcontainer(containerID)
            } catch (_: DeadObjectException) {
                // The Sentry process already exited; no subcontainer cleanup remains.
            }
        }
    }

    override fun destroyContainer(containerID: String) {
        drivers.onContainerRemoved(containerID, singletonDispatcher)
    }

    fun close() {
        closed = true
        containers.values.distinctBy { it.rootID }.forEach(::releaseNetworkBinding)
    }

    private suspend fun stop(sandbox: Sandbox) {
        releaseNetworkBinding(sandbox)
        // A deleted task has no exit to report. The link is gone if the Sentry already died.
        sandbox.deathHandle?.close()
        requireHost().stop(sandbox.spawned.id)
    }

    private suspend fun attachBridgeNetworkBinding(sandbox: Sandbox, spec: NetworkBindSpec) {
        if (closed) throw CancellationException("EngineContainerHost is closing")
        val lease = networkTracker.acquire(spec)
        val aborted = synchronized(sandbox.bindingLock) {
            if (closed || sandbox.bindingReleased) {
                true
            } else {
                sandbox.networkLease = lease
                false
            }
        }
        if (aborted) {
            lease.close()
            throw CancellationException("EngineContainerHost is closing")
        }
        lease.awaitInitial()
        val daemon = daemonReady.await()
        val job = synchronized(sandbox.bindingLock) {
            if (closed || sandbox.bindingReleased) {
                null
            } else {
                daemon.setContainerNetworkBinding(sandbox.rootID, true, lease.state.value.handle)
                scope.launch {
                    lease.state.collect { state ->
                        synchronized(sandbox.bindingLock) {
                            if (!closed && !sandbox.bindingReleased) {
                                daemon.setContainerNetworkBinding(
                                    sandbox.rootID,
                                    true,
                                    state.handle,
                                )
                            }
                        }
                    }
                }.also { sandbox.networkBindingJob = it }
            }
        }
        if (job == null) {
            releaseNetworkBinding(sandbox)
            throw CancellationException("EngineContainerHost is closing")
        }
    }

    private fun releaseNetworkBinding(sandbox: Sandbox) {
        val (job, lease) = synchronized(sandbox.bindingLock) {
            sandbox.bindingReleased = true
            val currentJob = sandbox.networkBindingJob
            sandbox.networkBindingJob = null
            val currentLease = sandbox.networkLease
            sandbox.networkLease = null
            val daemon = if (currentLease != null) readyDaemonOrNull() else null
            if (daemon != null) {
                runCatching {
                    daemon.setContainerNetworkBinding(sandbox.rootID, false, 0L)
                }.onFailure {
                    Log.w(TAG, "Failed to clear network binding for ${sandbox.rootID}", it)
                }
            }
            currentJob to currentLease
        }
        job?.cancel()
        lease?.close()
    }

    private fun parseBridgeNetworkBind(specJSON: String): NetworkBindSpec? {
        val annotations = JSONObject(specJSON).optJSONObject("annotations") ?: return null
        if (!annotations.has(NetworkBindSpec.ANNOTATION_KEY)) return null
        val spec = NetworkBindSpec.parse(annotations.getString(NetworkBindSpec.ANNOTATION_KEY))
        val networkMode = annotations.optString(NETWORK_ANNOTATION, "sandbox")
        // host / sandbox 模式由 SentryService 自身绑定，Engine 仅接管 none（Docker 网桥）。
        return spec.takeIf { networkMode == "none" }
    }

    override suspend fun addNetworkInterface(
        containerID: String,
        ringMemFD: Long,
        txEventFD: Long,
        rxEventFD: Long,
        config: ByteArray,
    ) {
        // Adopt all transferred FDs synchronously before suspending so cancellation always closes them.
        val mem = ParcelFileDescriptor.adoptFd(ringMemFD.toInt())
        val tx = ParcelFileDescriptor.adoptFd(txEventFD.toInt())
        val rx = ParcelFileDescriptor.adoptFd(rxEventFD.toInt())
        try {
            sentry(containerID).addNetworkInterface(mem, tx, rx, config)
        } finally {
            runCatching { mem.close() }.onFailure {}
            runCatching { tx.close() }.onFailure {}
            runCatching { rx.close() }.onFailure {}
        }
    }

    override suspend fun removeNetworkInterface(containerID: String, name: String) {
        sentry(containerID).removeNetworkInterface(name)
    }

    override suspend fun addRoute(containerID: String, route: ByteArray) {
        sentry(containerID).addRoute(route)
    }

    override suspend fun removeRoute(containerID: String, route: ByteArray) {
        sentry(containerID).removeRoute(route)
    }

    override suspend fun connect(containerID: String, network: String, address: String): Long =
        sentry(containerID).connect(network, address).detachFd().toLong()

    override suspend fun redirect(
        containerID: String,
        network: String,
        guestAddress: String,
        hostAddress: String,
    ) {
        sentry(containerID).redirect(network, guestAddress, hostAddress)
    }

    override suspend fun unredirect(containerID: String, network: String, guestAddress: String) {
        sentry(containerID).unredirect(network, guestAddress)
    }

    override suspend fun exec(
        containerID: String,
        request: ByteArray,
        stdin: Long,
        stdout: Long,
        stderr: Long,
        listener: GobindExecSessionListener,
    ): ExecSession = withAdoptedStdio(stdin, stdout, stderr) { stdio ->
        val session = sentry(containerID).exec(containerID, request, stdio)
        ExecSessionWatcher.watch(session, listener::onExit)
        object : ExecSession {
            override fun signal(signal: Int) = session.signal(signal)

            override fun signalForeground(signal: Int) = session.signalForeground(signal)
        }
    }

    override suspend fun processes(containerID: String): ByteArray =
        sentry(containerID).processes(containerID)

    override suspend fun stats(containerID: String): ByteArray =
        sentry(containerID).stats(containerID)

    override suspend fun statPath(containerID: String, path: String): ByteArray =
        sentry(containerID).statPath(containerID, path)

    override suspend fun readPath(containerID: String, path: String, maxBytes: Long): ByteArray =
        sentry(containerID).readPath(containerID, path, maxBytes)

    override suspend fun archivePath(containerID: String, path: String, outputFD: Long): ByteArray {
        val pfd = ParcelFileDescriptor.adoptFd(outputFD.toInt())
        return pfd.use {
            sentry(containerID).archivePath(containerID, path, pfd)
        }
    }

    override suspend fun extractToDir(
        containerID: String,
        path: String,
        options: ByteArray,
        inputFD: Long,
    ): ByteArray {
        val pfd = ParcelFileDescriptor.adoptFd(inputFD.toInt())
        return pfd.use {
            sentry(containerID).extractToDir(containerID, path, options, pfd)
        }
    }

    private fun sandbox(containerID: String): Sandbox =
        containers[containerID] ?: error("No container $containerID")

    private inline fun <T> withAdoptedStdio(
        stdin: Long,
        stdout: Long,
        stderr: Long,
        block: (Array<ParcelFileDescriptor?>) -> T,
    ): T {
        // Adopt transferred FDs synchronously before suspending so cancellation always closes them.
        val stdio = arrayOf<ParcelFileDescriptor?>(
            ParcelFileDescriptor.adoptFd(stdin.toInt()),
            ParcelFileDescriptor.adoptFd(stdout.toInt()),
            ParcelFileDescriptor.adoptFd(stderr.toInt()),
        )
        return try {
            block(stdio)
        } finally {
            // Binder hands copies to the Sentry; these are this side's.
            stdio.forEach { it?.close() }
        }
    }

    private fun requireHost(): EmployeeHost =
        checkNotNull(host.get()) { "Engine has no Supervisor host" }

    private fun notifyExited(containerID: String, code: Int) =
        notifyExited(listOf(containerID), code)

    @OptIn(ExperimentalCoroutinesApi::class)
    private fun readyDaemonOrNull(): Daemon? = if (
        daemonReady.isCompleted &&
        !daemonReady.isCancelled &&
        daemonReady.getCompletionExceptionOrNull() == null
    ) {
        daemonReady.getCompleted()
    } else {
        null
    }

    internal fun notifyExited(ids: List<String>, code: Int) {
        if (ids.isEmpty()) return
        if (daemonReady.isCompleted) {
            val daemon = readyDaemonOrNull() ?: return
            ids.forEach { daemon.containerExited(it, code) }
            return
        }
        scope.launch {
            val daemon = try {
                daemonReady.await()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Throwable) {
                return@launch
            }
            ids.forEach { daemon.containerExited(it, code) }
        }
    }

    private fun sentry(containerID: String): SentryControl = sandbox(containerID).sentry

    private companion object {
        const val TAG = "EngineContainerHost"
        const val NETWORK_ANNOTATION = "dev.gvisor.flag.network"
    }
}
