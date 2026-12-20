/* 一个对象代表一个客体地址空间。它管理 Rust 执行端的冷路径与映射控制面；
 * guest 调度、syscall 和代码失效在原生共享协议内完成，中断与强杀走信号 pipe。
 *
 * 本契约经 `aidl --lang=ndk --min_sdk_version=29` 生成 C++ `IExecutor` / `BpExecutor` / `BnExecutor`，
 * 供 Sentry（Go/cgo）与 Shim（Rust/cxx）直接通过 `libbinder_ndk.so` 通信，不生成 Java Stub。 */
package com.github.asl.abi.executor;

import com.github.asl.abi.executor.ExecutorAttachResult;

interface IExecutor {
    /* 一次性引导：config 为序列化 ExecutorBootstrap protobuf，附带 memoryFile 与 SIGKILL pipe 读端；
     * 返回 ExecutorAttachResult（序列化 ExecutorReady protobuf 与绑定执行端 struct pid 的
     * /proc/self/fd、/proc/self/limits 只读 FD）。 */
    ExecutorAttachResult attach(
        in byte[] config,
        in ParcelFileDescriptor memoryFile,
        in ParcelFileDescriptor kill
    );

    /* 按需创建并直接启动执行线程。threadId 为无符号 32 位逻辑线程号（以 long 无损承载），
     * interrupt 是 SIGCHLD pipe 读端；线程完成中断绑定与 seccomp 安装后返回原生 TID。 */
    int createThread(long threadId, in ParcelFileDescriptor interrupt);

    /* 映射 FD 交付、关联更新与闲置退役：update 为序列化 FilesUpdate protobuf，fds 为本批导入 FD（<= 64）；
     * 返回已提交 applied_revision。 */
    long filesUpdated(in byte[] update, in ParcelFileDescriptor[] fds);

    /* 异步单向同步宿主进程显示名（原始 Linux comm，<= 15 字节、不含 NUL，同对象 FIFO 保序）。 */
    oneway void setProcessName(in byte[] name);

    /* 异步单向同步原生执行线程宿主 nice（范围 [thread_priority, 19]，严格只降不升，同对象 FIFO 保序）。 */
    oneway void setProcessPriority(int nice);
}
