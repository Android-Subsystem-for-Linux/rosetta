package com.github.rosetta.sys.core;
import android.os.ParcelFileDescriptor;
import com.github.rosetta.proto.hosted.ContainerStats;
import com.github.rosetta.proto.hosted.CpuFeatures;
import com.github.rosetta.proto.hosted.ExecRequest;
import com.github.rosetta.proto.hosted.ExecutorUsageSnapshot;
import com.github.rosetta.proto.hosted.ExtractOptions;
import com.github.rosetta.proto.hosted.FileOpResult;
import com.github.rosetta.proto.hosted.MemoryUsage;
import com.github.rosetta.proto.hosted.NetworkInterface;
import com.github.rosetta.proto.hosted.PathStat;
import com.github.rosetta.proto.hosted.ProcessList;
import com.github.rosetta.proto.hosted.ProfileRequest;
import com.github.rosetta.proto.hosted.Rootfs;
import com.github.rosetta.proto.hosted.Route;
import com.github.rosetta.proto.hosted.SyscallCompatibility;
import com.github.rosetta.proto.hosted.TraceCreateRequest;
import com.github.rosetta.proto.hosted.TraceSessionList;
import com.github.rosetta.sys.core.IExecSession;
import com.github.rosetta.sys.core.ISentryListener;
import com.github.rosetta.sys.core.parcel.Envelope;
import com.github.rosetta.sys.core.parcel.SentryState;
import com.github.rosetta.worker.parcel.AsyncReply;
import com.github.rosetta.worker.parcel.SharedByteStream;
import kotlin.Unit;
/* 一个容器的 gVisor 内核。init 退出后 Sentry 通知监听者、经 IWorkerHost.exited 报告退出码，然后结束进程。 */
interface ISentry {
    /* 按出生参数启动内核，只调用一次。 */
    oneway void initialize(in AsyncReply<SentryState> reply);
    /* 订阅 init 的退出；已退出时立即通知。 */
    void addListener(ISentryListener listener);
    void removeListener(ISentryListener listener);
    oneway void start(in ParcelFileDescriptor[] stdio, in AsyncReply<Unit> reply);
    oneway void createSubcontainer(
        String containerId,
        String specJson,
        in Envelope<Rootfs> rootfs,
        String pidTargetId,
        String ipcTargetId,
        in AsyncReply<Unit> reply
    );
    oneway void startSubcontainer(
        String containerId,
        in ParcelFileDescriptor[] stdio,
        ISentryListener listener,
        in AsyncReply<Unit> reply
    );
    oneway void destroySubcontainer(String containerId, in AsyncReply<Unit> reply);
    oneway void pause(in AsyncReply<Unit> reply);
    oneway void resume(in AsyncReply<Unit> reply);
    oneway void checkpoint(String imagePath, boolean leaveRunning, in AsyncReply<Unit> reply);
    oneway void restore(
        String imagePath,
        in ParcelFileDescriptor[] stdio,
        in AsyncReply<Unit> reply
    );
    void signal(String containerId, int signo, boolean all);
    void signalForeground(String containerId, int signo);
    SentryState state();
    /* 这个 Sentry 的 executor 子 Worker 各自处在哪个阶段（活跃、清理、空闲、退役）。 */
    Envelope<ExecutorUsageSnapshot> executorUsage();
    oneway void processes(String containerId, in AsyncReply<Envelope<ProcessList>> reply);
    oneway void memoryUsage(boolean full, in AsyncReply<Envelope<MemoryUsage>> reply);
    oneway void stats(String containerId, in AsyncReply<Envelope<ContainerStats>> reply);
    oneway void readCgroupControl(
        String controller,
        String groupPath,
        String name,
        in AsyncReply<String> reply
    );
    oneway void writeCgroupControl(
        String controller,
        String groupPath,
        String name,
        String value,
        in AsyncReply<Unit> reply
    );
    oneway void updatePidsLimit(long limit, in AsyncReply<Unit> reply);
    SharedByteStream readFile(String path, long offset, long size);
    SharedByteStream dumpStacks();
    SharedByteStream profile(in Envelope<ProfileRequest> request);
    SharedByteStream metricMetadata();
    SharedByteStream exportMetrics(String prefix, String filter);
    void createTrace(in Envelope<TraceCreateRequest> request);
    void deleteTrace(String name);
    Envelope<TraceSessionList> listTrace();
    SharedByteStream traceMetadata();
    SharedByteStream streamTrace();
    Envelope<CpuFeatures> cpuFeatures();
    Envelope<SyscallCompatibility> syscallCompatibility(String os, String arch);
    oneway void connect(String network, String address, in AsyncReply<ParcelFileDescriptor> reply);
    oneway void redirect(
        String network,
        String guestAddress,
        String hostAddress,
        in AsyncReply<Unit> reply
    );
    oneway void addNetworkInterface(
        in ParcelFileDescriptor link,
        in Envelope<NetworkInterface> config,
        in AsyncReply<Unit> reply
    );
    oneway void removeNetworkInterface(String name, in AsyncReply<Unit> reply);
    oneway void addRoute(in Envelope<Route> route, in AsyncReply<Unit> reply);
    oneway void removeRoute(in Envelope<Route> route, in AsyncReply<Unit> reply);
    void setLogLevel(int level);
    oneway void statPath(
        String containerId,
        String path,
        in AsyncReply<Envelope<PathStat>> reply
    );
    oneway void archivePath(
        String containerId,
        String path,
        in ParcelFileDescriptor output,
        in AsyncReply<Envelope<FileOpResult>> reply
    );
    oneway void extractToDir(
        String containerId,
        String path,
        in Envelope<ExtractOptions> options,
        in ParcelFileDescriptor input,
        in AsyncReply<Envelope<FileOpResult>> reply
    );
    oneway void exec(
        String containerId,
        in Envelope<ExecRequest> request,
        in ParcelFileDescriptor[] stdio,
        in AsyncReply<IExecSession> reply
    );
}
