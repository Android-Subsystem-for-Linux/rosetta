package com.github.asl.sys.sentry

import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.asl.container.ExecSessionControl
import com.github.asl.container.ExecSessionListener
import com.github.asl.container.SentryControl
import com.github.asl.container.SentryListener
import com.github.asl.foundation.io.SharedReadableChannel
import com.github.asl.parcel.hosted.SentryState
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

/** [SentryControl] surface for [SentryService], delegating lifecycle ownership back to it. */
internal class SentryEndpoint(private val service: SentryService) : SentryControl {
    override suspend fun initialize(): SentryState = service.bootSentry()

    override fun addListener(listener: SentryListener) = service.addExitListener(listener)

    override fun removeListener(listener: SentryListener) = service.removeExitListener(listener)

    override suspend fun start(stdio: Array<ParcelFileDescriptor?>) = withStdio(stdio) {
        service.requireNative().start(fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
    }

    override suspend fun createSubcontainer(
        containerId: String,
        specJson: String,
        rootfs: ByteArray,
        pidTargetId: String,
        ipcTargetId: String,
    ) {
        val prepared = service.prepareSubcontainer(containerId, specJson)
        try {
            service.requireNative().createSubcontainer(
                containerId,
                specJson,
                rootfs,
                pidTargetId,
                ipcTargetId,
            )
            service.commitSubcontainer(containerId, prepared)
        } catch (error: Throwable) {
            service.rollbackSubcontainer(containerId, prepared)
            throw error
        }
    }

    override suspend fun startSubcontainer(
        containerId: String,
        stdio: Array<ParcelFileDescriptor?>,
        listener: SentryListener?,
    ) = withStdio(stdio) {
        val runtime = service.requireNative()
        runtime.startSubcontainer(
            containerId,
            fdOf(stdio, 0),
            fdOf(stdio, 1),
            fdOf(stdio, 2),
        )
        if (listener != null) {
            launchExitForwarder(
                tag = "waitSubcontainer($containerId)",
                wait = { runtime.waitSubcontainer(containerId) },
                onExit = { code -> listener.onExit(code) },
            )
        }
    }

    override suspend fun destroySubcontainer(containerId: String) {
        service.requireNative().destroySubcontainer(containerId)
        service.releaseSubcontainer(containerId)
    }

    override suspend fun pause() {
        service.requireNative().pause()
    }

    override suspend fun resume() {
        service.requireNative().resume()
    }

    override suspend fun checkpoint(imagePath: String, leaveRunning: Boolean) {
        service.requireNative().checkpoint(imagePath, leaveRunning)
    }

    override suspend fun restore(imagePath: String, stdio: Array<ParcelFileDescriptor?>) =
        withStdio(stdio) {
            service.requireNative().restore(
                imagePath,
                fdOf(stdio, 0),
                fdOf(stdio, 1),
                fdOf(stdio, 2),
            )
        }

    override fun signal(containerId: String, signo: Int, all: Boolean) {
        service.requireNative().signal(containerId, signo.toLong(), all)
    }

    override fun signalForeground(containerId: String, signo: Int) {
        service.requireNative().signalForeground(containerId, signo.toLong())
    }

    override fun state(): SentryState = service.currentState()

    override fun executorUsage(): ByteArray = service.requireNative().executorUsage()

    override suspend fun processes(containerId: String): ByteArray =
        service.requireNative().processes(containerId)

    override suspend fun memoryUsage(full: Boolean): ByteArray =
        service.requireNative().memoryUsage(full)

    override suspend fun stats(containerId: String): ByteArray =
        service.requireNative().stats(containerId)

    override suspend fun readCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
    ): String = service.requireNative().readCgroupControl(controller, groupPath, name)

