# AIDL 职责

[总览](target-architecture.md) · [身份与权限](process-boundaries.md) · [内存探测](startup-memory.md)

**Binder 只授予具体职责需要的能力。Sandbox 没有向 Supervisor 注册或管理进程的接口。**

```mermaid
flowchart TB
    Client["UI / runsc"] --> Public["ISupervisor / IContainer / IExecSession"]
    Public --> Sup["Supervisor"]
    Sup -->|"固定角色 endpoint"| S["ISentry"]
    Sup -->|"固定角色 endpoint"| G["IGofer"]
    Sup -->|"仅 DBT 引导与线程"| W["ISandbox"]
    Sup -."角色扩展".-> GPU["GPU 的专用 endpoint"]
    S -->|"仅当前容器"| Host["ISentryHost"]
    S --> Platform["IHostPlatform · 一次性结果"]
    Platform --> P["IMemoryProbe · 工具 endpoint"]
    S <-->|"原版队列 / 本容器 D-Bus"| W
    S <-->|"LISAFS"| G
```

| 接口 | 调用者 → 提供者 | 目标职责 |
|---|---|---|
| ISupervisor | UI/runsc → Supervisor | 创建、获取、枚举容器；运行进程观测与管理 |
| IContainer / IExecSession | 客户端 → 可信控制端 | 生命周期、exec、状态、退出订阅 |
| ISentry | Supervisor → sentry | 只读启动描述；一次初始化、start/pause/resume/signal/exec/stop；重连管理通道 |
| IGofer | 可信控制端 → gofer | 只读启动描述；文件服务资源引导、attachMounts、stop |
| ISandbox | 可信控制端 → Sandbox | attach(执行配置、memory FD、control FD)、createThread、startThread、detach |
| ISentryHost | sentry → Supervisor | 固定容器的 spawnGofer / spawnAddressSpace / containerExited |
| IHostPlatform | 可信 sentry → Supervisor | resolveMemoryBackend(sampleMemfd)；全局合并并缓存结果 |
| IMemoryProbe | Supervisor → 临时工具进程 | testSharedFile(PFD)；固定 4KiB，返回 errno |
| GPU endpoint | 可信服务或受限数据客户端 → GPU 角色 | 方法与传输协议按具体 GPU 功能设计；不提前暴露通用管理能力 |

SystemService 在出生时按固定角色直接返回 ISentry/IGofer/未来 GPU endpoint；不返回无类型 role()，不在运行中换角色。初始化只交付尚未建立的运行资源和必要通道，不再传 workerId/containerId 等已有身份副本。

```mermaid
sequenceDiagram
    participant K as Supervisor
    participant A as AMS
    participant W as Sandbox
    participant S as 可信 sentry
    K->>K: 创建固定启动记录
    K->>A: 按记录绑定 Sandbox
    A-->>K: ServiceConnection + ISandbox
    K->>K: 关联到自己创建的记录
    K->>W: attach 执行配置和两个引导 FD
    W-->>K: 原执行端 Ready 数据
    K-->>S: 子进程 endpoint 与绑定所需信息
    S->>A: 接续重要绑定
```

Sandbox 不接收 IWorkerRegistry、ISupervisor、ISentryHost 或 IHostPlatform，不实现 register 或身份修改方法。Ready 的 PID/TID 是执行协商数据，不是管理授权证明。Kotlin 接续运行 Worker 的组件信息不传入 Go/Rust，不用于缓存或探测。

认养入口仅用于可信 system 恢复管理连接；Sandbox 执行实例保持原样。Supervisor 从可信 sentry 恢复其现有子进程引用，接续 AMS 保活绑定并核对原 Binder，不把 Sandbox 的自报身份当成重建管理关系的依据。

AIDL 不承载缓存访问或逐指令执行；缓存使用原生 D-Bus，执行使用原版 systrap。所有资源有明确创建者、交接点和关闭责任，不设旧接口兼容层。

`attachMounts` 一次性交付固定挂载源与 LISAFS FD。`MountSpec` 的 `hostUDS`、`hostFifo` 来自可信 OCI 配置，沿用上游 `none/open/create/all`（UDS）和 `none/open`（FIFO）；默认 `none`。Sandbox 不接收此文件服务引导接口。
