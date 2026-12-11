package com.github.rosetta.worker.annotations

/**
 * 标记包含 `ParcelCancellableContinuation<T>` 异步方法的 AIDL 接口（通过 AIDL `@JavaPassthrough` 附着）。
 *
 * KSP2 处理器会为所有末尾参数为 `ParcelCancellableContinuation<T>` 的方法在同包生成：
 * - 客户端同名 `suspend` 扩展函数 `<Interface>Async.kt`（1:1 透传 `T`）；
 * - 服务端抽象 Stub 基类 `Abstract<Stem>Stub`（在 `scope` 上启动协程并桥接结果与取消）。
 */
@Target(AnnotationTarget.CLASS)
@Retention(AnnotationRetention.BINARY)
annotation class AsyncBinder