    override suspend fun writeCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
        value: String,
    ) {
        service.requireNative().writeCgroupControl(controller, groupPath, name, value)
    }

    override suspend fun updatePidsLimit(limit: Long) {
        service.requireNative().updatePidsLimit(limit)
    }

    override fun readFile(path: String, offset: Long, size: Long): SharedReadableChannel =
        service.adoptStream(service.requireNative().readFile(path, offset, size))

    override fun dumpStacks(): SharedReadableChannel =
        service.adoptStream(service.requireNative().dumpStacks())

    override fun profile(request: ByteArray): SharedReadableChannel =
        service.adoptStream(service.requireNative().profile(request))

    override fun metricMetadata(): SharedReadableChannel =
        service.adoptStream(service.requireNative().metricMetadata())

    override fun exportMetrics(prefix: String, filter: String): SharedReadableChannel =
        service.adoptStream(service.requireNative().exportMetrics(prefix, filter))

    override fun createTrace(request: ByteArray) {
        service.requireNative().createTrace(request)
    }

    override fun deleteTrace(name: String) {
        service.requireNative().deleteTrace(name)
    }

    override fun listTrace(): ByteArray = service.requireNative().listTrace()

    override fun traceMetadata(): SharedReadableChannel =
        service.adoptStream(service.requireNative().traceMetadata())

    override fun streamTrace(): SharedReadableChannel =
        service.adoptStream(service.requireNative().streamTrace())

    override fun cpuFeatures(): ByteArray = service.requireNative().cpuFeatures()

    override fun syscallCompatibility(os: String, arch: String): ByteArray =
        service.requireNative().syscallCompatibility(os, arch)

    override fun setLogLevel(level: Int) {
        service.requireNative().setLogLevel(level.toLong())
    }

    override suspend fun statPath(containerId: String, path: String): ByteArray =
        service.requireNative().statPath(containerId, path)

    override suspend fun readPath(containerId: String, path: String, maxBytes: Long): ByteArray =
        service.requireNative().readPath(containerId, path, maxBytes)

    override suspend fun archivePath(
        containerId: String,
        path: String,
        output: ParcelFileDescriptor,
    ): ByteArray = output.use { pfd ->
        service.requireNative().archivePath(containerId, path, pfd.detachFd().toLong())
    }

    override suspend fun extractToDir(
        containerId: String,
        path: String,
        options: ByteArray,
        input: ParcelFileDescriptor,
    ): ByteArray = input.use { pfd ->
        service.requireNative().extractToDir(
            containerId,
            path,
            options,
            pfd.detachFd().toLong(),
        )
    }

    override suspend fun connect(network: String, address: String): ParcelFileDescriptor =
        ParcelFileDescriptor.adoptFd(service.requireNative().connect(network, address).toInt())

    override suspend fun redirect(network: String, guestAddress: String, hostAddress: String) {
        service.requireNative().redirect(network, guestAddress, hostAddress)
    }

    override suspend fun unredirect(network: String, guestAddress: String) {
        service.requireNative().unredirect(network, guestAddress)
    }

    override suspend fun addNetworkInterface(
        ringMemFd: ParcelFileDescriptor,
        txEventFd: ParcelFileDescriptor,
        rxEventFd: ParcelFileDescriptor,
        config: ByteArray,
    ) {
        var mem = -1
        var tx = -1
        var transferred = false
        try {
            val native = service.requireNative()
            mem = ringMemFd.detachFd()
            tx = txEventFd.detachFd()
            val rx = rxEventFd.detachFd()
            transferred = true
            native.addNetworkInterface(config, mem.toLong(), tx.toLong(), rx.toLong())
        } finally {
            if (!transferred) {
                if (mem >= 0) runCatching { ParcelFileDescriptor.adoptFd(mem).close() }.onFailure {}
                if (tx >= 0) runCatching { ParcelFileDescriptor.adoptFd(tx).close() }.onFailure {}
            }
            runCatching { ringMemFd.close() }.onFailure {}
            runCatching { txEventFd.close() }.onFailure {}
            runCatching { rxEventFd.close() }.onFailure {}
        }
    }

    override suspend fun removeNetworkInterface(name: String) {
        service.requireNative().removeNetworkInterface(name)
    }

    override suspend fun addRoute(route: ByteArray) {
        service.requireNative().addRoute(route)
    }

    override suspend fun removeRoute(route: ByteArray) {
        service.requireNative().removeRoute(route)
    }

    override suspend fun exec(
        containerId: String,
        request: ByteArray,
        stdio: Array<ParcelFileDescriptor?>,
    ): ExecSessionControl = withStdio(stdio) {
        val session = service.requireNative().exec(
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
                launchExitForwarder(
                    tag = "waitExit($containerId)",
                    wait = { session.waitExit() },
                    onExit = { code -> listener.onExit(code) },
                )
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

    private fun launchExitForwarder(tag: String, wait: suspend () -> Long, onExit: (Int) -> Unit) {
        service.serviceScope.launch {
            val code = try {
                wait()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Throwable) {
                Log.w(TAG, "$tag failed", error)
                -1L
            }
            runCatching { onExit(code.toInt()) }
                .onFailure { error -> Log.w(TAG, "$tag listener notification failed", error) }
        }
    }

    private fun closeStdio(files: Array<ParcelFileDescriptor?>) {
        files.forEach { runCatching { it?.close() }.onFailure {} }
    }

    private companion object {
        const val TAG = "SentryEndpoint"
    }
}
