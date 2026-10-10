# 缓存目录与映射 FD 优化 review

[文档目录](../README.md) · [总架构图](../architecture/overview.md#sigstop--unix-datagram-优化-review) · [同步边界](../ipc/replication.md) · [映射设计与参数](../ipc/mapping-files.md)

**优化既有 hosted / a64shim 和缓存实现，不修改 gVisor 树内。空闲 stub 上限为 4；完成定点验证后冻结新产物，复验失败项与完整 255 baseline。**

## 目标与结构

```mermaid
flowchart TB
    Map["映射关联<br/>FileKey / 实际访问模式 / 已确认交付"] --> Files["FilesUpdated<br/>首次与必要变化才交付"]
    Cache["缓存目录<br/>共享全量 / 稀疏净变化"] --> Caches["Ledger / CachesUpdated"]
    Files --> Bus["现有同一 D-Bus 连接<br/>业务状态、锁、调度各自独立"]
    Caches --> Bus
    Bus --> Verify["API26/36 定点正确性与性能"]
    Verify --> Pool["空闲池上限 4"]
    Pool --> Freeze["冻结新产物 / 失败项复验"]
    Freeze --> Baseline["完整255 / Jobs2 / 每目标600秒"]
```

映射按现有 File/DataFD 与 MapFile 引用约定复用资源，不精确镜像宿主 FD 表。缓存的后台推送、重新 Ledger 与 miss 策略独立；不引入泛型 Stream、ReplicaState、公共 FD 注册框架或万能 RPC。

## 验收目标

| 领域 | 目标 |
|---|---|
| sigstop | 测 fork/信号/回收吞吐，减少重复出生与初始化；保留原循环与完整 5 项 |
| Unix datagram | 去除随映射次数增长的 FD 交付；保留全部 648 子项、内存碎片工作量与原测试等待 |
| 缓存与空闲池 | 验证共享快照、稀疏净变化、发送引用与四实例复用，分别记录 PSS/FD 和生命周期成本 |

[调研与测量证据](../../.tools/handoffs/slow-cases-20261010/analysis.md)和[源码依据](../../.tools/handoffs/slow-cases-20261010/state-sync-research.md)独立保存；绑定各自产物，不互转成绩，不给各因素未经测量的耗时比例。

优化目标：两个完整目标在 Jobs2 下各不超过 480 秒，留出 120 秒余量。正式限制仍为 600 秒、原 ELF、完整子项；Unix datagram 约 86.4 秒原测试等待不变。

## 实施顺序

| 顺序 | 工作 | 完成条件 |
|---|---|---|
| 1 | 树外文件关联及真实 FD 定点反例 | 同数字复用、RO→RW、引用与别名语义正确，不修改提供者 |
| 2 | FilesUpdated、原 hosted MapFile 接入、引导条目与回收 | 已确认稳定资源不重复交付；真实 mmap 错误保留 |
| 3 | 删除单次交付、待用槽与 inode 合并实际 FD | 只有一条产品映射路径；底层内容别名仍正确 |
| 4 | 独立优化缓存快照、变化合并和 pending Load 引用；改名 CachesUpdated | 没有每连接全表基线副本，不新增公共框架 |
| 5 | 质量检查、API26/36 实际 Worker 与原 ELF 定点 | 报告确切修改范围、指纹、耗时及残余问题 |
| 6 | 空闲池上限 4、同产物定点与 baseline | 绑定新产物，复验失败项，再运行完整 255；与历史通过集合逐项对照 |

## 具体修改范围

### 映射关联

| 文件 | 具体修改 |
|---|---|
| `core/pkg/hosted/files/table.go`（新增） | 每 executor 的 FileKey、资源编号/访问模式/确认状态、映射区间与 simplelru 闲置索引；淘汰决策由 Sentry 单方管理，专用实现留在 Table 所在文件 |
| `core/pkg/hosted/files/table_test.go`（新增） | 使用真实 dup/dup3/FD 复用验证身份与权限；区间和失败反例 |
| `core/go.mod`、必要的 `core/go.sum` | 将已有 google/btree v1.1.2 改为 direct；新增直接依赖 github.com/hashicorp/golang-lru/v2 v2.0.7，用于 simplelru，校验和已在 go.sum；不升级其他依赖或修改构建链 |
| `core/pkg/hosted/host/host.go` | Attachment 的文件表、冷路径交付与关闭；按 sentry 生命期分配不复用资源编号 |
| `core/pkg/hosted/control/control.go`、`control_test.go` | 具名 FilesUpdated 及标准 FD 批次；移除 DeliverMappingFD；缓存发送保持独立 |
| `core/pkg/sentry/platform/systrap/subprocess.go` | 仅 hosted MapFile 分支传入原 File/DataFD/权限；原非 hosted 路径保留 |
| `core/pkg/sentry/platform/systrap/stubhost_arm64.go` | 原 syscallThreadMu 内确认关联再提交原 mmap；成功回复后记使用量；Release 退役非引导引用；空闲池上限改为 4 |
| `core/pkg/hosted/proxy/proxy.go` | 引导使用同源 ExecutorBootstrap，包含 MemoryDescriptorID；详见[引导消息](../ipc/executor-bootstrap.md) |
| `workers/src/main/kotlin/com/github/rosetta/workers/SentryHostBinderAdapter.kt`、`parcel/ExecutorBootstrap.kt` | 包装并转交原 PB 引导消息，不复制字段，不改角色或管理链 |
| `a64shim/src/runtime/files.rs`（新增）、`mod.rs` | 本地关联表、实际 FD 引用、序号和原子更新；标准 OwnedFd/Arc，不添加通用状态机 |
| `a64shim/src/runtime/bootstrap.rs`、`engine.rs` | 引导关联和文件表生命周期；原暂停与执行策略不变 |
| `a64shim/src/runtime/sys.rs`、`memory.rs` | FilesUpdated、表查找；移除待用槽与逐映射 fstat；实际 FD 与内容别名身份分离，修正原 Arc 指针别名判断 |
| `core/cmd/control-probe/main.go`、`a64shim/probes/src/bin/control_probe.rs`、`a64shim/probes/src/production.rs` | 更新既有探针，覆盖原控制面、权限升级、同 inode 不同 FD、别名与失败回收 |

`third_party/gvisor` 不在修改范围。File/DataFD、Gofer 的 dup3、pgalloc、其他来源、LISAFS 与 systrap 共享协议保持现有实现。对现有提供者和一致性条件的论证详见[映射页](../ipc/mapping-files.md#复用为什么成立)。未知来源不自设 fallback；发现需扩项时先报告具体文件、必要性和影响。

### 缓存的独立优化

| 文件 | 具体修改 |
|---|---|
| `core/pkg/cache/feed.go`、`store.go` | 同修订共享不可变全量；每连接只保存触及 key 的 before/after 净变化，删除 maps.Clone 的完整基线副本 |
| `core/pkg/cache/store.go` | pending Load 复用已有 payload.acquire/release，持有到发送完成；正式文件仍按需打开 |
| `core/pkg/cache/server.go` | LoadResult 负责本次引用的发送完成/失败释放，保留 Ledger 回复与 Activate 边界 |
| `core/pkg/hosted/control/control.go` | CacheUpdated 改名 CachesUpdated；保留独立缓存后台发送、重试和重新 Ledger 策略 |
| `core/pkg/cache/feed_test.go`、`server_test.go`、`store_test.go` | 全量/推送交错、净变化抵消、晚到 ACK、发送期间落盘/淘汰/取消，FD 引用不提前释放 |
| `a64shim/src/runtime/sys.rs`、`cache.rs` | 接收方法改名 CachesUpdated；缓存 Ledger 维持自己的类型和失步恢复，不迁入公共框架 |
| `app/src/androidTest/java/com/github/rosetta/app/ExecutorPressureTest.kt` | 真实 Worker 启动、失败、复用与压力回收验证 |
| docs 的 architecture、ipc、runtime/memory、storage/cache、dbt/systrap、development 契约 | 同步目标图、参数、来源条件、所有权与清理范围 |

映射与缓存只新增上述 Go 直接依赖，不 fork、不复制源码、不添加多策略框架。PB 生成接入单独列在[引导消息页](../ipc/executor-bootstrap.md)。不新增 core/pkg/replica、core/pkg/fdref、runtime::{replica,resources}，不修改 KSP、角色/512 组件管理、Room、ISA/汇编、seccomp、assets、memfd 后端或暂停策略。部署卸载重装，无迁移；最终不保留旧协议名、兼容双轨或单次交付路径。

## 必须验证的反例

| 领域 | 反例与通过条件 |
|---|---|
| FD 复用 | 旧来源关闭，另一 File 对象获得同数字，必须先更新关联；Go 对象引用不能被当作保持源 FD 打开 |
| 同数字 RO→RW | 对同一文件 dup3 升级；权限来自实际固定后的 FD，首次写映射正确，稳定映射无重复查询或交付 |
| 同 inode 不同权限 | 实际 FD 分别保留，不能用只读 FD 替代可写 FD；相同内容的代码别名仍关联 |
| DBT 别名 | 多地址、不同打开描述、写保护故障和代码失效范围正确；不再依赖把实际 FD 去重为同一 Arc |
| 失败 mmap | 保留原 errno，不登记成功使用量；旧引用保守保留，随后续替换、unmap 或 Release 回收；已交付但未使用的资源可正常回收 |
| MAP_FIXED / 部分 unmap | 替换、拆分、匿名覆盖、跨多个资源与失败路径的使用量正确 |
| 回收 | 活跃超过 64 不淘汰；库回调同步、借出不误退役、重复归还不重复入表、容量淘汰及重新交付；Release/Purge/取消/部分接管失败与断连后引用归零 |
| 缓存 | Ledger/CachesUpdated 参数和原子性、访问零 RPC、同修订快照复用；pending Load 不 dup，发送完成前内容不关闭 |
| 产品边界 | qualityCheck --warning-mode fail；API26/36 实际 Worker、原控制面、完整现场、生命周期与 assets 来源分别验证 |

## 性能对照与验收

相同编译参数分别记录：原路径、文件关联与缓存优化、正式空闲池 4。绑定每份实际 APK/库/ELF/输入指纹，避免把框架改动与池大小收益混在一起。

先跑原三个 datagram 子项及第四个 sigstop，再跑两个完整目标 Jobs1/Jobs2；最终正式候选 Jobs2 重复 3 次，保留全部 5/648 子项和上游原 skip。记录耗时、FD 交付次数、Worker 出生/死亡、ART CPU、PSS/FD、冷初始化和映射热路径分配；逻辑次数用既有探针/测试统计，不在产品热路径加日志。

关注新增成本：每次首次交付的一次 F_GETFL、hosted 区间索引、常驻 native FD 与 Go 身份引用、闲置索引与同步淘汰回调、批量退役确认、Release 批量退役和再借出首次交付。稳定活跃映射不访问闲置缓存。闲置数上限不等于字节预算，不承诺这些成本为零；额外闲置命中收益与活跃关联复用分开记录。原暂停/代码失效的其他耗时若成为瓶颈，先报告证据，不顺带改策略。

空闲池正式上限为 4，不预拉、不跨 sentry/角色、借还不写 Room/Binder。测量最多四个闲置进程/容器的实际 PSS；组件压力仍按既定管理接口退役 idle，不扩大到 8/16。

**定点验证通过后冻结新产物，先复验失败项，再执行完整 255 baseline。** 达不到优化目标如实报告，不扩大 600 秒，不改原 ELF/子项/循环/guest CPU，不拿单跑成绩抵消 Jobs2 失败。48TiB、实验 io_uring/nftables、TTY 降级和未授权 x64 不在本轮。
