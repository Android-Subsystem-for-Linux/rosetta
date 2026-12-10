package com.github.rosetta.sys.core;
import android.os.ParcelFileDescriptor;
import com.github.rosetta.sys.core.ISentryListener;
import com.github.rosetta.sys.core.parcel.ExecSessionRef;
import com.github.rosetta.sys.core.parcel.SentryState;
import com.github.rosetta.worker.parcel.AsyncReply;
import com.github.rosetta.worker.parcel.ParcelableSlz;
import com.github.rosetta.worker.parcel.ParcelUnit;
import com.github.rosetta.worker.parcel.SharedByteStream;
/* 一个容器的 gVisor 内核。init 退出后 Sentry 通知监听者、经 IWorkerHost.exited 报告退出码，然后结束进程。
 * 跨 Binder 的 Protobuf 载荷统一以原始 byte[]（异步返回用 ParcelableSlz<byte[]>）传输（契约见 contracts/proto/rosetta/hosted/），
 * Go ↔ Go 路径零解包直通。 */
@JavaPassthrough(annotation="@com.github.rosetta.worker.annotations.AsyncBinder")
interface ISentry {
    /* 按出生参数启动内核，只调用一次。 */
    oneway void initialize(in AsyncReply<SentryState> reply);
    /* 订阅 init 的退出；已退出时立即通知。 */
    void addListener(ISentryListener listener);
    void removeListener(ISentryListener listener);
    oneway void start(in ParcelFileDescriptor[] stdio, in AsyncReply<ParcelUnit> reply);
    /* rootfs: rosetta.hosted.Rootfs */
    oneway void createSubcontainer(
        String containerId,
        String specJson,
        in byte[] rootfs,
        String pidTargetId,
        String ipcTargetId,
        in AsyncReply<ParcelUnit> reply
    );
    oneway void startSubcontainer(
        String containerId,
        in ParcelFileDescriptor[] stdio,
        @JavaPassthrough(annotation="@androidx.annotation.Nullable") ISentryListener listener,
        in AsyncReply<ParcelUnit> reply
    );
    oneway void destroySubcontainer(String containerId, in AsyncReply<ParcelUnit> reply);
    oneway void pause(in AsyncReply<ParcelUnit> reply);
    oneway void resume(in AsyncReply<ParcelUnit> reply);
    oneway void checkpoint(String imagePath, boolean leaveRunning, in AsyncReply<ParcelUnit> reply);
    oneway void restore(
        String imagePath,
        in ParcelFileDescriptor[] stdio,
        in AsyncReply<ParcelUnit> reply
    );
    void signal(String containerId, int signo, boolean all);
    void signalForeground(String containerId, int signo);
    SentryState state();
    /* 返回 rosetta.hosted.ExecutorUsageSnapshot：各 executor 子 Worker 所在阶段。 */
    byte[] executorUsage();
    /* reply: rosetta.hosted.ProcessList */
    oneway void processes(String containerId, in AsyncReply<ParcelableSlz<byte[]>> reply);
    /* reply: rosetta.hosted.MemoryUsage */
    oneway void memoryUsage(boolean full, in AsyncReply<ParcelableSlz<byte[]>> reply);
    /* reply: rosetta.hosted.ContainerStats */
    oneway void stats(String containerId, in AsyncReply<ParcelableSlz<byte[]>> reply);
    oneway void readCgroupControl(
        String controller,
        String groupPath,
        String name,
        in AsyncReply<ParcelableSlz<String>> reply
    );
    oneway void writeCgroupControl(
        String controller,
        String groupPath,
        String name,
        String value,
        in AsyncReply<ParcelUnit> reply
    );
    oneway void updatePidsLimit(long limit, in AsyncReply<ParcelUnit> reply);
    SharedByteStream readFile(String path, long offset, long size);
    SharedByteStream dumpStacks();
    /* request: rosetta.hosted.ProfileRequest */
    SharedByteStream profile(in byte[] request);
    SharedByteStream metricMetadata();
    SharedByteStream exportMetrics(String prefix, String filter);
    /* request: rosetta.hosted.TraceCreateRequest */
    void createTrace(in byte[] request);
    void deleteTrace(String name);
    /* 返回 rosetta.hosted.TraceSessionList */
    byte[] listTrace();
    SharedByteStream traceMetadata();
    SharedByteStream streamTrace();
    /* 返回 rosetta.hosted.CpuFeatures */
    byte[] cpuFeatures();
    /* 返回 rosetta.hosted.SyscallCompatibility */
    byte[] syscallCompatibility(String os, String arch);
    oneway void connect(String network, String address, in AsyncReply<ParcelFileDescriptor> reply);
    oneway void redirect(
        String network,
        String guestAddress,
        String hostAddress,
        in AsyncReply<ParcelUnit> reply
    );
    /* config: rosetta.hosted.NetworkInterface */
    oneway void addNetworkInterface(
        in ParcelFileDescriptor link,
        in byte[] config,
        in AsyncReply<ParcelUnit> reply
    );
    oneway void removeNetworkInterface(String name, in AsyncReply<ParcelUnit> reply);
    /* route: rosetta.hosted.Route */
    oneway void addRoute(in byte[] route, in AsyncReply<ParcelUnit> reply);
    oneway void removeRoute(in byte[] route, in AsyncReply<ParcelUnit> reply);
    void setLogLevel(int level);
    /* reply: rosetta.hosted.PathStat */
    oneway void statPath(
        String containerId,
        String path,
        in AsyncReply<ParcelableSlz<byte[]>> reply
    );
    /* reply: rosetta.hosted.FileOpResult */
    oneway void archivePath(
        String containerId,
        String path,
        in ParcelFileDescriptor output,
        in AsyncReply<ParcelableSlz<byte[]>> reply
    );
    /* options: rosetta.hosted.ExtractOptions; reply: rosetta.hosted.FileOpResult */
    oneway void extractToDir(
        String containerId,
        String path,
        in byte[] options,
        in ParcelFileDescriptor input,
        in AsyncReply<ParcelableSlz<byte[]>> reply
    );
    /* request: rosetta.hosted.ExecRequest */
    oneway void exec(
        String containerId,
        in byte[] request,
        in ParcelFileDescriptor[] stdio,
        in AsyncReply<ExecSessionRef> reply
    );
}
