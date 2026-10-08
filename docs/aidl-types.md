# AIDL 数据类型

[接口](aidl-architecture.md) · [进程记录](process-records.md) · [角色](process-roles.md)

**管理身份与执行资源分开。SystemId/SandboxId 类型不同；SentryId 指 sentry 的 SystemId。**

```mermaid
flowchart LR
    SL["SystemLaunch<br/>Sentry / Gofer"] --> SI["SystemId"]
    BL["SandboxLaunch<br/>Executor / Probe"] --> BI["SandboxId"]
    GB["GoferBinding"] --> SL
    GB --> G["IGofer"]
    EB["ExecutorBinding"] --> BL
    EB --> E["IExecutor"]
    Snap["ExecutorSnapshot<br/>固定 binding + 当前 usage"] --> EB
```

| 启动分支 | 必填内容 |
|---|---|
| SystemLaunch.Sentry | SystemId、ContainerId、固定 specJson |
| SystemLaunch.Gofer | SystemId、ownerSentryId |
| SandboxLaunch.Executor | SandboxId、ownerSentryId、nativeThreads |
| SandboxLaunch.Probe | SandboxId、OperationId；测试大小固定4KiB |

Launch 无额外 requestId/processKind，角色从所属分支确定。SystemRole/SandboxRole 只用于各自记录、展示和匹配，不是通用路由。一次资源引导不再传启动身份。

| 引导/结果 | 内容与用途 |
|---|---|
| SentryBootstrap | cacheRoot、dbFile、可用的已验证MemoryBackend（未探测时为空）；cache 与树外文件元数据扩展复用 dbFile；管理引用仅ISentryHost/IHostPlatform |
| Gofer 文件服务 | 无 DB Bootstrap；固定文件源及原 LISAFS FD 通过 attachMounts 一次交付 |
| ExecutorBootstrap | 原stub边界、队列/Context/栈布局、MemoryFile标识与偏移、容量要求、HWCAP、调度参数；原协议资源 |
| ExecutorReady | capacity、宿主pid、syscallTid；仅执行协商/诊断 |
| SentryDescription | SystemId、processToken、ContainerId、可信宿主pid/uid |
| GoferDescription | SystemId、processToken、ownerSentryId、可信宿主pid/uid |
| SentryState | 容器状态/退出码、已协商容量、已验证MemoryBackend；运行结果，不重设身份 |

Sentry首启先加载自己的Go角色；没有已验证后端时创建真实memfd样本，通过IHostPlatform完成probe，再创建跨isolated的MemoryFile。已有结果直接复用，避免引导与样本来源相互依赖。

出生线程配置来自Executor Launch，Bootstrap不能重配它。原窗口/共享布局沿上游协议协商，PID/TID不成为管理权限。FD通过Binder单独交付；不持久化FD、原生堆指针或Binder引用。

| 管理返回值 | 内容 |
|---|---|
| GoferBinding | SystemLaunch.Gofer、组件、专用IGofer；ID从launch取得 |
| ExecutorBinding | SandboxLaunch.Executor、组件、专用IExecutor、ExecutorReady |
| ExecutorSnapshot | ExecutorBinding + 当前Active/Cleaning/Idle/Retiring；由可信sentry构造 |
| SentryChildren | 可空的唯一GoferBinding与ExecutorSnapshot[] |
| SystemInfo | SystemId、本家族角色、组件/生死状态及专属归属摘要 |
| SandboxInfo | SandboxId、本家族角色、组件/生死状态；executor使用状态按需从sentry取，probe展示操作归属 |

绑定记录身份固定，usage是查询快照，不参与启动、认养或授权。Supervisor枚举不逐次写入stub状态；System与Sandbox的公开返回类型没有共同万能Info。Binder序列化保留专用接口引用，生成代码不以裸Binder加role字符串分发。
