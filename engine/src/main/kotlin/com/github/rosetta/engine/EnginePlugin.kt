package com.github.rosetta.engine

import android.content.Context
import android.os.Binder
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.gobind.engine.Daemon
import com.github.rosetta.gobind.engine.Engine
import com.github.rosetta.gobind.engine.Host
import com.github.rosetta.gobind.engine.Logger
import com.github.rosetta.proto.hosted.Rootfs
import com.github.rosetta.workers.IContainer
import com.github.rosetta.workers.IContainerListener
import com.github.rosetta.workers.ISupervisor
import com.github.rosetta.workers.SupervisorPlugin
import com.github.rosetta.workers.parcel.ContainerParams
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
            Engine.start(
                File(context.filesDir, "engine").path,
                context.dataDir.path,
                "${context.packageName}.docker",
                PLATFORMS,
                host,
                DaemonLog,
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

        override fun create(containerID: String, specJSON: String, rootfs: ByteArray) {
            val params = ContainerParams(containerID, specJSON, rootfs = Rootfs.parseFrom(rootfs))
            supervisor.createContainer(params).addListener(
                object : IContainerListener.Stub() {
                    override fun onExit(code: Int) = daemon.containerExited(containerID, code)
                },
            )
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

        private fun container(containerID: String): IContainer =
            requireNotNull(supervisor.getContainer(containerID)) { "容器不存在: $containerID" }
    }

    private object DaemonLog : Logger {
        override fun log(priority: Int, entry: String) {
            Log.println(priority, "dockerd", entry)
        }
    }

    private companion object {
        /** Sentries run arm64 programs directly and x86_64 programs through xta64. */
        const val PLATFORMS = "linux/arm64,linux/amd64"
    }
}
