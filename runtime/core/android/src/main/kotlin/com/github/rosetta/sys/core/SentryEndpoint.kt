package com.github.rosetta.sys.core

import android.os.ParcelFileDescriptor
import android.os.Parcelable
import com.github.rosetta.sys.core.gobind.sentry.archivePath
import com.github.rosetta.sys.core.gobind.sentry.checkpoint
import com.github.rosetta.sys.core.gobind.sentry.connect
import com.github.rosetta.sys.core.gobind.sentry.createSubcontainer
import com.github.rosetta.sys.core.gobind.sentry.destroySubcontainer
import com.github.rosetta.sys.core.gobind.sentry.exec
import com.github.rosetta.sys.core.gobind.sentry.extractToDir
import com.github.rosetta.sys.core.gobind.sentry.memoryUsage
import com.github.rosetta.sys.core.gobind.sentry.pause
import com.github.rosetta.sys.core.gobind.sentry.processes
import com.github.rosetta.sys.core.gobind.sentry.restore
import com.github.rosetta.sys.core.gobind.sentry.resume
import com.github.rosetta.sys.core.gobind.sentry.start
import com.github.rosetta.sys.core.gobind.sentry.startSubcontainer
import com.github.rosetta.sys.core.gobind.sentry.statPath
import com.github.rosetta.sys.core.gobind.sentry.stats
import com.github.rosetta.sys.core.gobind.sentry.waitExit
import com.github.rosetta.sys.core.gobind.sentry.waitSubcontainer
import com.github.rosetta.sys.core.parcel.ExecSessionRef
import com.github.rosetta.sys.core.parcel.SentryState
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.ParcelBytes
import com.github.rosetta.worker.parcel.ParcelString
import com.github.rosetta.worker.parcel.ParcelUnit
import com.github.rosetta.worker.parcel.SharedByteStream
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

/** AIDL [ISentry.Stub] surface for [SentryRole], delegating lifecycle ownership back to it. */
internal class SentryEndpoint(private val role: SentryRole) : ISentry.Stub() {
    override fun initialize(reply: AsyncReply<SentryState>) = role.runAsync(reply) {
        role.bootSentry()
    }

    override fun addListener(listener: ISentryListener) = role.addExitListener(listener)

    override fun removeListener(listener: ISentryListener) = role.removeExitListener(listener)

