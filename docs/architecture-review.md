# Worker 重构实施计划

[总 review](target-review.md) · [架构图](target-architecture.md) · [实施步骤](implementation-review.md) · [清理](cleanup-files.md)

**从统一 Worker 领域设计身份、接口、存储和生命周期，不合并旧管理器后保留两套分支。review 后实施；部署卸载重装，不做迁移。**

```mermaid
flowchart TB
    Sup["Supervisor"] --> Manager["WorkerManager"]
    Manager --> Pool["一个普通 Service 组件池"]
    Pool --> W["WorkerService / IWorker"]
    W --> Roles["类型明确的角色 endpoint"]
    Roles --> S["sentry / 一个容器"]
    Roles --> G["gofer / 一个 sentry"]
    Roles --> E["executor / 一个 sentry"]
    Roles -.-> GPU["后续角色"]
```

| 设计范围 | 交付 |
|---|---|
| 公共领域 | WorkerId、RoleKey、共同WorkerLaunch/Connection、WorkerDescription/Ref/Info；类型明确的角色参数与接口适配 |
| 角色实现 | RoleFactory接口提供元数据/创建/业务适配，AutoService注册，ServiceLoader缓存全部Factory；真实Role持Context与资源，DB按业务选择 |
| 管理 | 一个 WorkerManager 和组件池，统一占用/启动/认养/停止/回收；初始化动作由角色调用者注入 |
| AIDL | IWorker.connect/stop；专属 ISentry/IGofer/IExecutor；无自注册、万能命令或 executor 管理回调 |
| 存储 | Supervisor的公共worker/启动快照与容器关系表；存储实现不进入Role，新增角色无需DAO或Room实体 |
| 模块 / KSP | workers 模块/包；普通 WorkerServiceGroup，共享上限512槽；KSP 不生成 isolated 能力 |
| 内存 | systrap/guest/tmpfs 普通 memfd；缓存 sealed memfd；无探测/磁盘降级/ashmem 特例 |
| 安全 | 仅 a64-exec-* 轻量过滤；性能冲突减弱或取消新增过滤，明确最终策略；接受同 UID 风险 |
| 恢复 / stub | 原 Binder + 固定出生匹配；BOOT_COUNT；一个 gofer、多个 executor，idle上限1 |
| 工程收尾 | 冷生成、彻底清理、协程/质量门；整体完成后统一验收 |

新增GPU提供自己的Role/业务协议及AutoService标注的Factory；自动进入共同Worker生命周期，专属业务是否需要存储按功能设计。注册使用标准SPI，角色扩展不增加Android组件组或独立动态插件加载体系。

```mermaid
flowchart LR
    Review["review"] --> Contract["身份 / 类型 / schema / AIDL"]
    Contract --> Workers["Service / 角色 / 管理链"]
    Workers --> Life["恢复 / 退出 / 池压力"]
    Life --> Memory["memfd / 删除兼容链"]
    Memory --> Filter["执行线程 seccomp"]
    Filter --> Clean["生成物 / 全部文档 / 冷构建"]
    Clean --> Verify["卸载重装 / 差分 / 性能 / baseline"]
```

开发阶段允许针对性测试与构建，整体完成前不运行完整 baseline。每一阶段检查失败/取消和资源所有权，不能只验证 happy path。

| 固定边界 | 目标 |
|---|---|
| 协议 | 原 systrap ABI、队列、futex、映射顺序；LISAFS 完整保留上游 |
| 文件元数据 | Sentry 可选树外扩展直接访问 DB；原 VFS helper；宿主数据操作保留真实错误 |
| 静态资源 | 统一 Resources；APK assets API / 同源 embed；/sys/kernel/x64loader 独立只读 guest tmpfs，绝无宿主载荷副本 |
| rootfs / 缓存 | 无根 COW；/var/cache/x64loader 普通 rootfs；native缓存按容器业务分区，Ledger/CacheUpdated 与内容解耦 |
| 兼容 | statx/membarrier/零 flags I/O 保留；去掉 memfd 降级不意味着 Android 策略消失 |
| 验收 | arm64；全255至少229 PASS，历史通过项零回退；同时与上一冻结通过集合对照，避免丢失已有提升 |
| 限制 | TTY 暂不做、48TiB MapFixed 不支持、实验io_uring/nftables关闭；无72小时或未授权x64 |

gVisor 只撤销属于本产品内存降级的接入，不删除上游通用能力或 AMS/DBT/元数据所需接缝；差分单独审计、分别提交。性能目标与 [DBT优化](dbt-optimization.md)一致，额外报告 seccomp 和移除启动探测的实际成本，不预先宣称零开销。
