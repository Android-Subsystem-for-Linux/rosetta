package com.github.rosetta.sys.core

import android.os.DeadObjectException
import android.os.IBinder
import android.os.ParcelFileDescriptor
import com.github.rosetta.proto.hosted.Rootfs
import com.github.rosetta.sys.core.gobind.engine.Daemon
import com.github.rosetta.sys.core.gobind.engine.ExecSession
import com.github.rosetta.sys.core.gobind.engine.ExecSessionListener
import com.github.rosetta.sys.core.gobind.engine.SuspendHost
import com.github.rosetta.worker.IWorkerHost
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.SpawnedWorker
import com.github.rosetta.worker.parcel.WorkerInfo
import com.github.rosetta.worker.parcel.WorkerRef
import com.github.rosetta.worker.parcel.WorkerRequest
import com.github.rosetta.worker.spawn
import com.github.rosetta.worker.stop
import java.util.Collections
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** Runs the containers of containerd tasks; FDs from Go belong to the callee. */
internal class EngineContainerHost(private val sentryRole: RoleKey) : SuspendHost {
    @Volatile lateinit var host: IWorkerHost

    @Volatile lateinit var daemon: Daemon
    private val sandboxes = ConcurrentHashMap<String, Sandbox>()
    private val containers = ConcurrentHashMap<String, Sandbox>()

    // A Sentry that dies without reporting init's exit was killed. The task keeps the first
    // exit, and a normal exit reaches the listener long before the process ends.
    private inner class Sandbox(val rootID: String, val spawned: SpawnedWorker) :
        IBinder.DeathRecipient {
        val sentry: ISentry = ISentry.Stub.asInterface(spawned.endpoint)
        val members: MutableSet<String> = Collections.newSetFromMap(ConcurrentHashMap())
        val mutex = Mutex()

        @Volatile var pid: Long = 0L
        var closed: Boolean = false

        init {
            members.add(rootID)
        }

        override fun binderDied() {
            members.toList().forEach { id ->
                daemon.containerExited(id, WorkerInfo.KILLED_EXIT_CODE)
            }
        }
    }

    fun workers(): List<WorkerRef> = sandboxes.values.map { it.spawned.worker }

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
        val arguments = SentryRole.Arguments(containerID, specJSON, Rootfs.parseFrom(rootfs))
        val spawned = host.spawn(WorkerRequest(sentryRole, arguments))
        val sandbox = Sandbox(containerID, spawned)
        var created = false
        try {
            check(sandboxes.putIfAbsent(containerID, sandbox) == null) {
                "Container $containerID already exists"
            }
            check(containers.putIfAbsent(containerID, sandbox) == null) {
                "Container $containerID already exists"
            }
            sandbox.spawned.endpoint.linkToDeath(sandbox, 0)
            sandbox.sentry.addListener(
                object : ISentryListener.Stub() {
                    override fun onExit(code: Int) = daemon.containerExited(containerID, code)
                },
            )
            val pid = sandbox.sentry.initialize().pid.toLong()
            sandbox.pid = pid
            created = true
            return pid
        } finally {
            if (!created) {
                containers.remove(containerID, sandbox)
                sandboxes.remove(containerID, sandbox)
                withContext(NonCancellable) {
                    runCatching { stop(sandbox) }.onFailure {}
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

    override suspend fun start(containerID: String, stdin: Long, stdout: Long, stderr: Long): Long {
        // Adopt transferred FDs synchronously before suspending so cancellation always closes them.
        val stdio = longArrayOf(stdin, stdout, stderr)
            .map<ParcelFileDescriptor?> { ParcelFileDescriptor.adoptFd(it.toInt()) }
            .toTypedArray()
        try {
            val sandbox = sandbox(containerID)
            if (containerID == sandbox.rootID) {
                sandbox.sentry.start(stdio)
            } else {
                sandbox.sentry.startSubcontainer(
                    containerID,
                    stdio,
                    object : ISentryListener.Stub() {
                        override fun onExit(code: Int) = daemon.containerExited(containerID, code)
                    },
                )
            }
            return sandbox.pid
        } finally {
            // Binder hands copies to the Sentry; these are this side's.
            stdio.forEach { it?.close() }
        }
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
    ): Long {
        val stdio = longArrayOf(stdin, stdout, stderr)
            .map<ParcelFileDescriptor?> { ParcelFileDescriptor.adoptFd(it.toInt()) }
            .toTypedArray()
        try {
            val sandbox = sandbox(containerID)
            sandbox.sentry.restore(imagePath, stdio)
            return sandbox.pid
        } finally {
            // Binder hands copies to the Sentry; these are this side's.
            stdio.forEach { it?.close() }
        }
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
                    sandboxes.remove(sandbox.rootID, sandbox)
                }
            }
        }
        if (lastMember) {
            stop(sandbox)
        } else if (isSub) {
            try {
                sandbox.sentry.destroySubcontainer(containerID)
            } catch (_: DeadObjectException) {
                // The Sentry process already exited; no subcontainer cleanup remains.
            }
        }
    }

    private suspend fun stop(sandbox: Sandbox) {
        // A deleted task has no exit to report. The link is gone if the Sentry already died.
        runCatching { sandbox.spawned.endpoint.unlinkToDeath(sandbox, 0) }.onFailure {}
        host.stop(sandbox.spawned.id)
    }

    override suspend fun addNetworkInterface(containerID: String, link: Long, config: ByteArray) {
        val pfd = ParcelFileDescriptor.adoptFd(link.toInt())
        pfd.use {
            sentry(containerID).addNetworkInterface(pfd, config)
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

    override suspend fun exec(
        containerID: String,
        request: ByteArray,
        stdin: Long,
        stdout: Long,
        stderr: Long,
        listener: ExecSessionListener,
    ): ExecSession {
        val stdio = longArrayOf(stdin, stdout, stderr)
            .map<ParcelFileDescriptor?> { ParcelFileDescriptor.adoptFd(it.toInt()) }
            .toTypedArray()
        try {
            val session = sentry(containerID).exec(containerID, request, stdio).asSession()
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
            stdio.forEach { it?.close() }
        }
    }

    override suspend fun processes(containerID: String): ByteArray =
        sentry(containerID).processes(containerID).payload

    override suspend fun stats(containerID: String): ByteArray =
        sentry(containerID).stats(containerID).payload

    override suspend fun statPath(containerID: String, path: String): ByteArray =
        sentry(containerID).statPath(containerID, path).payload

    override suspend fun archivePath(containerID: String, path: String, outputFD: Long): ByteArray {
        val pfd = ParcelFileDescriptor.adoptFd(outputFD.toInt())
        return pfd.use {
            sentry(containerID).archivePath(containerID, path, pfd).payload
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
            sentry(containerID).extractToDir(containerID, path, options, pfd).payload
        }
    }

    private fun sandbox(containerID: String): Sandbox =
        containers[containerID] ?: error("No container $containerID")

    private fun sentry(containerID: String): ISentry = sandbox(containerID).sentry
}
