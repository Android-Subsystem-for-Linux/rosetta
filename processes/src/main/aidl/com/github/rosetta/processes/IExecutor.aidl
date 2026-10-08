/* 一个对象代表一个客体地址空间。它管理 Rust 执行端的冷路径;
 * guest 调度、syscall 和代码失效在原生共享协议内完成。 */
package com.github.rosetta.processes;

import android.os.ParcelFileDescriptor;
import com.github.rosetta.processes.parcel.ExecutorReady;
import com.github.rosetta.processes.parcel.ExecutorBootstrap;

interface IExecutor {
    /* 一次性引导:原版 stub 布局、memoryFile 与有序 FD 通道。
     * 回执包含实际窗口容量、进程 PID 和 syscall 服务线程 TID。
     * 恢复只重绑现有对象,不会再次引导。 */
    ExecutorReady attach(in ExecutorBootstrap config, in ParcelFileDescriptor memoryFile, in ParcelFileDescriptor control);

    /* 创建仅发生在原版 kick 的冷路径。句柄是 sysmsg 的共享栈 ID。 */
    int createThread(long sysmsgId);
    void startThread(long sysmsgId);

    /* 拆除地址空间(停线程、释上下文),随后进程即自杀——oneway:
     * 回复可能永远写不出(进程先死),调用方不得等待。 */
    oneway void stop();
}
