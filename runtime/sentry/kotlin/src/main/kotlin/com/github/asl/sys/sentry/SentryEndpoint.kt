package com.github.asl.sys.sentry

import android.os.ParcelFileDescriptor
import com.github.asl.container.ExecSessionControl
import com.github.asl.container.ExecSessionListener
import com.github.asl.container.SentryControl
import com.github.asl.container.SentryListener
import com.github.asl.foundation.io.SharedReadableChannel
import com.github.asl.parcel.hosted.SentryState
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

/** [SentryControl] surface for [SentryRole], delegating lifecycle ownership back to it. */
internal class SentryEndpoint(private val role: SentryRole) : SentryControl {
    override suspend fun initialize(): SentryState = role.bootSentry()

    override fun addListener(listener: SentryListener) = role.addExitListener(listener)

    override fun removeListener(listener: SentryListener) = role.removeExitListener(listener)

    override suspend fun start(stdio: Array<ParcelFileDescriptor?>) = withStdio(stdio) {
        role.requireNative().start(fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
    }

    override suspend fun createSubcontainer(
        containerId: String,
        specJson: String,
        rootfs: ByteArray,
        pidTargetId: String,
        ipcTargetId: String,
    ) {
        role.prepareSubcontainer(containerId, specJson)
        role.requireNative().createSubcontainer(
            containerId,
            specJson,
            rootfs,
            pidTargetId,
            ipcTargetId,
        )
    }

    override suspend fun startSubcontainer(
        containerId: String,
        stdio: Array<ParcelFileDescriptor?>,
        listener: SentryListener?,
    ) = withStdio(stdio) {
        val runtime = role.requireNative()
        runtime.startSubcontainer(
            containerId,
            fdOf(stdio, 0),
            fdOf(stdio, 1),
            fdOf(stdio, 2),
        )
        if (listener != null) {
            role.roleScope.launch {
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

    override suspend fun destroySubcontainer(containerId: String) {
        role.requireNative().destroySubcontainer(containerId)
    }

    override suspend fun pause() {
        role.requireNative().pause()
    }

    override suspend fun resume() {
        role.requireNative().resume()
    }

    override suspend fun checkpoint(imagePath: String, leaveRunning: Boolean) {
        role.requireNative().checkpoint(imagePath, leaveRunning)
    }

    override suspend fun restore(imagePath: String, stdio: Array<ParcelFileDescriptor?>) =
        withStdio(stdio) {
            role.requireNative().restore(imagePath, fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        }

    override fun signal(containerId: String, signo: Int, all: Boolean) {
        role.requireNative().signal(containerId, signo.toLong(), all)
    }

    override fun signalForeground(containerId: String, signo: Int) {
        role.requireNative().signalForeground(containerId, signo.toLong())
    }

    override fun state(): SentryState = role.currentState()

    override fun executorUsage(): ByteArray = role.requireNative().executorUsage()

    override suspend fun processes(containerId: String): ByteArray =
        role.requireNative().processes(containerId)

    override suspend fun memoryUsage(full: Boolean): ByteArray =
        role.requireNative().memoryUsage(full)

    override suspend fun stats(containerId: String): ByteArray =
        role.requireNative().stats(containerId)

    override suspend fun readCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
    ): String = role.requireNative().readCgroupControl(controller, groupPath, name)

    override suspend fun writeCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
        value: String,
    ) {
        role.requireNative().writeCgroupControl(controller, groupPath, name, value)
    }

    override suspend fun updatePidsLimit(limit: Long) {
        role.requireNative().updatePidsLimit(limit)
    }

    override fun readFile(path: String, offset: Long, size: Long): SharedReadableChannel =
        role.adoptStream(role.requireNative().readFile(path, offset, size))

    override fun dumpStacks(): SharedReadableChannel =
        role.adoptStream(role.requireNative().dumpStacks())

    override fun profile(request: ByteArray): SharedReadableChannel =
        role.adoptStream(role.requireNative().profile(request))

    override fun metricMetadata(): SharedReadableChannel =
        role.adoptStream(role.requireNative().metricMetadata())

    override fun exportMetrics(prefix: String, filter: String): SharedReadableChannel =
        role.adoptStream(role.requireNative().exportMetrics(prefix, filter))

    override fun createTrace(request: ByteArray) {
        role.requireNative().createTrace(request)
    }

    override fun deleteTrace(name: String) {
        role.requireNative().deleteTrace(name)
    }

    override fun listTrace(): ByteArray = role.requireNative().listTrace()

    override fun traceMetadata(): SharedReadableChannel =
        role.adoptStream(role.requireNative().traceMetadata())

    override fun streamTrace(): SharedReadableChannel =
        role.adoptStream(role.requireNative().streamTrace())

    override fun cpuFeatures(): ByteArray = role.requireNative().cpuFeatures()

    override fun syscallCompatibility(os: String, arch: String): ByteArray =
        role.requireNative().syscallCompatibility(os, arch)

    override fun setLogLevel(level: Int) {
        role.requireNative().setLogLevel(level.toLong())
    }

    override suspend fun statPath(containerId: String, path: String): ByteArray =
        role.requireNative().statPath(containerId, path)

    override suspend fun archivePath(
        containerId: String,
        path: String,
        output: ParcelFileDescriptor,
    ): ByteArray = output.use { pfd ->
        role.requireNative().archivePath(containerId, path, pfd.detachFd().toLong())
    }

    override suspend fun extractToDir(
        containerId: String,
        path: String,
        options: ByteArray,
        input: ParcelFileDescriptor,
    ): ByteArray = input.use { pfd ->
        role.requireNative().extractToDir(
            containerId,
            path,
            options,
            pfd.detachFd().toLong(),
        )
    }

    override suspend fun connect(network: String, address: String): ParcelFileDescriptor =
        ParcelFileDescriptor.adoptFd(role.requireNative().connect(network, address).toInt())

    override suspend fun redirect(network: String, guestAddress: String, hostAddress: String) {
        role.requireNative().redirect(network, guestAddress, hostAddress)
    }

    override suspend fun addNetworkInterface(
        ringMemFd: ParcelFileDescriptor,
        txEventFd: ParcelFileDescriptor,
        rxEventFd: ParcelFileDescriptor,
        config: ByteArray,
    ) {
        var mem = -1
        var tx = -1
        var rx = -1
        var transferred = false
        try {
            val native = role.requireNative()
            mem = ringMemFd.detachFd()
            tx = txEventFd.detachFd()
            rx = rxEventFd.detachFd()
            transferred = true
            native.addNetworkInterface(config, mem.toLong(), tx.toLong(), rx.toLong())
        } finally {
            if (!transferred) {
                if (mem >= 0) runCatching { ParcelFileDescriptor.adoptFd(mem).close() }.onFailure {}
                if (tx >= 0) runCatching { ParcelFileDescriptor.adoptFd(tx).close() }.onFailure {}
                if (rx >= 0) runCatching { ParcelFileDescriptor.adoptFd(rx).close() }.onFailure {}
            }
            runCatching { ringMemFd.close() }.onFailure {}
            runCatching { txEventFd.close() }.onFailure {}
            runCatching { rxEventFd.close() }.onFailure {}
        }
    }

    override suspend fun removeNetworkInterface(name: String) {
        role.requireNative().removeNetworkInterface(name)
    }

    override suspend fun addRoute(route: ByteArray) {
        role.requireNative().addRoute(route)
    }

    override suspend fun removeRoute(route: ByteArray) {
        role.requireNative().removeRoute(route)
    }

    override suspend fun exec(
        containerId: String,
        request: ByteArray,
        stdio: Array<ParcelFileDescriptor?>,
    ): ExecSessionControl = withStdio(stdio) {
        val session = role.requireNative().exec(
            containerId,
            request,
            fdOf(stdio, 0),
            fdOf(stdio, 1),
            fdOf(stdio, 2),
        )
        object : ExecSessionControl {
            override fun signal(signo: Int) {
                runCatching { session.signal(signo.toLong()) }.onFailure {}
            }

            override fun signalForeground(signo: Int) {
                runCatching { session.signalForeground(signo.toLong()) }.onFailure {}
            }

            override fun addListener(listener: ExecSessionListener) {
                role.roleScope.launch {
                    val code = try {
                        session.waitExit()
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

    private fun fdOf(files: Array<ParcelFileDescriptor?>, index: Int): Long =
        files.getOrNull(index)?.detachFd()?.toLong() ?: -1L

    /** Go owns the FDs that it took; anything still attached is closed on exit. */
    private suspend fun <Result> withStdio(
        stdio: Array<ParcelFileDescriptor?>,
        action: suspend () -> Result,
    ): Result = try {
        action()
    } finally {
        closeStdio(stdio)
    }

    private fun closeStdio(files: Array<ParcelFileDescriptor?>) {
        files.forEach { runCatching { it?.close() }.onFailure {} }
    }
}
