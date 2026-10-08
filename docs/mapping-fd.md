# 映射 FD 协议

[总览](target-architecture.md) · [缓存 D-Bus](cache-dbus-protocol.md) · [启动 Binder 探测](startup-memory.md)

```mermaid
sequenceDiagram
    participant S as sentry
    participant D as 已有 native D-Bus
    participant W as executor 原生端
    S->>S: 持有原 syscallThreadMu
    S->>D: DeliverMappingFd(source_fd, fd)
    D->>W: 标准 UNIX_FD
    W-->>S: 普通回复：已接管
    S->>W: 原 mmap 参数、共享消息与 futex 唤醒
    W->>W: 消费待用 FD，执行 mmap
    W-->>S: 原返回值与 futex 唤醒
```

| 项 | 契约 |
|---|---|
| 对象 / 接口 | `/com/github/rosetta/Sandbox` / `com.github.rosetta.SandboxControl` |
| 方法 | `DeliverMappingFd`：输入 `th`，输出 `i`；成功 errno=0 |
| 中断方法 | `Tgkill`：输入 `iii`（tgid、tid、signo），输出 `i`（errno） |
| `t` | 原 mmap 参数中的 FD 标识，不增加请求序号 |
| `h` | D-Bus 库附带的 FD，接收方取得独立所有权 |
| 串行关系 | 原 syscallThreadMu 保证交付与下一次 mmap 对应 |
| 接收槽 | 仅一个待用 FD；请求成功或失败均消费对应 FD |

```mermaid
flowchart LR
    Call["交付 FD"] --> Result{"结果明确？"}
    Result -->|"成功"| Mmap["提交原 mmap 请求"]
    Result -->|"超时 / 断线 / 错误 / EBUSY"| Close["关闭不确定链，清理 FD"]
    Close --> Wake["唤醒原等待者"]
```

未知结果不盲重试。原 mmap/munmap/mprotect 的布局、寄存器和 futex 不变；没有独立 courier、单字节标记或第三个引导 FD。AMS 绑定继续管理生命周期。

Tgkill 保留原始参数和 errno，SIGKILL 不等待会终结接收方的回复。此处与缓存共享原生连接，均使用上游公开 godbus/zbus API；不 fork/patch 库。

验收覆盖缓存流量竞争、交付延迟、错误后的顺序、FD 所有权、EINTR、断线和死亡唤醒。

此连接只交付 Sandbox 的 executor 角色。probe 使用 IProbe 的固定 FD 探测，没有控制/缓存 D-Bus。空闲 executor 沿用同一连接与原序列，不新增 reset/clear/epoch 方法。
