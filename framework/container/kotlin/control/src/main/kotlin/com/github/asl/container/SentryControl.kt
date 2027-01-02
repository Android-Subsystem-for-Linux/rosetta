package com.github.asl.container

import android.os.ParcelFileDescriptor
import com.github.asl.binder.annotations.BinderService
import com.github.asl.foundation.io.SharedReadableChannel
import com.github.asl.parcel.hosted.SentryState

/**
 * 一个容器的 gVisor 内核。init 退出后 Sentry 通知监听者、经 EmployeeHost.exited 报告退出码，然后结束进程。
 * 跨 Binder 的 Protobuf 载荷统一以原始 ByteArray 传输（契约见 contracts/proto/asl/hosted/），
 * Go ↔ Go 路径零解包直通。
 */
@BinderService
interface SentryControl {
    /** 按出生参数启动内核，只调用一次。 */
    suspend fun initialize(): SentryState

    /** 订阅 init 的退出；已退出时立即通知。 */
    fun addListener(listener: SentryListener)

    fun removeListener(listener: SentryListener)

    suspend fun start(stdio: Array<ParcelFileDescriptor?>)

    /** rootfs: asl.hosted.Rootfs */
    suspend fun createSubcontainer(
        containerId: String,
        specJson: String,
        rootfs: ByteArray,
        pidTargetId: String,
        ipcTargetId: String,
    )

    suspend fun startSubcontainer(
        containerId: String,
        stdio: Array<ParcelFileDescriptor?>,
        listener: SentryListener?,
    )

    suspend fun destroySubcontainer(containerId: String)

    suspend fun pause()

    suspend fun resume()

    suspend fun checkpoint(imagePath: String, leaveRunning: Boolean)

    suspend fun restore(imagePath: String, stdio: Array<ParcelFileDescriptor?>)

    fun signal(containerId: String, signo: Int, all: Boolean)

    fun signalForeground(containerId: String, signo: Int)

    fun state(): SentryState

    /** 返回 asl.hosted.ExecutorUsageSnapshot：各 executor 子 Employee 所在阶段。 */
    fun executorUsage(): ByteArray

    /** 返回 asl.hosted.ProcessList */
    suspend fun processes(containerId: String): ByteArray

    /** 返回 asl.hosted.MemoryUsage */
    suspend fun memoryUsage(full: Boolean): ByteArray

    /** 返回 asl.hosted.ContainerStats */
    suspend fun stats(containerId: String): ByteArray

    suspend fun readCgroupControl(controller: String, groupPath: String, name: String): String

    suspend fun writeCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
        value: String,
    )

    suspend fun updatePidsLimit(limit: Long)

    fun readFile(path: String, offset: Long, size: Long): SharedReadableChannel

    fun dumpStacks(): SharedReadableChannel

    /** request: asl.hosted.ProfileRequest */
    fun profile(request: ByteArray): SharedReadableChannel

    fun metricMetadata(): SharedReadableChannel

    fun exportMetrics(prefix: String, filter: String): SharedReadableChannel

    /** request: asl.hosted.TraceCreateRequest */
    fun createTrace(request: ByteArray)

    fun deleteTrace(name: String)

    /** 返回 asl.hosted.TraceSessionList */
    fun listTrace(): ByteArray

    fun traceMetadata(): SharedReadableChannel

    fun streamTrace(): SharedReadableChannel

    /** 返回 asl.hosted.CpuFeatures */
    fun cpuFeatures(): ByteArray

    /** 返回 asl.hosted.SyscallCompatibility */
    fun syscallCompatibility(os: String, arch: String): ByteArray

    suspend fun connect(network: String, address: String): ParcelFileDescriptor

    suspend fun redirect(network: String, guestAddress: String, hostAddress: String)

    suspend fun unredirect(network: String, guestAddress: String)

    /** config: asl.hosted.NetworkInterface */
    suspend fun addNetworkInterface(
        ringMemFd: ParcelFileDescriptor,
        txEventFd: ParcelFileDescriptor,
        rxEventFd: ParcelFileDescriptor,
        config: ByteArray,
    )

    suspend fun removeNetworkInterface(name: String)

    /** route: asl.hosted.Route */
    suspend fun addRoute(route: ByteArray)

    suspend fun removeRoute(route: ByteArray)

    fun setLogLevel(level: Int)

    /** 返回 asl.hosted.PathStat */
    suspend fun statPath(containerId: String, path: String): ByteArray

    /** 返回 asl.hosted.FileContent */
    suspend fun readPath(containerId: String, path: String, maxBytes: Long): ByteArray

    /** 返回 asl.hosted.FileOpResult */
    suspend fun archivePath(
        containerId: String,
        path: String,
        output: ParcelFileDescriptor,
    ): ByteArray

    /** options: asl.hosted.ExtractOptions; 返回 asl.hosted.FileOpResult */
    suspend fun extractToDir(
        containerId: String,
        path: String,
        options: ByteArray,
        input: ParcelFileDescriptor,
    ): ByteArray

    /** request: asl.hosted.ExecRequest */
    suspend fun exec(
        containerId: String,
        request: ByteArray,
        stdio: Array<ParcelFileDescriptor?>,
    ): ExecSessionControl
}
