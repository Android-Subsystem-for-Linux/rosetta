# 目标架构 · 实施计划

[本轮已批准范围：一次性总 review](target-review.md)。

**本稿已通过review，按目标实施。本稿重做进程领域、数据库、接口和生命周期；实施交付以本稿和专题契约为准。新架构卸载重装，从空库开始，不做迁移或兼容过渡。**

| 必须彻底删除的产品抽象 | 目标替代 |
|---|---|
| workers 表、WorkerRow/WorkerBindings、WorkerIdentity/WorkerLease/SpawnParams | System 与 Sandbox 各自的记录、ID、启动类型、管理器和绑定引用 |
| listWorkers/killWorker、通用 childBindings/releaseChild、跨宿主角色路由 | 分类型管理接口；sentry 分别持有 gofer 与 executor 引用 |
| workers 模块/包名、Go 角色的 Worker 对象及生成残留 | [模块与命名](module-layout.md) 中的完整替换 |
| 独立 MemoryProbeService、ISandbox/IMemoryProbe、probe Client 集合、旧方案正文 | Sandbox 的 ProbeRole/IProbe；一个进行中操作与已完成结果 |

完整删除范围见 [清理清单](cleanup-files.md)。TTY 降级暂不做。

[Guest 身份与统一宿主文件元数据](guest-identity-review.md)是本计划的补充 review：完整 DB 外挂与默认 PRoot 式直接宿主文件访问已裁定；无 root overlay/COW，独立 tmpfs 不入 DB。Sentry 直连 DB 的可选树外扩展、最小 VFS 钩子与生命周期按本轮总 review 实施；LISAFS 协议保持上游。宿主信息来源出现真实缺口时单独提交裁定。

```mermaid
flowchart TB
    Sup["Supervisor · Kotlin / 唯一 FGS"] --> SM["SystemManager"]
    Sup --> BM["SandboxManager"]
    SM --> Sys["SystemService<br/>SystemLaunch / SystemId / systems"]
    BM --> Box["SandboxService<br/>SandboxLaunch / SandboxId / sandboxes"]
    Sys --> S["sentry"]
    Sys --> G["gofer"]
    Sys -.-> GPU["未来 gpu"]
    Box --> E["executor"]
    Box --> P["probe"]
    S --> Pool["本 sentry 的 stub 池<br/>活跃 / 清理 / 空闲，上限 1"]
    Pool --> E
```

| review 重点 | 具体选择 | 详图 |
|---|---|---|
| 进程领域 | 两套封闭角色类型；出生后固定；复用只发生于原 executor 实例 | [总览](target-architecture.md)、[角色](process-roles.md) |
| 数据模型 | systems/sandboxes 管进程；sentries/gofers/executors/probes 四张窄表管各自归属与参数；同一个 rosetta.db | [表与关系](process-records.md)、[数据库](supervisor-database.md) |
| 管理与 AIDL | 两个管理器、两组组件、专用 endpoint；公开枚举/停止也区分两类进程 | [Supervisor](supervisor-kotlin.md)、[AIDL](aidl-architecture.md)、[数据类型](aidl-types.md) |
| 空闲 stub | sentry 原 subprocess 池；同容器、同平台、原 unmap/context 释放；空闲仍占组件；初始上限 1 | [复用](executor-reuse.md) |
| 恢复与退出 | 认养原 sentry，再分别接续 gofer 和活跃/空闲 executor；probe 清理后重试；死亡后释放组件 | [生命周期](process-lifecycle.md) |
| 工程收尾 | 模块/包/生成物/UI/runsc/测试一起改；无旧兼容入口或双模型 | [模块](module-layout.md)、[交付](implementation-review.md) |

```mermaid
flowchart LR
    Review["本计划 review"] --> Model["类型 / 表 / 两类管理器"]
    Model --> Roles["角色启动 / AIDL / probe"]
    Roles --> Life["恢复 / 退出 / stub 池"]
    Life --> Clean["移除旧模型与生成残留"]
    Clean --> Verify["卸载重装 / 定点 / 性能 / 全部 baseline"]
```

实施顺序与检查点见 [交付](implementation-review.md)；共享FD的完整范围见 [内存文件](memory-files.md)，DBT机制见 [执行](dbt-execution.md)、[一致性](dbt-consistency.md) 与 [优化](dbt-optimization.md)。按本稿与专题契约实施。

| 保留的边界 | 目标 |
|---|---|
| 原生协议 | 原 systrap 布局、消息、队列、寄存器、futex；不扩展内核/MM 或写入协调 |
| 运行资源 | [x64loader assets-only](runtime-assets.md)：运行时 API 读取、独立 guest tmpfs、装载后只读；无宿主解包、目录副本或资源 bind |
| 缓存 | 按容器隔离；a64shim 调用 Ledger 获取完整账本、接收 Sentry 的 CacheUpdated；内容 Load/Store 与辅助 Remove 由 Sentry 提供；Load 原内容 FD + offset/length；配置同步专题已批准；反向 CacheUpdated 纳入[统一 ExecutorControl](executor-control.md)，与 Tgkill、DeliverMappingFd 共对象共接口 |
| 内存后端 | 真实 memfd 跨 isolated 写回探测；必要时普通文件 FD + unlink；Store 内容使用 ASharedMemory |
| 兼容与限制 | 保留 statx/membarrier/零 flags I/O 兼容；TTY 降级暂缓，48TiB MapFixed 不支持，io_uring/nftables 不启用 |
| 验收 | arm64；全部 255，至少 229 PASS，原 231 项逐项零回退；不做 72 小时验证 |

收益来自减少 AMS/ART/原生引导次数。不会预先宣称 wait/sigstop 已提速；命中池仍有 gVisor task 创建、映射和调度成本，需分阶段测量。
