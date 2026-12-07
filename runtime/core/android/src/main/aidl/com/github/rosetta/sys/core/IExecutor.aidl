/* 一个对象代表一个客体地址空间。它管理 Rust 执行端的冷路径;
 * guest 调度、syscall 和代码失效在原生共享协议内完成。 */
package com.github.rosetta.sys.core;

import android.os.ParcelFileDescriptor;
import com.github.rosetta.proto.hosted.ExecutorBootstrap;
import com.github.rosetta.proto.hosted.ExecutorReady;
import com.github.rosetta.sys.core.parcel.Envelope;
import com.github.rosetta.worker.parcel.AsyncReply;

interface IExecutor {
    /* 一次性引导:原版 stub 布局、memoryFile、有序 FD 通道与 SIGKILL pipe 读端。
     * 回执包含实际窗口容量、进程 PID 和 syscall 服务线程 TID。
     * 恢复只重绑现有对象,不会再次引导。 */
    oneway void attach(
        in Envelope<ExecutorBootstrap> config,
        in ParcelFileDescriptor memoryFile,
        in ParcelFileDescriptor control,
        in ParcelFileDescriptor kill,
        in AsyncReply<Envelope<ExecutorReady>> reply
    );

    /* 创建仅发生在原版 kick 的冷路径。句柄是 sysmsg 的共享栈 ID;interrupt 是 SIGCHLD pipe 读端。 */
    int createThread(long sysmsgId, in ParcelFileDescriptor interrupt);
    void startThread(long sysmsgId);
}