    override fun start(stdio: Array<ParcelFileDescriptor?>, reply: AsyncReply<ParcelUnit>) =
        withStdioUnitBinder(stdio, reply) {
            role.requireNative().start(fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        }

    override fun createSubcontainer(
        containerId: String,
        specJson: String,
        rootfs: ByteArray,
        pidTargetId: String,
        ipcTargetId: String,
        reply: AsyncReply<ParcelUnit>,
    ) = role.runAsyncUnit(reply) {
        require(SentryRole.resolveDisplayArgument(containerId, specJson) == null) {
            "Subcontainers cannot enable ${SentryRole.DISPLAY_ANNOTATION}"
        }
        role.requireNative().createSubcontainer(
            containerId,
            specJson,
            rootfs,
            pidTargetId,
            ipcTargetId,
        )
    }

    override fun startSubcontainer(
        containerId: String,
        stdio: Array<ParcelFileDescriptor?>,
        listener: ISentryListener?,
        reply: AsyncReply<ParcelUnit>,
    ) = withStdioUnitBinder(stdio, reply) {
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

    override fun destroySubcontainer(containerId: String, reply: AsyncReply<ParcelUnit>) =
        role.runAsyncUnit(reply) { role.requireNative().destroySubcontainer(containerId) }

    override fun pause(reply: AsyncReply<ParcelUnit>) = role.runAsyncUnit(reply) {
        role.requireNative().pause()
    }

    override fun resume(reply: AsyncReply<ParcelUnit>) = role.runAsyncUnit(reply) {
        role.requireNative().resume()
    }

    override fun checkpoint(
        imagePath: String,
        leaveRunning: Boolean,
        reply: AsyncReply<ParcelUnit>,
    ) = role.runAsyncUnit(reply) { role.requireNative().checkpoint(imagePath, leaveRunning) }

    override fun restore(
        imagePath: String,
        stdio: Array<ParcelFileDescriptor?>,
        reply: AsyncReply<ParcelUnit>,
    ) = withStdioUnitBinder(stdio, reply) {
        role.requireNative().restore(imagePath, fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
    }

    override fun signal(containerId: String, signo: Int, all: Boolean) = role.runSync {
        role.requireNative().signal(containerId, signo.toLong(), all)
    }

    override fun signalForeground(containerId: String, signo: Int) = role.runSync {
        role.requireNative().signalForeground(containerId, signo.toLong())
    }

    override fun state(): SentryState = role.runSync { role.currentState() }

    override fun executorUsage(): ByteArray = role.runSync {
        role.requireNative().executorUsage() ?: EMPTY_BYTES
    }

    override fun processes(containerId: String, reply: AsyncReply<ParcelBytes>) =
        role.runAsync(reply) {
            ParcelBytes(role.requireNative().processes(containerId))
        }

    override fun memoryUsage(full: Boolean, reply: AsyncReply<ParcelBytes>) = role.runAsync(reply) {
        ParcelBytes(role.requireNative().memoryUsage(full))
    }

    override fun stats(containerId: String, reply: AsyncReply<ParcelBytes>) = role.runAsync(reply) {
        ParcelBytes(role.requireNative().stats(containerId))
    }

    override fun readCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
        reply: AsyncReply<ParcelString>,
    ) = role.runAsync(reply) {
        ParcelString(role.requireNative().readCgroupControl(controller, groupPath, name))
    }

    override fun writeCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
        value: String,
        reply: AsyncReply<ParcelUnit>,
    ) = role.runAsyncUnit(reply) {
        role.requireNative().writeCgroupControl(controller, groupPath, name, value)
    }

    override fun updatePidsLimit(limit: Long, reply: AsyncReply<ParcelUnit>) =
        role.runAsyncUnit(reply) {
            role.requireNative().updatePidsLimit(limit)
        }

    override fun readFile(path: String, offset: Long, size: Long): SharedByteStream = role.runSync {
        role.adoptStream(role.requireNative().readFile(path, offset, size))
    }

    override fun dumpStacks(): SharedByteStream = role.runSync {
        role.adoptStream(role.requireNative().dumpStacks())
    }

    override fun profile(request: ByteArray): SharedByteStream = role.runSync {
        role.adoptStream(role.requireNative().profile(request))
    }

    override fun metricMetadata(): SharedByteStream = role.runSync {
        role.adoptStream(role.requireNative().metricMetadata())
    }

    override fun exportMetrics(prefix: String, filter: String): SharedByteStream = role.runSync {
        role.adoptStream(role.requireNative().exportMetrics(prefix, filter))
    }

    override fun createTrace(request: ByteArray) = role.runSync {
        role.requireNative().createTrace(request)
    }

    override fun deleteTrace(name: String) = role.runSync { role.requireNative().deleteTrace(name) }

    override fun listTrace(): ByteArray = role.runSync {
        // gomobile delivers a zero-byte Protobuf slice as null.
        role.requireNative().listTrace() ?: EMPTY_BYTES
    }

    override fun traceMetadata(): SharedByteStream = role.runSync {
        role.adoptStream(role.requireNative().traceMetadata())
    }

    override fun streamTrace(): SharedByteStream = role.runSync {
        role.adoptStream(role.requireNative().streamTrace())
    }

    override fun cpuFeatures(): ByteArray = role.runSync {
        role.requireNative().cpuFeatures() ?: EMPTY_BYTES
    }

    override fun syscallCompatibility(os: String, arch: String): ByteArray = role.runSync {
        role.requireNative().syscallCompatibility(os, arch) ?: EMPTY_BYTES
    }

    override fun setLogLevel(level: Int) = role.runSync {
        role.requireNative().setLogLevel(level.toLong())
    }

    override fun statPath(containerId: String, path: String, reply: AsyncReply<ParcelBytes>) =
        role.runAsync(reply) {
            ParcelBytes(role.requireNative().statPath(containerId, path))
        }

    override fun archivePath(
        containerId: String,
        path: String,
        output: ParcelFileDescriptor,
        reply: AsyncReply<ParcelBytes>,
    ) = withFdBinder(output, reply) { pfd ->
        ParcelBytes(role.requireNative().archivePath(containerId, path, pfd.detachFd().toLong()))
    }

    override fun extractToDir(
        containerId: String,
        path: String,
        options: ByteArray,
        input: ParcelFileDescriptor,
        reply: AsyncReply<ParcelBytes>,
    ) = withFdBinder(input, reply) { pfd ->
        ParcelBytes(
            role.requireNative().extractToDir(
                containerId,
                path,
                options,
                pfd.detachFd().toLong(),
            ),
        )
    }

    override fun connect(
        network: String,
        address: String,
        reply: AsyncReply<ParcelFileDescriptor>,
    ) = role.runAsync(reply) {
        ParcelFileDescriptor.adoptFd(role.requireNative().connect(network, address).toInt())
    }

    override fun redirect(
        network: String,
        guestAddress: String,
        hostAddress: String,
        reply: AsyncReply<ParcelUnit>,
    ) = role.runAsyncUnit(reply) {
        role.requireNative().redirect(network, guestAddress, hostAddress)
    }

    override fun addNetworkInterface(
        link: ParcelFileDescriptor,
        config: ByteArray,
        reply: AsyncReply<ParcelUnit>,
    ) = withFdUnitBinder(link, reply) { pfd ->
        role.requireNative().addNetworkInterface(
            config,
            pfd.detachFd().toLong(),
        )
    }

    override fun removeNetworkInterface(name: String, reply: AsyncReply<ParcelUnit>) =
        role.runAsyncUnit(reply) { role.requireNative().removeNetworkInterface(name) }

    override fun addRoute(route: ByteArray, reply: AsyncReply<ParcelUnit>) =
        role.runAsyncUnit(reply) {
            role.requireNative().addRoute(route)
        }

    override fun removeRoute(route: ByteArray, reply: AsyncReply<ParcelUnit>) =
        role.runAsyncUnit(reply) { role.requireNative().removeRoute(route) }

    override fun exec(
        containerId: String,
        request: ByteArray,
        stdio: Array<ParcelFileDescriptor?>,
        reply: AsyncReply<ExecSessionRef>,
    ) = withStdioBinder(stdio, reply) {
        val session = role.requireNative().exec(
            containerId,
            request,
            fdOf(stdio, 0),
            fdOf(stdio, 1),
            fdOf(stdio, 2),
        )
        ExecSessionRef(
            object : IExecSession.Stub() {
                override fun signal(signo: Int) = role.runSync {
                    runCatching { session.signal(signo.toLong()) }.onFailure {}
                    Unit
                }

                override fun signalForeground(signo: Int) = role.runSync {
                    runCatching { session.signalForeground(signo.toLong()) }.onFailure {}
                    Unit
                }

                override fun addListener(listener: IExecSessionListener) = role.runSync {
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
                    Unit
                }
            },
        )
    }

    private fun fdOf(files: Array<ParcelFileDescriptor?>, index: Int): Long =
        files.getOrNull(index)?.detachFd()?.toLong() ?: -1L

    /** Go owns the FDs that it took; a rejected call closes the rest at once. */
    private fun <Result : Parcelable?> withStdioBinder(
        stdio: Array<ParcelFileDescriptor?>,
        reply: AsyncReply<Result>,
        action: suspend () -> Result,
    ) = role.runAsync(reply, onRejected = { closeStdio(stdio) }) {
        try {
            action()
        } finally {
            closeStdio(stdio)
        }
    }

    private fun withStdioUnitBinder(
        stdio: Array<ParcelFileDescriptor?>,
        reply: AsyncReply<ParcelUnit>,
        action: suspend () -> Unit,
    ) = withStdioBinder(stdio, reply) {
        action()
        ParcelUnit
    }

    private fun closeStdio(files: Array<ParcelFileDescriptor?>) {
        files.forEach { runCatching { it?.close() }.onFailure {} }
    }

    private fun <Result : Parcelable?> withFdBinder(
        fd: ParcelFileDescriptor,
        reply: AsyncReply<Result>,
        action: suspend (ParcelFileDescriptor) -> Result,
    ) = role.runAsync(reply, onRejected = { runCatching { fd.close() }.onFailure {} }) {
        fd.use { action(it) }
    }

    private fun withFdUnitBinder(
        fd: ParcelFileDescriptor,
        reply: AsyncReply<ParcelUnit>,
        action: suspend (ParcelFileDescriptor) -> Unit,
    ) = withFdBinder(fd, reply) { pfd ->
        action(pfd)
        ParcelUnit
    }

    private companion object {
        val EMPTY_BYTES = ByteArray(0)
    }
}
