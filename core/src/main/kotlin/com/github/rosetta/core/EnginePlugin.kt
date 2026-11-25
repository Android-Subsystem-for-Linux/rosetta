package com.github.rosetta.core

import android.content.Context
import android.os.Binder
import android.os.IBinder
import android.os.ParcelFileDescriptor
import com.github.rosetta.core.gobind.bind.Bind
import com.github.rosetta.core.gobind.engine.Daemon
import com.github.rosetta.core.gobind.engine.ExecSession
import com.github.rosetta.core.gobind.engine.ExecSessionListener
import com.github.rosetta.core.gobind.engine.Host
import com.github.rosetta.core.parcel.ContainerParams
import com.github.rosetta.core.parcel.Envelope
import com.github.rosetta.proto.hosted.ExecRequest
import com.github.rosetta.proto.hosted.NetworkInterface
import com.github.rosetta.proto.hosted.Rootfs
import com.github.rosetta.proto.hosted.Route
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Docker Engine in the :supervisor process. dockerd and its embedded containerd run in Go;
 * each containerd task is a Rosetta container created through [ISupervisor].
 */
@AutoService(SupervisorPlugin::class)
class EnginePlugin : SupervisorPlugin {
    override val name = "engine"

    private var daemon: Daemon? = null

    override suspend fun start(context: Context, supervisor: ISupervisor): IBinder {
        val host = ContainerHost(supervisor)
        val started = withContext(Dispatchers.IO) {
            Bind.engineStart(
                File(context.dataDir, "engine").path,
                context.dataDir.path,
                "${context.packageName}.docker",
                PLATFORMS,
                host,
            )
        }
        host.daemon = started
        daemon = started
        return Binder()
    }

    override suspend fun close() {
        withContext(Dispatchers.IO) { daemon?.stop() }
    }

    /** Runs the containers of containerd tasks; FDs from Go belong to the callee. */
    private class ContainerHost(private val supervisor: ISupervisor) : Host {
        @Volatile lateinit var daemon: Daemon

        override fun create(containerID: String, specJSON: String, rootfs: ByteArray): Long {
            val params = ContainerParams(containerID, specJSON, rootfs = Rootfs.parseFrom(rootfs))
            val container = supervisor.createContainer(params)
            container.addListener(
                object : IContainerListener.Stub() {
                    override fun onExit(code: Int) = daemon.containerExited(containerID, code)
                },
            )
            return requireNotNull(container.state().sentryPid) {
                "容器 $containerID 没有 Sentry PID"
            }.toLong()
        }

        override fun start(containerID: String, stdin: Long, stdout: Long, stderr: Long): Long {
            val stdio = longArrayOf(stdin, stdout, stderr)
                .map { ParcelFileDescriptor.adoptFd(it.toInt()) }
                .toTypedArray()
            try {
                val container = container(containerID)
                container.start(stdio)
                return container.state().sentryPid?.toLong() ?: 0
            } finally {
                // Supervisor hands the FDs to the Sentry; closing again is a no-op.
                stdio.forEach(ParcelFileDescriptor::close)
            }
        }

        override fun signal(containerID: String, signal: Int, all: Boolean) =
            container(containerID).signal(signal, all)

        override fun pause(containerID: String) = container(containerID).pause()

        override fun resume(containerID: String) = container(containerID).resume()

        override fun delete(containerID: String) = container(containerID).delete()

        override fun addNetworkInterface(containerID: String, link: Long, config: ByteArray) =
            ParcelFileDescriptor.adoptFd(link.toInt()).use {
                container(containerID).addNetworkInterface(
                    it,
                    Envelope(NetworkInterface.parseFrom(config)),
                )
            }

        override fun removeNetworkInterface(containerID: String, name: String) =
            container(containerID).removeNetworkInterface(name)

        override fun addRoute(containerID: String, route: ByteArray) =
            container(containerID).addRoute(Envelope(Route.parseFrom(route)))

        override fun removeRoute(containerID: String, route: ByteArray) =
            container(containerID).removeRoute(Envelope(Route.parseFrom(route)))

        override fun connect(containerID: String, network: String, address: String): Long =
            container(containerID).connect(network, address).detachFd().toLong()

        override fun redirect(
            containerID: String,
            network: String,
            guestAddress: String,
            hostAddress: String,
        ) = container(containerID).redirect(network, guestAddress, hostAddress)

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
                val session = container(containerID).exec(Envelope(request), stdio)
                session.addListener(
                    object : IExecSessionListener.Stub() {
                        override fun onExit(code: Int) = listener.onExit(code)
                    },
                )
                return object : ExecSession {
                    override fun signal(signal: Int) = session.signal(signal)
                }
            } finally {
                // Supervisor hands the FDs to the Sentry; closing again is a no-op.
                stdio.forEach(ParcelFileDescriptor::close)
            }
        }

        override fun processes(containerID: String): ByteArray =
            container(containerID).processes().payload.toByteArray()

        override fun stats(containerID: String): ByteArray =
            container(containerID).stats().payload.toByteArray()

        override fun containers(): String =
            supervisor.listContainers().joinToString("\n") { it.containerId }

        private fun container(containerID: String): IContainer =
            requireNotNull(supervisor.getContainer(containerID)) { "容器不存在: $containerID" }
    }

    private companion object {
        /** Sentries run arm64 programs directly and x86_64 programs through xta64. */
        const val PLATFORMS = "linux/arm64,linux/amd64"
    }
}
