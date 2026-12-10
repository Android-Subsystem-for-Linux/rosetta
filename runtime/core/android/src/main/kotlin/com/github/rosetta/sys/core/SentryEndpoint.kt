package com.github.rosetta.sys.core

import android.os.ParcelFileDescriptor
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
import com.github.rosetta.worker.parcel.ParcelUnit
import com.github.rosetta.worker.parcel.ParcelableSlz
import com.github.rosetta.worker.parcel.SharedByteStream
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

/** AIDL [ISentry.Stub] surface for [SentryRole], delegating lifecycle ownership back to it. */
internal class SentryEndpoint(private val role: SentryRole) :
    AbstractSentryStub(role.roleScope) {
    override suspend fun initialize(): SentryState = role.bootSentry()

    override fun addListener(listener: ISentryListener) = role.addExitListener(listener)

    override fun removeListener(listener: ISentryListener) = role.removeExitListener(listener)

    override suspend fun start(stdio: Array<ParcelFileDescriptor?>): ParcelUnit = withStdio(stdio) {
        role.requireNative().start(fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        ParcelUnit
    }

    override suspend fun createSubcontainer(
        containerId: String,
        specJson: String,
        rootfs: ByteArray,
        pidTargetId: String,
        ipcTargetId: String,
    ): ParcelUnit {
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
        return ParcelUnit
    }

    override suspend fun startSubcontainer(
        containerId: String,
        stdio: Array<ParcelFileDescriptor?>,
        listener: ISentryListener?,
    ): ParcelUnit = withStdio(stdio) {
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
        ParcelUnit
    }

    override suspend fun destroySubcontainer(containerId: String): ParcelUnit {
        role.requireNative().destroySubcontainer(containerId)
        return ParcelUnit
    }

    override suspend fun pause(): ParcelUnit {
        role.requireNative().pause()
        return ParcelUnit
    }

    override suspend fun resume(): ParcelUnit {
        role.requireNative().resume()
        return ParcelUnit
    }

    override suspend fun checkpoint(imagePath: String, leaveRunning: Boolean): ParcelUnit {
        role.requireNative().checkpoint(imagePath, leaveRunning)
        return ParcelUnit
    }

    override suspend fun restore(
        imagePath: String,
        stdio: Array<ParcelFileDescriptor?>,
    ): ParcelUnit = withStdio(stdio) {
        role.requireNative().restore(imagePath, fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        ParcelUnit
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

    override suspend fun processes(containerId: String): ParcelableSlz<ByteArray> =
        ParcelableSlz(role.requireNative().processes(containerId))

    override suspend fun memoryUsage(full: Boolean): ParcelableSlz<ByteArray> =
        ParcelableSlz(role.requireNative().memoryUsage(full))

    override suspend fun stats(containerId: String): ParcelableSlz<ByteArray> =
        ParcelableSlz(role.requireNative().stats(containerId))

    override suspend fun readCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
    ): ParcelableSlz<String> =
        ParcelableSlz(role.requireNative().readCgroupControl(controller, groupPath, name))

    override suspend fun writeCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
        value: String,
    ): ParcelUnit {
        role.requireNative().writeCgroupControl(controller, groupPath, name, value)
        return ParcelUnit
    }

    override suspend fun updatePidsLimit(limit: Long): ParcelUnit {
        role.requireNative().updatePidsLimit(limit)
        return ParcelUnit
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

    override suspend fun statPath(containerId: String, path: String): ParcelableSlz<ByteArray> =
        ParcelableSlz(role.requireNative().statPath(containerId, path))

    override suspend fun archivePath(
        containerId: String,
        path: String,
        output: ParcelFileDescriptor,
    ): ParcelableSlz<ByteArray> = output.use { pfd ->
        ParcelableSlz(role.requireNative().archivePath(containerId, path, pfd.detachFd().toLong()))
    }

    override suspend fun extractToDir(
        containerId: String,
        path: String,
        options: ByteArray,
        input: ParcelFileDescriptor,
    ): ParcelableSlz<ByteArray> = input.use { pfd ->
        ParcelableSlz(
            role.requireNative().extractToDir(
                containerId,
                path,
                options,
                pfd.detachFd().toLong(),
            ),
        )
    }

    override suspend fun connect(network: String, address: String): ParcelFileDescriptor =
        ParcelFileDescriptor.adoptFd(role.requireNative().connect(network, address).toInt())

    override suspend fun redirect(
        network: String,
        guestAddress: String,
        hostAddress: String,
    ): ParcelUnit {
        role.requireNative().redirect(network, guestAddress, hostAddress)
        return ParcelUnit
    }

    override suspend fun addNetworkInterface(
        link: ParcelFileDescriptor,
        config: ByteArray,
    ): ParcelUnit = link.use { pfd ->
        role.requireNative().addNetworkInterface(
            config,
            pfd.detachFd().toLong(),
        )
        ParcelUnit
    }

    override suspend fun removeNetworkInterface(name: String): ParcelUnit {
        role.requireNative().removeNetworkInterface(name)
        return ParcelUnit
    }

    override suspend fun addRoute(route: ByteArray): ParcelUnit {
        role.requireNative().addRoute(route)
        return ParcelUnit
    }

    override suspend fun removeRoute(route: ByteArray): ParcelUnit {
        role.requireNative().removeRoute(route)
        return ParcelUnit
    }

    override suspend fun exec(
        containerId: String,
        request: ByteArray,
        stdio: Array<ParcelFileDescriptor?>,
    ): ExecSessionRef = withStdio(stdio) {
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
