# 分类型 AIDL

[数据类型](aidl-types.md) · [角色](process-roles.md) · [身份](process-boundaries.md) · [生命周期](process-lifecycle.md)

```mermaid
flowchart TB
    Client["UI / runsc"] --> Sup["ISupervisor / IContainer / IExecSession"]
    Sup --> SM["SystemManager"]
    Sup --> BM["SandboxManager"]
    SM --> SS["SystemService"]
    BM --> BS["SandboxService"]
    SS --> S["ISentry"]
    SS --> G["IGofer"]
    BS --> E["IExecutor"]
    BS --> P["IProbe"]
    S --> H["ISentryHost · 仅当前容器"]
    S --> HP["IHostPlatform · 仅内存后端结果"]
```

| 接口 | 调用者 → 提供者 | 目标方法 |
|---|---|---|
| ISupervisor | UI/runsc → Supervisor | 容器创建/获取/枚举；listSystems/listSandboxes；stopSystem(SystemId)/stopSandbox(SandboxId) |
| IContainer/IExecSession | 客户端 → 可信控制端 | start/exec、信号、暂停/恢复、状态、退出订阅、删除 |
| ISentry | Supervisor → sentry | describeProcess → SentryDescription；initialize 一次；reconnectHost；children → SentryChildren；trimIdleExecutors；原运行控制/exec/状态/stop；releaseGofer(SystemId)/releaseExecutor(SandboxId) |
| IGofer | 可信控制端 → gofer | describeProcess → GoferDescription；attachMounts 一次；stop |
| IExecutor | 管理端/sentry → executor | attach(ExecutorBootstrap, memoryFD, controlFD) → ExecutorReady；createThread/startThread；stop |
| IProbe | Supervisor → probe | testSharedFile(PFD) → errno；stop |
| ISentryHost | sentry → Supervisor | spawnGofer → GoferBinding；spawnAddressSpace → ExecutorBinding；containerExited |
| IHostPlatform | 可信 sentry → Supervisor | resolveMemoryBackend(sampleMemfd) → 已验证结果 |
| GPU | 随 GPU 功能裁定 | 后续专用接口，只属于 System |

SystemInfo/SandboxInfo、SystemId/SandboxId与两类启动描述分别生成Parcelable。SentryChildren含可空的唯一GoferBinding和ExecutorSnapshot[]；快照内固定引用为ExecutorBinding，usage取sentry当前活跃/清理/空闲/退役状态。字段以 [类型契约](aidl-types.md) 为准；状态不逐次上报或持久化。trimIdleExecutors只退役空闲实例，见 [组件压力流程](executor-reuse.md)。

```mermaid
sequenceDiagram
    participant C as Supervisor
    participant M as SandboxManager
    participant A as AMS
    participant S as SandboxService
    C->>M: launchExecutor 或 launchProbe
    M->>M: 创建 Sandbox 专属记录
    M->>A: 绑定 Sandbox 组件
    A->>S: 首次 onBind(SandboxLaunch)
    S->>S: 冻结唯一 Sandbox 角色
    S-->>M: IExecutor 或 IProbe
```

IExecutor 的 attach 只执行一次，不重复传身份或线程出生配置。ExecutorBootstrap 只给该角色所需执行资源；stop 终止自身。stub 复用不再次 attach，不新增 prepare/cancel/reset，也不改变角色。

IProbe 一次操作最多测试 memfd/普通文件两个候选：每次一个原 FD、固定 4KiB、关闭接收 FD。无路径/地址/任意大小/回调/管理 Binder；stop 仅结束自身。Sandbox 不接收 ISupervisor/ISentryHost/IHostPlatform，也不自注册。

SystemService 直接返回 ISentry/IGofer，SandboxService 直接返回 IExecutor/IProbe；无通用 ISystem/ISandbox 命令包装。AIDL 只用于管理和引导，执行/缓存走原 systrap 与 native D-Bus；probe 不获得这些连接。文件元数据由 Sentry 本地扩展访问 DB；Gofer 无 DB 引导，删除 GoferBootstrap/initialize，文件源仍通过原 attachMounts 一次交付。此调整按已批准元数据方案实施。
