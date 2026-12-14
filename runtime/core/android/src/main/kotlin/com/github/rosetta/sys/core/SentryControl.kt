package com.github.rosetta.sys.core

import android.os.ParcelFileDescriptor
import com.github.rosetta.binder.annotations.BinderService
import com.github.rosetta.sys.core.parcel.SentryState
import com.github.rosetta.worker.parcel.SharedByteStream

/**
 * 一个容器的 gVisor 内核。init 退出后 Sentry 通知监听者、经 WorkerHost.exited 报告退出码，然后结束进程。
 * 跨 Binder 的 Protobuf 载荷统一以原始 ByteArray 传输（契约见 contracts/proto/rosetta/hosted/），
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

    /** rootfs: rosetta.hosted.Rootfs */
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

    /** 返回 rosetta.hosted.ExecutorUsageSnapshot：各 executor 子 Worker 所在阶段。 */
    fun executorUsage(): ByteArray

    /** 返回 rosetta.hosted.ProcessList */
    suspend fun processes(containerId: String): ByteArray

    /** 返回 rosetta.hosted.MemoryUsage */
    suspend fun memoryUsage(full: Boolean): ByteArray

    /** 返回 rosetta.hosted.ContainerStats */
    suspend fun stats(containerId: String): ByteArray

    suspend fun readCgroupControl(controller: String, groupPath: String, name: String): String

    suspend fun writeCgroupControl(
        controller: String,
        groupPath: String,
        name: String,
        value: String,
    )

    suspend fun updatePidsLimit(limit: Long)

    fun readFile(path: String, offset: Long, size: Long): SharedByteStream

    fun dumpStacks(): SharedByteStream

    /** request: rosetta.hosted.ProfileRequest */
    fun profile(request: ByteArray): SharedByteStream

    fun metricMetadata(): SharedByteStream

    fun exportMetrics(prefix: String, filter: String): SharedByteStream

    /** request: rosetta.hosted.TraceCreateRequest */
    fun createTrace(request: ByteArray)

    fun deleteTrace(name: String)

    /** 返回 rosetta.hosted.TraceSessionList */
    fun listTrace(): ByteArray

    fun traceMetadata(): SharedByteStream

    fun streamTrace(): SharedByteStream

    /** 返回 rosetta.hosted.CpuFeatures */
    fun cpuFeatures(): ByteArray

    /** 返回 rosetta.hosted.SyscallCompatibility */
    fun syscallCompatibility(os: String, arch: String): ByteArray

    suspend fun connect(network: String, address: String): ParcelFileDescriptor

    suspend fun redirect(network: String, guestAddress: String, hostAddress: String)

    /** config: rosetta.hosted.NetworkInterface */
    suspend fun addNetworkInterface(link: ParcelFileDescriptor, config: ByteArray)

    suspend fun removeNetworkInterface(name: String)

    /** route: rosetta.hosted.Route */
    suspend fun addRoute(route: ByteArray)

    suspend fun removeRoute(route: ByteArray)

    fun setLogLevel(level: Int)

    /** 返回 rosetta.hosted.PathStat */
    suspend fun statPath(containerId: String, path: String): ByteArray

    /** 返回 rosetta.hosted.FileOpResult */
    suspend fun archivePath(
        containerId: String,
        path: String,
        output: ParcelFileDescriptor,
    ): ByteArray

    /** options: rosetta.hosted.ExtractOptions; 返回 rosetta.hosted.FileOpResult */
    suspend fun extractToDir(
        containerId: String,
        path: String,
        options: ByteArray,
        input: ParcelFileDescriptor,
    ): ByteArray

    /** request: rosetta.hosted.ExecRequest */
    suspend fun exec(
        containerId: String,
        request: ByteArray,
        stdio: Array<ParcelFileDescriptor?>,
    ): ExecSessionControl
}
