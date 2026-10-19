# DBT 执行模型

[文档目录](../README.md) · [块翻译](translation.md) · [源码一致性](consistency.md) · [性能](performance.md)

executor 进程里的 a64shim 扮演上游 systrap 的 stub:Sentry 照常通过 sysmsg 与 context queue 派发 guest 线程,a64shim 的原生线程取到 context 后翻译并执行 guest 的 arm64 代码,遇到 syscall、缺页或信号再把 context 交回 Sentry。guest 是 arm64、宿主也是 arm64,所以绝大多数指令原样发射,DBT 只处理三件必须虚拟化的事。

x86_64 程序由 [Box64](box64.md) 先生成 arm64 代码；Box64 本体、包装库和生成的代码都经过 a64shim，执行端并不直接解释 x86 指令。

## 三项虚拟化

| 项目 | 为什么必须 | 做法 |
|---|---|---|
| 地址 | executor 进程里同时住着 ART、Binder 与 Rust 运行时，guest 地址空间不能直接占用宿主地址 | 每个executor预留基址为B的宿主窗口。默认寄存器保存逻辑值G，访存时转换为B+G；SP及满足条件的区域内地址寄存器可直接保存B+G，退场和精确故障时恢复逻辑值，见[地址表示](translation.md#区域内的地址表示) |
| TPIDR_EL0 | 硬件 TLS 寄存器属于宿主(bionic 与 Go 运行时都依赖它) | `mrs/msr tpidr_el0` 改写为读写线程私有现场里的 guest TLS 值 |
| syscall | guest 的 `svc` 必须交给 gVisor,不能落到宿主内核 | `svc` 结束当前块,把完整现场写回 sysmsg,按上游协议交给 Sentry |

除此之外,DBT 不做逐访存范围检查,也不改写 guest 可见的指针,做法与 Box64 一致。窗口两侧留有保护带,guest 越界访存在那里变成 SIGSEGV,再由信号处理回译成 guest 故障。

## 执行线程与 context

```mermaid
sequenceDiagram
    participant K as Sentry dispatcher
    participant Q as 上游 context queue
    participant E as a64-exec 线程
    K->>Q: 放入 guest context
    E->>Q: 领取(futex 唤醒)
    E->>E: 载入 GPR / Q / NZCV / FPCR / TLS
    loop 热执行
        E->>E: 已翻译块之间直连或查表跳转
    end
    E->>Q: syscall / 故障 / 调度交接,写回完整现场
    Q->>K: 上游消息与 futex
```

guest 线程与原生线程解绑:同一个 context 下次可能被另一个 a64-exec 线程领取。GPR、Q 寄存器、NZCV、FPCR/FPSR、TLS 与逻辑 PC/SP/LR 在交接时完整写回,Sentry 看到的现场与上游 stub 一致。

执行线程支持HWCAP_DIT时，DIT也属于客体现场：正常出口保存执行后的值，同步故障从故障帧合并当前DIT与NZCV。字段选择使用该线程既有CPU能力标记，其余PSTATE沿用客体影像，不把宿主缓解或模式位复制进来。不支持DIT的线程保留原字段边界。置位/清位、正常出口与真实故障的完整现场验证见[测量附录](../development/measurements.json)的“DIT故障现场”。

执行线程的宿主 nice 沿用上游 systrap 初始化线程 nice+1 的规则，经 ExecutorBootstrap 交给 Rust，在原生线程出生时设置。guest 的 nice 由虚拟内核维护。宿主调度属于独立执行条件，不能用混合负载的波动评价翻译质量，见[分层性能研究](../development/performance.md)。

调用/动态出口的[有限采样](sampling.md)只在 executor 内完成：候选有稳定索引，计数由执行线程私有持有，按页分配并受单线程和 executor 总预算约束；同一线程对同一版本累计 64 次后选型。完成逻辑跳转后才进入私有冷边界，不重放此前指令，也不新增 Sentry 消息。区域发布或停止优化后撤掉正常路径的临时采样；单纯 RET 不独立统计。

执行线程的私有状态在 `EngineTlb`(`a64shim/src/abi/engine.rs`):翻译代码里 x28 常驻其地址,前 4 KiB 内的字段用一条带立即数偏移的 `ldr/str` 就能访问。guest 自己的 x16、x17、x28 在块内被重命名到其他寄存器或私有保存槽,见 [块翻译](translation.md#引擎寄存器)。

## 代码缓存

```mermaid
flowchart TB
    Miss["入口 miss"] --> Local["本地纯 Rust 翻译"]
    Local --> Publish["W^X 发布 / I-cache 同步"]
    Publish --> Run["执行 / 直连"]
    Miss -.-> Cache["后台缓存线程<br/>按 group 预取已有包"]
    Cache <-->|"直接文件读写"| Disk["App 共享缓存目录"]
    Cache --> Publish
```

- 进程级代码区(`arena`)按两级 radix 跳转表索引 guest PC → 宿主入口,入口只有在完整的故障回译索引就绪、指令缓存同步之后才开放。
- 执行线程从不等待缓存:`try_lock` 失败或后台尚未准备好就当 miss,本地编译。
- 准备区的查询与访问顺序由同一状态维护；执行侧只在锁内取得不可变引用，深克隆、重定位和源码核对在锁外完成。淘汰、并发快照寿命和估算预算见[缓存并发契约](../storage/cache/concurrency.md#执行进程内的准备区)。
- 后台缓存线程有工作才唤醒，预取优先，保存合批；按 group 查找完整文件，兼容结果跨容器复用。缓存包格式和回收见[缓存存储](../storage/cache/storage.md)与[并发契约](../storage/cache/concurrency.md)。
- 同一 executor 被复用时,旧映射、源码页索引、generation 与分支缓存按 [空闲 stub](../workers/executor-pool.md) 的规则清理。

## 原生边界

| 边界 | 约束 |
|---|---|
| unsafe | `isa`、`translate` 禁止 unsafe;原生效果集中在 `arena::mem`、`abi::shm`、`runtime::{asm,signal,sys}` |
| 宿主 API | 基础调用复用 libc/rustix;NDK 能力优先 ndk 0.9,其次 ndk-sys 0.6;确实缺失的声明才扩展现有 bindgen |
| 绑定与日志 | 对 Kotlin 的接口由 UniFFI 生成;android_logger + log,进程内初始化一次 |
| 执行线程过滤 | 只有 `a64-exec-*` 线程安装附加 seccomp,见 [安全模型](../architecture/security.md) |
| 协议 | sysmsg、context queue、futex 与寄存器布局保持上游;中断走[执行端信号 pipe](../ipc/executor-signals.md),映射文件交付走 [ExecutorControl](../ipc/executor-control.md) |
