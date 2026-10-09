# 目标方案 · review 入口

**Supervisor / Worker 两层架构；统一普通应用 UID；executor 执行线程 seccomp；内存文件直接使用 memfd。实施以本稿及专题契约为准，review 后再开发。**

```mermaid
flowchart TB
    Sup["Supervisor / Kotlin / Room"] --> WM["WorkerManager / 一个组件池"]
    WM --> W["WorkerService / 固定角色"]
    W --> S["sentry"]
    W --> G["gofer"]
    W --> E["executor"]
    W -.-> GPU["未来 gpu"]
    S <-->|"上游 LISAFS"| G
    S <-->|"原 systrap / native D-Bus"| E
    E --> Sec["a64-exec-* seccomp"]
    S --> DB[("同一 rosetta.db")]
```

| review 项 | 目标设计 | 详细契约 |
|---|---|---|
| 进程与角色 | 一个Worker宿主/管理链；RoleFactory接口 + AutoService/ServiceLoader枚举并缓存Factory；按RoleKey创建唯一Role，Role带Context且可按业务使用DB | [Role框架](worker-role-framework.md)、[启动](process-roles.md) |
| 组件 / KSP | 单个普通 Service 组件池，上限固定512；KSP 只生成子类、索引和非导出 manifest，不理解角色或安全策略 | [模块与生成](module-layout.md) |
| 管理与接口 | IWorker 只处理共同连接/自终止；业务接口由该Role适配为类型明确的ISentry/IGofer/IExecutor；不自注册、不传管理 Binder 给 executor | [AIDL](aidl-architecture.md)、[完整类型](aidl-types.md) |
| 数据模型 | Supervisor的workers记录生死与启动参数JSON；Factory提供KSerializer，kotlinx.serialization编解码，Parcelable仅用于IPC；容器专属表记录关系，同一Room/sqlite-framework为后端 | [表结构](process-records.md) |
| 协程与恢复 | 单条管理链、短事务、Mutex；外层同步入口才 runBlocking；按原 Binder/出生令牌认养，BOOT_COUNT 处理设备重启 | [管理链](supervisor-kotlin.md)、[生命周期](process-lifecycle.md) |
| stub | 原 sentry 的 available 池，空闲上限 1；借出/归还不调 Binder、不写 Room；统一池压力只退役 idle | [复用](executor-reuse.md) |
| executor 安全 | 接受安全性下降；只给 a64-exec-* 增加轻量拒绝过滤，性能冲突时减弱或取消；ART/Binder、D-Bus/cache 和映射服务线程保持正常能力 | [seccomp](executor-security.md) |
| 内存文件 | 普通 memfd 承载 systrap/guest/tmpfs；Store 使用 sealed memfd；Load 返回已有原 FD 与逻辑长度 | [内存](memory-files.md)、[缓存 FD](cache-fd.md) |
| 清理与交付 | 删除 System/Sandbox、isolated、probe、普通文件降级、ashmem 适配和生成残留；卸载重装，无数据迁移 | [清理清单](cleanup-files.md)、[实施顺序](implementation-review.md) |

512 是所有角色共用的编译期组件上限，不是同时启动数量或角色配额。新增GPU实现自己的Role、业务功能及AutoService标注的Factory，自动进入共同Worker框架；不要求新增Room表，不改中央注册/分派或组件组。

## 安全边界

```mermaid
flowchart LR
    Guest["guest syscall"] --> DBT["DBT 交接"]
    DBT --> Kernel["gVisor 虚拟 syscall / VFS"]
    Native["执行线程的宿主 syscall"] --> BPF["seccomp 数字参数过滤"]
    BPF --> Host["Android 宿主内核"]
```

同 UID Worker 共享 App 的文件权限和应用权限。seccomp 不过滤路径字符串或 Binder 业务目标，不能保护同进程内存；ART 与辅助线程不纳入新增过滤。DBT/native 被攻破后的 App 数据、跨容器和同 UID 进程隔离不作安全保证。缓存分区与 AIDL 引用是业务边界，不能宣传为内核隔离。

过滤强度按性能测量决定，初始仅拒绝少量危险调用；冲突时安全让步，可减弱或取消新增过滤。选定需安装策略时，在执行线程初始化完成、发布可启动TID之前安装，复用不叠加；安装错误不能静默冒充性能降级。具体规则、错误语义和性能验证见[安全专题](executor-security.md)。

## 文件、资源与协议契约

| 领域 | 目标 |
|---|---|
| 原 systrap | 消息、寄存器、Context、队列、futex 和映射顺序不变；执行线程过滤由 a64shim 安装，不修改上游 stub 的过滤或 ABI |
| 缓存 | Ledger 全量，CacheUpdated 增量；Load/Store 内容，Remove 辅助删除；配置不用 FD/JSON；反向三方法共用 ExecutorControl |
| x64loader / 外部配置 | Resources 唯一业务入口；APK assets API / standalone 同源 embed 显式选择；XML/文本独立资源；assets 只进入内存和独立只读 guest tmpfs |
| 资源路径 | /sys/kernel/x64loader 保留 assets 原树；挂载前在 guest sysfs 准备节点；/var/cache/x64loader 普通 rootfs，无特殊处理 |
| rootfs | 原宿主文件通过 Gofer 直接操作，无根 overlay/COW 或权限失败后的复制 |
| 虚拟元数据 | Sentry 可选树外扩展直接访问 DB；file_inodes + file_xattrs；无扩展走原逻辑，扩展错误不写真实属性；[钩子](file-metadata-extension.md)仅在 gofer VFS 客户端边界 |
| 宿主权限信息 | 使用真实 owner、OCI readonly 和原 Statx 已报告的限制；不保证识别全部宿主只读 bind/SELinux 限制，实际 I/O 保留宿主错误；LISAFS 不扩展 |
| inode 生命周期 | container/dev/ino；确认新建重置、hardlink 共享、最后删除/覆盖成功退役、打开 FD 保留内存状态；外部绕行保留 Samba/fakeroot 同类限制 |
| Android 兼容 | statx、membarrier、零 flags I/O 的独立兼容保留；普通应用进程仍受 Android 原有策略约束 |

宿主兼容按[统一框架](host-compatibility-framework.md)实施：gVisor 树内 `pkg/hostcompat` 提供同名 API，Android/Linux 的许可、能力和等价回退集中管理；迁入已有 statx、向量 I/O、membarrier 兼容，并接入 [openat2](openat2-compatibility-review.md)。上层只保留必要调用接入，上游能力对象和优化保持。完成定点验证后再运行最终 baseline。

详细资源与元数据契约分别见[资源](runtime-assets.md)、[元数据](guest-identity-review.md)。不增加 generation/btime 校验、内核通知、逐 I/O SQL、宿主属性试写或旧目录迁移。

```mermaid
flowchart LR
    Review["review"] --> Model["统一 Worker / Room / AIDL"]
    Model --> Memory["memfd / 删除兼容链"]
    Memory --> Security["执行线程过滤 / 定点验证"]
    Security --> Quality["冷构建 / qualityCheck / 清理"]
    Quality --> Install["卸载重装 / 冻结同一产物"]
    Install --> Verify["差分 / 性能 / 全部255 baseline"]
```

开发期间仅针对性编译与验证；整体完成后统一完整 baseline，至少229/255、历史通过项同输入逐项零回退。性能测 seccomp on/off、首次出生/池命中、缓存并发、最慢 case；不做72小时，不扩大超时掩盖失败，不运行未授权 x64。
