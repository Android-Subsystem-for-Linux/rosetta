# systrap 接入约束

[DBT](dbt-execution.md) · [映射 FD](mapping-fd.md) · [原始差分](systrap-upstream.diff)

**在 AMS 创建的线程中复刻原版执行环境，原消息、寄存器、队列、futex 和调度协议不变。**

```mermaid
flowchart LR
    K["gVisor sentry"] --> Original["原 systrap 协议与 dispatcher"]
    Original --> Hosted["必要 AMS 宿主适配"]
    Hosted --> W["Sandbox 内 a64shim / DBT"]
    W --> Original
```

| 范围 | 目标边界 |
|---|---|
| 消息 / Context / 寄存器 / 队列 | 沿用上游布局，关键 ABI 与 arm64 handler 保持对应 |
| 进程出生 / 线程创建 / 死亡 / 释放 | Kotlin AMS 组件、原生线程和必要 hosted 适配 |
| 映射 FD | D-Bus 交付，原 mmap 参数与 futex 次序；无独立 courier |
| 中断 | 在执行进程代办原 tgkill 参数与 errno，不把 Sandbox 自报 PID 变成管理授权 |
| DBT 一致性 | 执行端页保护、局部复核、失效；无内核/MM通知或 systrap 写入协调 |
| 性能反馈 | 只保留原快路径需要的机制；无额外全局观察线程或全量源码扫描 |
| 功能扩展 | 先核对用户态实现；必要的内核/systrap 扩展须明确授权 |

原始差分仅是技术附件，不能代替目标源码的完整审计。binfmt/xattr 在 gVisor 树外，接入补丁保持最小并分别提交；bug 优先隔离在 a64shim。
