package com.github.asl.sys.core

import android.os.ParcelFileDescriptor
import com.github.asl.android.SharedReadableChannel
import com.github.asl.parcel.hosted.SentryState
import com.github.asl.sys.core.sentry.gobind.sentry.archivePath
import com.github.asl.sys.core.sentry.gobind.sentry.checkpoint
import com.github.asl.sys.core.sentry.gobind.sentry.connect
import com.github.asl.sys.core.sentry.gobind.sentry.createSubcontainer
import com.github.asl.sys.core.sentry.gobind.sentry.destroySubcontainer
import com.github.asl.sys.core.sentry.gobind.sentry.exec
import com.github.asl.sys.core.sentry.gobind.sentry.extractToDir
import com.github.asl.sys.core.sentry.gobind.sentry.memoryUsage
import com.github.asl.sys.core.sentry.gobind.sentry.pause
import com.github.asl.sys.core.sentry.gobind.sentry.processes
import com.github.asl.sys.core.sentry.gobind.sentry.restore
import com.github.asl.sys.core.sentry.gobind.sentry.resume
import com.github.asl.sys.core.sentry.gobind.sentry.start
import com.github.asl.sys.core.sentry.gobind.sentry.startSubcontainer
import com.github.asl.sys.core.sentry.gobind.sentry.statPath
import com.github.asl.sys.core.sentry.gobind.sentry.stats
import com.github.asl.sys.core.sentry.gobind.sentry.waitExit
import com.github.asl.sys.core.sentry.gobind.sentry.waitSubcontainer
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

/** [SentryControl] surface for [SentryTrade], delegating lifecycle ownership back to it. */
internal class SentryEndpoint(private val trade: SentryTrade) : SentryControl {
    override suspend fun initialize(): SentryState = trade.bootSentry()

    override fun addListener(listener: SentryListener) = trade.addExitListener(listener)

    override fun removeListener(listener: SentryListener) = trade.removeExitListener(listener)

    override suspend fun start(stdio: Array<ParcelFileDescriptor?>) = withStdio(stdio) {
        trade.requireNative().start(fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
    }

    override suspend fun createSubcontainer(
        containerId: String,
        specJson: String,
        rootfs: ByteArray,
        pidTargetId: String,
        ipcTargetId: String,
    ) {
        require(SentryTrade.resolveDisplayArgument(containerId, specJson) == null) {
            "Subcontainers cannot enable ${SentryTrade.DISPLAY_ANNOTATION}"
        }
        require(SentryTrade.resolveTpmArgument(containerId, specJson) == null) {
            "Subcontainers cannot enable ${SentryTrade.TPM_ANNOTATION}"
        }
        trade.ensureAudioIfEnabled(specJson)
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
    ) = withStdio(stdio) {
        val runtime = trade.requireNative()
        runtime.startSubcontainer(
            containerId,
            fdOf(stdio, 0),
            fdOf(stdio, 1),
            fdOf(stdio, 2),
        )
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
        withStdio(stdio) {
            trade.requireNative().restore(imagePath, fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        }

    override fun signal(containerId: String, signo: Int, all: Boolean) {
        trade.requireNative().signal(containerId, signo.toLong(), all)
    }

    override fun signalForeground(containerId: String, signo: Int) {
        trade.requireNative().signalForeground(containerId, signo.toLong())
    }

    override fun state(): SentryState = trade.currentState()

    override fun executorUsage(): ByteArray = trade.requireNative().executorUsage() ?: EMPTY_BYTES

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

    override fun listTrace(): ByteArray = // gomobile delivers a zero-byte Protobuf slice as null.
        trade.requireNative().listTrace() ?: EMPTY_BYTES

    override fun traceMetadata(): SharedReadableChannel =
        trade.adoptStream(trade.requireNative().traceMetadata())

    override fun streamTrace(): SharedReadableChannel =
        trade.adoptStream(trade.requireNative().streamTrace())

    override fun cpuFeatures(): ByteArray = trade.requireNative().cpuFeatures() ?: EMPTY_BYTES

    override fun syscallCompatibility(os: String, arch: String): ByteArray =
        trade.requireNative().syscallCompatibility(os, arch) ?: EMPTY_BYTES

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
        trade.requireNative().archivePath(containerId, path, pfd.detachFd().toLong())
    }

    override suspend fun extractToDir(
        containerId: String,
        path: String,
        options: ByteArray,
        input: ParcelFileDescriptor,
    ): ByteArray = input.use { pfd ->
        trade.requireNative().extractToDir(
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
    ): ExecSessionControl = withStdio(stdio) {
        val session = trade.requireNative().exec(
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

    private companion object {
        val EMPTY_BYTES = ByteArray(0)
    }
}
