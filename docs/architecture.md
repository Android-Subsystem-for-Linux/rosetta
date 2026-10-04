# 架构说明

## 进程关系

Supervisor 是唯一产品前台服务(FGS),Kotlin 持有到 sentry/executor/gofer 的 AMS 重要绑定。sentry 自己也绑定 executor/gofer,这些绑定不随 Supervisor 会话更替解除。Go 负责容器台账、编排和业务状态;Kotlin 负责组件选择、bind/unbind 和 Binder 生命周期。

Binder 传接口代理和可编组数据。Go/Rust 对象始终留在创建它们的进程,经所在进程的 gomobile/UniFFI 访问;不跨进程传堆指针。普通 guest syscall、task 调度和代码执行不进入 Binder。

```mermaid
flowchart TB
    UI[客户端] --> Supervisor[Supervisor · 唯一 FGS\nKotlin 宿主绑定 + Go 台账]
    Supervisor -->|AMS 重要绑定| Sentry[sentry worker\nGo/gVisor 内核]
    Supervisor -->|AMS 重要绑定| Executor[executor worker\nRust DBT + 原生线程池]
    Supervisor -->|AMS 重要绑定| Gofer[gofer worker\nGo 文件服务]
    Sentry -->|独立重要绑定| Executor
    Sentry -->|独立重要绑定| Gofer
    Sentry <-->|systrap 共享队列、完整现场、futex| Executor
    Sentry <-->|有序 SCM_RIGHTS| Executor
    Sentry <-->|LISAFS| Gofer
    Sentry <-->|Binder 代码写入协调| Executor
```

## 执行与地址

`core/pkg/sentry/platform/systrap` 保留上游消息、寄存器布局、dispatcher 和队列所有权。宿主创建、线程创建、死亡感知、FD 移交和 futex 死亡唤醒集中在 S1–S6 接缝。AMS 启动 worker,原生线程池从上游队列领取任意 guest task。

`a64shim` 是纯 Rust 单 crate,按 isa/translate/arena/abi/runtime 分层。翻译代码按进程共享,不绑定具体 task 或线程。guest 使用逻辑地址 G,实际访存位于 worker 自己预留的 B+G;B 不传给 sentry。容器只统一承诺逻辑容量,不足的新 worker 不得加入。

硬件 TPIDR_EL0 始终归 bionic。guest TPIDR 存在 task 现场,翻译器处理其读取/写入。guest x18 可使用硬件 x18,进入 Rust/bionic 前由汇编桩恢复宿主 x18。硬件 SP 使用 B+逻辑 SP,边界和故障统一回译。

## 代码一致性

源码失效先使执行线程到达内联安全点,再等待执行闸读侧退出。随后撤销目标和全部直连前驱;续跑从逻辑 PC 重新定位,不恢复旧 native PC。

gVisor 已直接 reset 到通知提交之前。sentry/systrap 不承担 DBT 写入协调：ICodeWriteCoordinator、Go backing 索引与租约、Binder 回调均已删除。代码写保护、源码校验、别名与直连前驱撤销由 a64shim 在执行端处理；跨进程与调试写入的完整一致性仍须在原版协议边界内核对。

这些是目标接线及当前实现职责。运行正确性、完整 ISA/独占序列、信号共存和性能仍须通过统一验收。
