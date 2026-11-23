/* 容器对象(supervisor 宿主):状态转换必须过 SQLite 保证恢复一致性,
 * 且能对死容器快速拒绝(显式 container-gone 错误,不是 DeadObject)。 */
package com.github.rosetta.core;

import android.os.ParcelFileDescriptor;
import com.github.rosetta.proto.hosted.ContainerStats;
import com.github.rosetta.proto.hosted.CpuFeatures;
import com.github.rosetta.proto.hosted.ExecRequest;
import com.github.rosetta.proto.hosted.MemoryUsage;
import com.github.rosetta.proto.hosted.NetworkInterface;
import com.github.rosetta.proto.hosted.ProcessList;
import com.github.rosetta.proto.hosted.ProfileRequest;
import com.github.rosetta.proto.hosted.Route;
import com.github.rosetta.proto.hosted.SyscallCompatibility;
import com.github.rosetta.proto.hosted.TraceCreateRequest;
import com.github.rosetta.proto.hosted.TraceSessionList;
import com.github.rosetta.core.IContainerListener;
import com.github.rosetta.core.IExecSession;
import com.github.rosetta.core.parcel.ContainerState;
import com.github.rosetta.core.parcel.Envelope;
import com.github.rosetta.core.parcel.SharedByteStream;

interface IContainer {
    /* 启动容器 init;stdio 随调用(runsc run 的语义落点);转发 ISentry.start。
     * 为 null 的一路由 Sentry 自建管道:stdin 读到 EOF,输出丢弃(分离模式)。 */
    void start(in ParcelFileDescriptor[] stdio);

    void pause();
    void resume();

    /* 把运行中的内核保存到 Android 目录 imagePath(runsc checkpoint 语义:
     * leaveRunning=false 时镜像落盘后容器以 0 退出);转发 ISentry.checkpoint。 */
    void checkpoint(String imagePath, boolean leaveRunning);

    /* 代替 start:从 imagePath 的 checkpoint 恢复并继续运行,stdio 成为恢复后
     * init 的标准输入输出(runsc restore 的语义落点),null 与 start 相同;
     * 转发 ISentry.restore。 */
    void restore(String imagePath, in ParcelFileDescriptor[] stdio);

    /* 发信号(runsc kill 语义:all=false 只到 init,true 全容器);转发。 */
    void signal(int signo, boolean all);

    /* Supervisor 管理快照，包含退出码、Sentry PID 与已保存的 OCI 元数据。 */
    ContainerState state();

    /* 运行或暂停容器内的 guest 进程快照,按 PID 排序。 */
    Envelope<ProcessList> processes();

    /* 运行或暂停容器的内存用量,单位为字节。full 时按类别采集。 */
    Envelope<MemoryUsage> memoryUsage(boolean full);

    /* 运行或暂停容器的 CPU、内存、任务数和网卡快照。 */
    Envelope<ContainerStats> stats();

    /* 在容器内核的 cgroup 层级中访问控制文件。 */
    String readCgroupControl(String controller, String groupPath, String name);
    void writeCgroupControl(String controller, String groupPath, String name, String value);

    /* 更新 guest init 所在 cgroup v2 子组的进程与线程总数上限。 */
    void updatePidsLimit(long limit);

    /* 流归调用方持有，关闭流即可取消本次输出。 */
    SharedByteStream readFile(String path, long offset, long size);
    SharedByteStream dumpStacks();
    SharedByteStream profile(in Envelope<ProfileRequest> request);
    SharedByteStream metricMetadata();
    SharedByteStream exportMetrics(String prefix, String filter);
    /* Trace sessions live in Sentry. Closing a reader does not delete its session. */
    void createTrace(in Envelope<TraceCreateRequest> request);
    void deleteTrace(String name);
    Envelope<TraceSessionList> listTrace();
    SharedByteStream traceMetadata();
    SharedByteStream streamTrace();
    Envelope<CpuFeatures> cpuFeatures();
    Envelope<SyscallCompatibility> syscallCompatibility(String os, String arch);
    /* 从初始网络命名空间连接 address（"IP:端口"，IPv6 地址写在方括号内），对应容器里的
     * 进程 connect。network 为 tcp 时返回双向流 socket，可用 shutdown(SHUT_WR) 半关闭；
     * 为 udp 时返回 SOCK_SEQPACKET socket，每条消息一个报文。调用方关闭 FD 即断开。 */
    ParcelFileDescriptor connect(String network, String address);
    /* guest 在初始网络命名空间里经 network（tcp 或 udp）发往 guestAddress 的连接或报文
     * 转给 Android 上的 hostAddress，对应网络命名空间里一条 DNAT 到宿主服务的规则。
     * 替换相同 network 与 guestAddress 的转发；容器启动前的设置在内核创建时生效。 */
    void redirect(String network, String guestAddress, String hostAddress);

    /* 在初始网络命名空间加入一张以太网卡，对应运行时把 veth 的一端移入新的
     * 网络命名空间。link 是已连接 SOCK_DGRAM socket 的一端，每个数据报是一个以太网帧，
     * 调用后归容器所有。容器启动前的网卡与路由变更在内核创建时按顺序生效。 */
    void addNetworkInterface(in ParcelFileDescriptor link, in Envelope<NetworkInterface> config);
    /* 移除 addNetworkInterface 加入的网卡及其路由。 */
    void removeNetworkInterface(String name);
    /* 初始网络命名空间的路由；已有相同路由时报错，与 RTM_NEWROUTE 带 NLM_F_EXCL 相同。 */
    void addRoute(in Envelope<Route> route);
    void removeRoute(in Envelope<Route> route);
    /* Sentry 日志级别，0 为 warning、1 为 info、2 为 debug。 */
    void setLogLevel(int level);

    /* 容器内起新进程;返回会话对象(exec 有自己的事件/信号生命周期)。 */
    IExecSession exec(in Envelope<ExecRequest> request, in ParcelFileDescriptor[] stdio);

    /* 销毁:停 runtime、释放 slot、删行;此后调用返回 container-gone 错误。 */
    void delete();

    /* onExit 订阅;runsc 的阻塞 wait 由桥用监听+本地条件变量组合。 */
    void addListener(IContainerListener l);
    void removeListener(IContainerListener l);
}
