package com.github.rosetta.sys.core

import android.os.IBinder
import android.os.ParcelFileDescriptor
import com.github.rosetta.proto.hosted.ContainerStats
import com.github.rosetta.proto.hosted.CpuFeatures
import com.github.rosetta.proto.hosted.ExecRequest
import com.github.rosetta.proto.hosted.ExecutorUsageSnapshot
import com.github.rosetta.proto.hosted.ExtractOptions
import com.github.rosetta.proto.hosted.FileOpResult
import com.github.rosetta.proto.hosted.MemoryUsage
import com.github.rosetta.proto.hosted.NetworkInterface
import com.github.rosetta.proto.hosted.PathStat
import com.github.rosetta.proto.hosted.ProcessList
import com.github.rosetta.proto.hosted.ProfileRequest
import com.github.rosetta.proto.hosted.Rootfs
import com.github.rosetta.proto.hosted.Route
import com.github.rosetta.proto.hosted.SyscallCompatibility
import com.github.rosetta.proto.hosted.TraceCreateRequest
import com.github.rosetta.proto.hosted.TraceSessionList
import com.github.rosetta.sys.core.parcel.SentryState
import com.github.rosetta.worker.parcel.AsyncReply
import com.github.rosetta.worker.parcel.ParcelBytes
import com.github.rosetta.worker.parcel.SharedByteStream

/**
 * 零堆分配的 [ISentry] 强类型 Kotlin 客户端门面。
 *
 * `ISentry` 线协议直接承载 `contracts/proto/` 编码的 `byte[]` 以保持 Go ↔ Go 路径零解包直通；
 * Kotlin 业务调用方（DevTools、UI、测试）通过本值类读写强类型 Protobuf 消息与挂起方法。
 */
