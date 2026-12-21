package com.github.asl.sys.core

import android.os.ParcelFileDescriptor
import com.github.asl.foundation.io.SharedReadableChannel
import com.github.asl.parcel.hosted.SentryState
import com.github.asl.sys.core.sentry.gobind.sentry.Sentry
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

/** [SentryControl] surface for [SentryTrade], delegating lifecycle ownership back to it. */
internal class SentryEndpoint(private val trade: SentryTrade) : SentryControl {
    override suspend fun initialize(): SentryState = trade.bootSentry()

    override fun addListener(listener: SentryListener) = trade.addExitListener(listener)

    override fun removeListener(listener: SentryListener) = trade.removeExitListener(listener)

    override suspend fun start(stdio: Array<ParcelFileDescriptor?>) =
        withDetachedStdio(stdio) { runtime, stdin, stdout, stderr ->
            runtime.start(stdin, stdout, stderr)
        }

    override suspend fun createSubcontainer(
        containerId: String,
        specJson: String,
        rootfs: ByteArray,
        pidTargetId: String,
        ipcTargetId: String,
    ) {
        trade.prepareSubcontainer(containerId, specJson)
        trade.requireNative().createSubcontainer(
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
    ) = withDetachedStdio(stdio) { runtime, stdin, stdout, stderr ->
        runtime.startSubcontainer(containerId, stdin, stdout, stderr)
        if (listener != null) {
            trade.tradeScope.launch {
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
        trade.requireNative().destroySubcontainer(containerId)
    }

    override suspend fun pause() {
        trade.requireNative().pause()
    }

    override suspend fun resume() {
        trade.requireNative().resume()
    }

    override suspend fun checkpoint(imagePath: String, leaveRunning: Boolean) {
        trade.requireNative().checkpoint(imagePath, leaveRunning)
    }

    override suspend fun restore(imagePath: String, stdio: Array<ParcelFileDescriptor?>) =
        withDetachedStdio(stdio) { runtime, stdin, stdout, stderr ->
            runtime.restore(imagePath, stdin, stdout, stderr)
        }

    override fun signal(containerId: String, signo: Int, all: Boolean) {
        trade.requireNative().signal(containerId, signo.toLong(), all)
    }

    override fun signalForeground(containerId: String, signo: Int) {
        trade.requireNative().signalForeground(containerId, signo.toLong())
    }

    override fun state(): SentryState = trade.currentState()

    override fun executorUsage(): ByteArray = trade.requireNative().executorUsage()

    override suspend fun processes(containerId: String): ByteArray =
        trade.requireNative().processes(containerId)

    override suspend fun memoryUsage(full: Boolean): ByteArray =
        trade.requireNative().memoryUsage(full)

    override suspend fun stats(containerId: String): ByteArray =
        trade.requireNative().stats(containerId)

    override suspend fun readCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
    ): String = trade.requireNative().readCgroupControl(controller, groupPath, name)

    override suspend fun writeCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
        value: String,
    ) {
        trade.requireNative().writeCgroupControl(controller, groupPath, name, value)
    }

    override suspend fun updatePidsLimit(limit: Long) {
        trade.requireNative().updatePidsLimit(limit)
    }

    override fun readFile(path: String, offset: Long, size: Long): SharedReadableChannel =
        trade.adoptStream(trade.requireNative().readFile(path, offset, size))

    override fun dumpStacks(): SharedReadableChannel =
        trade.adoptStream(trade.requireNative().dumpStacks())

    override fun profile(request: ByteArray): SharedReadableChannel =
        trade.adoptStream(trade.requireNative().profile(request))

    override fun metricMetadata(): SharedReadableChannel =
        trade.adoptStream(trade.requireNative().metricMetadata())

    override fun exportMetrics(prefix: String, filter: String): SharedReadableChannel =
        trade.adoptStream(trade.requireNative().exportMetrics(prefix, filter))

    override fun createTrace(request: ByteArray) {
        trade.requireNative().createTrace(request)
    }

    override fun deleteTrace(name: String) {
        trade.requireNative().deleteTrace(name)
    }

    override fun listTrace(): ByteArray = trade.requireNative().listTrace()

    override fun traceMetadata(): SharedReadableChannel =
        trade.adoptStream(trade.requireNative().traceMetadata())

    override fun streamTrace(): SharedReadableChannel =
        trade.adoptStream(trade.requireNative().streamTrace())

    override fun cpuFeatures(): ByteArray = trade.requireNative().cpuFeatures()

    override fun syscallCompatibility(os: String, arch: String): ByteArray =
        trade.requireNative().syscallCompatibility(os, arch)

    override fun setLogLevel(level: Int) {
        trade.requireNative().setLogLevel(level.toLong())
    }

    override suspend fun statPath(containerId: String, path: String): ByteArray =
        trade.requireNative().statPath(containerId, path)

    override suspend fun archivePath(
        containerId: String,
        path: String,
        output: ParcelFileDescriptor,
    ): ByteArray = output.use { pfd ->
        val runtime = trade.requireNative()
        runtime.archivePath(containerId, path, pfd.detachFd().toLong())
    }

    override suspend fun extractToDir(
        containerId: String,
        path: String,
        options: ByteArray,
        input: ParcelFileDescriptor,
    ): ByteArray = input.use { pfd ->
        val runtime = trade.requireNative()
        runtime.extractToDir(
            containerId,
            path,
            options,
            pfd.detachFd().toLong(),
        )
    }

    override suspend fun connect(network: String, address: String): ParcelFileDescriptor =
        ParcelFileDescriptor.adoptFd(trade.requireNative().connect(network, address).toInt())

    override suspend fun redirect(network: String, guestAddress: String, hostAddress: String) {
        trade.requireNative().redirect(network, guestAddress, hostAddress)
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
            val native = trade.requireNative()
            mem = ringMemFd.detachFd()
            tx = txEventFd.detachFd()
            rx = rxEventFd.detachFd()
            transferred = true
            native.addNetworkInterface(config, mem.toLong(), tx.toLong(), rx.toLong())
        } finally {
            if (!transferred) {
                closeDetachedFd(mem)
                closeDetachedFd(tx)
                closeDetachedFd(rx)
            }
            runCatching { ringMemFd.close() }.onFailure {}
            runCatching { txEventFd.close() }.onFailure {}
            runCatching { rxEventFd.close() }.onFailure {}
        }
    }

