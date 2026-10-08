# systrap 接入约束与审计

[执行](dbt-execution.md) · [映射FD](mapping-fd.md) · [stub复用](executor-reuse.md)

**在AMS创建的线程中复刻上游执行环境；消息、寄存器、Context、队列、futex与dispatcher保持原协议。**

```mermaid
flowchart LR
    K["gVisor sentry"] --> O["上游systrap布局 / 调度"]
    O --> H["必要AMS宿主接缝"]
    H --> E["Sandbox / executor / a64shim"]
    E --> O
    P["Sandbox / probe"] --> LibC["仅JNA/libc；不接入systrap"]
```

| 范围 | 目标边界 |
|---|---|
| 消息/Context/寄存器/队列 | 直接沿用上游布局，关键ABI与arm64 handler对应 |
| 出生/线程/死亡 | Kotlin分类型组件管理、原生线程与必要hosted接缝 |
| stub复用 | 原unmap/context引用与available语义，限定所属sentry/platform；空闲上限1 |
| 映射FD | native D-Bus交付，原mmap参数与futex次序 |
| 中断 | 执行进程代办原tgkill参数与errno，PID不成为管理权限 |
| DBT一致性 | 执行端页保护、局部复核、范围失效，不增加内核/MM通知或写入协调 |
| 补丁 | 接入最小、分别提交；binfmt/xattr具体实现在gVisor树外 |
| 功能扩展 | 先核对用户态实现，必要内核/systrap扩展必须先获明确授权 |

```mermaid
flowchart LR
    U["固定上游源码"] --> ABI["核对布局 / 寄存器 /队列 /futex"]
    R["实际交付源码"] --> ABI
    ABI --> D["逐项diff：解释每个必要接缝"]
    D --> P["原协议探针 + 真实OCI"]
    P --> V["验收证据"]
```

审计对照 [上游systrap源码](../third_party/gvisor/pkg/sentry/platform/systrap) 与实际交付源码，特别核对Release/unmap、context最后引用、池关闭、FD次序、死亡唤醒。bug优先隔离在a64shim；复用不增加共享字段、reset RPC或业务ACK。

源码diff按验收产物保存，绑定确切上游/产品提交和生成范围；docs不保存过时源码快照，也不把未实现目标写成已验证代码。
