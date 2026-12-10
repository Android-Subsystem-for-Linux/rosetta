/* 一个对象代表一个客体地址空间。它管理 Rust 执行端的冷路径；
 * guest 调度、syscall 和代码失效在原生共享协议内完成。
 *
 * 本契约经 `aidl --lang=ndk --min_sdk_version=29` 生成 C++ `IExecutor` / `BpExecutor` / `BnExecutor`，
 * 供 Sentry（Go/cgo）与 Shim（Rust/cxx）直接通过 `libbinder_ndk.so` 通信，不生成 Java Stub。 */
package com.github.rosetta.sys.core;

interface IExecutor {
    /* 一次性引导：config 为序列化 ExecutorBootstrap protobuf，附带 memoryFile、有序 FD 控制通道与
     * SIGKILL pipe 读端；返回序列化 ExecutorReady protobuf（窗口容量、进程 PID 与 syscall 服务线程 TID）。 */
    byte[] attach(
        in byte[] config,
        in ParcelFileDescriptor memoryFile,
        in ParcelFileDescriptor control,
        in ParcelFileDescriptor kill
    );

    /* 创建仅发生在原版 kick 的冷路径。sysmsgId 是 sysmsg 的共享栈无符号 32 位 ID（以 long 无损承载）；
     * interrupt 是 SIGCHLD pipe 读端，返回新建执行线程的原生 TID。 */
    int createThread(long sysmsgId, in ParcelFileDescriptor interrupt);
    void startThread(long sysmsgId);
}