    override suspend fun removeNetworkInterface(name: String) {
        trade.requireNative().removeNetworkInterface(name)
    }

    override suspend fun addRoute(route: ByteArray) {
        trade.requireNative().addRoute(route)
    }

    override suspend fun removeRoute(route: ByteArray) {
        trade.requireNative().removeRoute(route)
    }

    override suspend fun exec(
        containerId: String,
        request: ByteArray,
        stdio: Array<ParcelFileDescriptor?>,
    ): ExecSessionControl = withDetachedStdio(stdio) { runtime, stdin, stdout, stderr ->
        val session = runtime.exec(containerId, request, stdin, stdout, stderr)
        object : ExecSessionControl {
            override fun signal(signo: Int) {
                runCatching { session.signal(signo.toLong()) }.onFailure {}
            }

            override fun signalForeground(signo: Int) {
                runCatching { session.signalForeground(signo.toLong()) }.onFailure {}
            }

            override fun addListener(listener: ExecSessionListener) {
                trade.tradeScope.launch {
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

    private suspend fun <Result> withDetachedStdio(
        stdio: Array<ParcelFileDescriptor?>,
        action: suspend (Sentry, Long, Long, Long) -> Result,
    ): Result = withDetachedStdio(
        stdio = stdio,
        prepare = trade::requireNative,
        closeDetached = ::closeDetachedFd,
        action = action,
    )

    private fun closeDetachedFd(fd: Int) {
        if (fd >= 0) runCatching { ParcelFileDescriptor.adoptFd(fd).close() }.onFailure {}
    }

    internal companion object {
        /**
         * Detaches stdio FDs only after [prepare] succeeds and closes any already-detached FDs if
         * a later detach throws before ownership transfers to Go.
         */
        suspend fun <Handle, Result> withDetachedStdio(
            stdio: Array<ParcelFileDescriptor?>,
            prepare: () -> Handle,
            closeDetached: (Int) -> Unit,
            action: suspend (Handle, Long, Long, Long) -> Result,
        ): Result {
            var stdin = -1
            var stdout = -1
            var stderr = -1
            var transferred = false
            return try {
                val handle = prepare()
                stdin = stdio.getOrNull(0)?.detachFd() ?: -1
                stdout = stdio.getOrNull(1)?.detachFd() ?: -1
                stderr = stdio.getOrNull(2)?.detachFd() ?: -1
                transferred = true
                action(handle, stdin.toLong(), stdout.toLong(), stderr.toLong())
            } finally {
                if (!transferred) {
                    closeDetached(stdin)
                    closeDetached(stdout)
                    closeDetached(stderr)
                }
                stdio.forEach { runCatching { it?.close() }.onFailure {} }
            }
        }
    }
}