@JvmInline
value class SentryClient(val binder: ISentry) {
    constructor(binder: IBinder) : this(ISentry.Stub.asInterface(binder))

    fun asBinder(): IBinder = binder.asBinder()

    suspend fun initialize(): SentryState = AsyncReply.await(binder) { initialize(it) }

    fun addListener(listener: ISentryListener) = binder.addListener(listener)

    fun removeListener(listener: ISentryListener) = binder.removeListener(listener)

    suspend fun start(stdio: Array<ParcelFileDescriptor?>) =
        AsyncReply.awaitUnit(binder) { start(stdio, it) }

    suspend fun createSubcontainer(
        containerId: String,
        specJson: String,
        rootfs: Rootfs,
        pidTargetId: String,
        ipcTargetId: String,
    ) = AsyncReply.awaitUnit(binder) {
        createSubcontainer(
            containerId,
            specJson,
            rootfs.toByteArray(),
            pidTargetId,
            ipcTargetId,
            it,
        )
    }

    suspend fun startSubcontainer(
        containerId: String,
        stdio: Array<ParcelFileDescriptor?>,
        listener: ISentryListener?,
    ) = AsyncReply.awaitUnit(binder) { startSubcontainer(containerId, stdio, listener, it) }

    suspend fun destroySubcontainer(containerId: String) =
        AsyncReply.awaitUnit(binder) { destroySubcontainer(containerId, it) }

    suspend fun pause() = AsyncReply.awaitUnit(binder) { pause(it) }

    suspend fun resume() = AsyncReply.awaitUnit(binder) { resume(it) }

    suspend fun checkpoint(imagePath: String, leaveRunning: Boolean) =
        AsyncReply.awaitUnit(binder) { checkpoint(imagePath, leaveRunning, it) }

    suspend fun restore(imagePath: String, stdio: Array<ParcelFileDescriptor?>) =
        AsyncReply.awaitUnit(binder) { restore(imagePath, stdio, it) }

    fun signal(containerId: String, signo: Int, all: Boolean) =
        binder.signal(containerId, signo, all)

    fun signalForeground(containerId: String, signo: Int) =
        binder.signalForeground(containerId, signo)

    fun state(): SentryState = binder.state()

    fun executorUsage(): ExecutorUsageSnapshot =
        ExecutorUsageSnapshot.parseFrom(binder.executorUsage())

    suspend fun processes(containerId: String): ProcessList =
        ProcessList.parseFrom(awaitBytes { processes(containerId, it) })

    suspend fun memoryUsage(full: Boolean): MemoryUsage =
        MemoryUsage.parseFrom(awaitBytes { memoryUsage(full, it) })

    suspend fun stats(containerId: String): ContainerStats =
        ContainerStats.parseFrom(awaitBytes { stats(containerId, it) })

    suspend fun readCgroupControl(controller: String, groupPath: String, name: String): String =
        AsyncReply.await(binder) { readCgroupControl(controller, groupPath, name, it) }.value

    suspend fun writeCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
        value: String,
    ) = AsyncReply.awaitUnit(binder) { writeCgroupControl(controller, groupPath, name, value, it) }

    suspend fun updatePidsLimit(limit: Long) =
        AsyncReply.awaitUnit(binder) { updatePidsLimit(limit, it) }

    fun readFile(path: String, offset: Long, size: Long): SharedByteStream =
        binder.readFile(path, offset, size)

    fun dumpStacks(): SharedByteStream = binder.dumpStacks()

    fun profile(request: ProfileRequest): SharedByteStream = binder.profile(request.toByteArray())

    fun metricMetadata(): SharedByteStream = binder.metricMetadata()

    fun exportMetrics(prefix: String, filter: String): SharedByteStream =
        binder.exportMetrics(prefix, filter)

    fun createTrace(request: TraceCreateRequest) = binder.createTrace(request.toByteArray())

    fun deleteTrace(name: String) = binder.deleteTrace(name)

    fun listTrace(): TraceSessionList = TraceSessionList.parseFrom(binder.listTrace())

    fun traceMetadata(): SharedByteStream = binder.traceMetadata()

    fun streamTrace(): SharedByteStream = binder.streamTrace()

    fun cpuFeatures(): CpuFeatures = CpuFeatures.parseFrom(binder.cpuFeatures())

    fun syscallCompatibility(os: String, arch: String): SyscallCompatibility =
        SyscallCompatibility.parseFrom(binder.syscallCompatibility(os, arch))

    fun setLogLevel(level: Int) = binder.setLogLevel(level)

    suspend fun connect(network: String, address: String): ParcelFileDescriptor =
        AsyncReply.await(binder) { connect(network, address, it) }

    suspend fun redirect(network: String, guestAddress: String, hostAddress: String) =
        AsyncReply.awaitUnit(binder) { redirect(network, guestAddress, hostAddress, it) }

    suspend fun addNetworkInterface(link: ParcelFileDescriptor, config: NetworkInterface) =
        AsyncReply.awaitUnit(binder) { addNetworkInterface(link, config.toByteArray(), it) }

    suspend fun removeNetworkInterface(name: String) =
        AsyncReply.awaitUnit(binder) { removeNetworkInterface(name, it) }

    suspend fun addRoute(route: Route) =
        AsyncReply.awaitUnit(binder) { addRoute(route.toByteArray(), it) }

    suspend fun removeRoute(route: Route) =
        AsyncReply.awaitUnit(binder) { removeRoute(route.toByteArray(), it) }

    suspend fun statPath(containerId: String, path: String): PathStat =
        PathStat.parseFrom(awaitBytes { statPath(containerId, path, it) })

    suspend fun archivePath(
        containerId: String,
        path: String,
        output: ParcelFileDescriptor,
    ): FileOpResult = FileOpResult.parseFrom(
        awaitBytes { archivePath(containerId, path, output, it) },
    )

    suspend fun extractToDir(
        containerId: String,
        path: String,
        options: ExtractOptions,
        input: ParcelFileDescriptor,
    ): FileOpResult = FileOpResult.parseFrom(
        awaitBytes { extractToDir(containerId, path, options.toByteArray(), input, it) },
    )

    suspend fun exec(
        containerId: String,
        request: ExecRequest,
        stdio: Array<ParcelFileDescriptor?>,
    ): IExecSession = AsyncReply.await(binder) {
        exec(containerId, request.toByteArray(), stdio, it)
    }.asSession()

    private suspend fun awaitBytes(call: ISentry.(AsyncReply<ParcelBytes>) -> Unit): ByteArray =
        AsyncReply.await(binder, call).value
}
