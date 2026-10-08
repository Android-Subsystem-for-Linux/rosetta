# 进程与角色类型

[总览](target-architecture.md) · [AIDL](aidl-architecture.md) · [模块](module-layout.md)

```mermaid
flowchart LR
    SL["SystemLaunch<br/>SystemId + Sentry/Gofer 参数"] --> SM["SystemManager"]
    SM --> SS["SystemService"]
    SS --> S["SentryRole / ISentry"]
    SS --> G["GoferRole / IGofer"]
    BL["SandboxLaunch<br/>SandboxId + Executor/Probe 参数"] --> BM["SandboxManager"]
    BM --> BS["SandboxService"]
    BS --> E["ExecutorRole / IExecutor"]
    BS --> P["ProbeRole / IProbe"]
```

| 启动类型 | 配置 | 固定归属 | 原生装载 |
|---|---|---|---|
| SystemLaunch.Sentry | 容器 OCI 配置 | ContainerId | Go / gVisor / 缓存 / 树外元数据扩展 |
| SystemLaunch.Gofer | 所属 sentry；一次文件服务引导 | SentryId（属于 SystemId） | Go / 上游 LISAFS |
| SandboxLaunch.Executor | 原生线程等出生配置 | SentryId | a64shim / UniFFI 所需 JNA |
| SandboxLaunch.Probe | 固定探测操作 | OperationId | JNA / 系统 libc |

SystemId 与 SandboxId 是不同的 Kotlin/Parcelable 类型，分别标识一次宿主进程出生，重新创建生成新 ID。文中 SentryId 就是 sentry 的 SystemId，不新增另一套出生 ID。两套 Launch 各自为封闭类型，角色参数放在各自的 Sentry/Gofer/Executor/Probe 分支中；不另包一层通用配置对象。启动类型直接区分角色，不另传重复的 role/processKind/requestId 字段。FD 由角色方法交付，不放 Intent。

SystemManager 只有 launchSentry/launchGofer 等 System 方法；SandboxManager 只有 launchExecutor/launchProbe 等 Sandbox 方法。Service 各自只解析所属家族的启动类型，错误类型拒绝；不存在先解析所有角色再推导宿主的通用路由。

```mermaid
flowchart TB
    Bind["首次 onBind：冻结该家族启动描述"] --> Role["创建唯一角色对象"]
    Role --> Endpoint["返回角色专用 Binder"]
    Endpoint --> Init["角色调用时才初始化所需原生资源"]
    Init --> Life["同角色一直存活至退出"]
```

两个 Service 壳只管出生、固定角色和退出。只服务某个角色的逻辑放在该角色类内部；可共享的仅限机械性绑定/死亡处理工具。公共字段、companion object 和静态工厂不提前初始化 Go/Rust/全部角色；probe 不实例化 Executor，也不调用 UniFFI。

KSP 分别生成 System/Sandbox 组件集合，API26 起使用 bindService；executor/probe 共用 Sandbox 集合，互相不复用活进程。角色变化必须先终结旧实例，之后重新出生。Android 会向后续绑定者复用首次返回的 Binder，不能用修改 Intent extras 切换角色。[绑定规则](https://developer.android.com/develop/background-work/services/bound-services)

新增 GPU 时仅扩展 SystemLaunch、SystemRole、SystemManager 和其专用 endpoint/角色记录；不提前引入任意字符串角色或通用调用总线。实际原生装载以进程 maps 验证。
