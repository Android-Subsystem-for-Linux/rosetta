# 原生共享文件缓存实施范围

[文档目录](../../README.md) · [目标架构](architecture.md) · [目录与包格式](storage.md) · [并发与回收](concurrency.md)

## 接口与职责

| 接口 | 职责 |
|---|---|
| `Executor` 的新增 `dataDir: String` 参数 | Kotlin 从 Context 提供，Rust 内部拼缓存路径 |
| `CacheRuntime::start(data_dir, capacity, hwcap1, hwcap2)` | 启动本进程缓存后台；不等待控制连接或拉取全量账本 |
| `candidate / prefetch / store` | 保留明确类型的内存查询、分组预取及保存入口 |
| `CacheStorage::load_group` | 只枚举目标 group 的正式包，有界读取与解码 |
| `CacheStorage::store_batch` | 多块内容合批，写唯一临时文件并完整发布 |
| `CacheStorage::maintain` | 后台预算回收、陈旧临时文件和空目录整理 |

路径规则、包编码和文件管理只在 Rust 定义。初始化只增加明确的 dataDir 字符串；Worker 出生参数和 Room 模型保持原职责。只有本进程准备区、包内块索引和文件目录，没有独立持久账本。

## 实现与删除清单

| 模块 / 文件 | 目标修改 |
|---|---|
| `a64shim/src/lib.rs`、`runtime/engine.rs` | 接收明确的 dataDir 参数；缓存与控制连接解耦 |
| `a64shim/src/runtime/cache/` | 保留多块包、准备区、指纹和准入；以直接文件存储替换 RPC 驱动；删除 `ledger.rs`、同步状态和 `Updated` 命令 |
| `a64shim/src/runtime/sys.rs` 及缓存存储实现 | 采用标准 Rust / 既有 rustix 文件 API；删除仅供缓存传输使用的 `cache_payload` sealed memfd；实际必要的原生操作留在 sys |
| `a64shim/src/runtime/control.rs` | 删除 Ledger、CachesUpdated 和缓存专属连接访问；保留 Tgkill / FilesUpdated 与现有握手 |
| `workers/.../ExecutorRole.kt` | 从 Context 传 dataDir；既有 Arguments 与出生记录不增加缓存身份 |
| `workers/.../SupervisorCoordinator.kt` | 删除缓存分区的路径拼接、哈希及递归删除；容器删除只管理 Worker/容器记录，不删除共享文件属性 |
| `workers/.../SentryRole.kt`、`core/bind/roles_android_arm64.go` | 删除 cacheRoot 字段及透传；文件后端的路径参数统一见[文件系统目标](../filesystem/implementation.md) |
| `core/pkg/hosted/host/host.go`、`core/pkg/roles/sentry/server_android_arm64.go` | 删除 Go 缓存的创建、关闭和 Sentry 生命周期耦合 |
| `core/pkg/hosted/control/control.go` | 删除缓存服务导出、Feed 推送、同步后台和资源字段；D-Bus 控制仍用上游 godbus |
| `core/pkg/cache/` | 整个删除，包括 Ledger、Feed、Server、SQLite 索引、文件管理及专属测试 |
| `core/assets/files/dbus/cache-introspection.xml` | 删除缓存接口资源与全部旧缓存方法 |
| `core/assets/files/schema/shared.sql` | 删除 native_cache_objects 及其两个索引；保留最新统一 schema 机制与文件元数据表 |
| `workers/.../RosettaDatabase.kt` | 从原分区清理中移除缓存表；Room 继续管理进程与容器 |
| `core/pkg/database/schema_test.go`、`core/assets/resources_test.go`、`workers/.../SharedSchemaTest.kt`、`app/.../ProcessDatabaseTest.kt` | 更新实际表与资源契约；保留共享 schema、Resources 与恢复验证 |
| `core/cmd/control-probe/`、`a64shim/probes/`、相关产品 instrumentation | 将缓存验证移到 Rust 直接文件路径；控制、映射 FD 和生命周期继续独立验证 |

使用标准 Rust 文件 API 与已有依赖；构建、生成链、SDK 和全局环境保持现有契约。godbus/zbus、序列化及映射缓存依赖继续用于各自职责。

缓存 RPC 的超时、ACK/重试/失步状态、FD payload、Go pending 内容、SQLite 访问与容器分区全部删除，不保留旧实现或开关。动态 MemoryFile 和 JIT arena 的 memfd 保持原样。

文档由 architecture、storage、concurrency 分别定义共享架构、包格式与并发生命周期；产品实现与相关架构、IPC、资源、数据库、执行和验收契约保持一致。

## 实施顺序与验收

1. 定点验证完整文件发布：同名竞争、不同包并发、写入/rename 前后 SIGKILL、读期间 unlink、短读、坏包、磁盘满、code_cache 目录被清除。
2. 接入 Rust 后台与 dataDir，验证跨进程、跨容器、不同 guest 装载地址的兼容结果复用；编译条件或源码不同不能误命中。保留源代码变化、入口契约、重定位、别名和故障回译验证。
3. 验证近似预算、mtime 整理、临时残留清理、读取者持有引用、停止与多实例同时退出。新建容器可复用兼容缓存，删除容器不误删其他实例的结果。
4. 删除全部旧 Go / D-Bus / SQLite 缓存路径与文档，执行 `./gradlew qualityCheck --warning-mode fail`。
5. 卸载重装，冻结新 APK 和输入；执行设备差分、生命周期、原失败项和当前完整 256 目标 baseline，Jobs2 / 每目标 600 秒。近限慢项保留原 ELF 和完整覆盖。

重点测量冷初始化、预取命中率、小文件数量、文件同步/目录扫描成本、并发发布、PSS、FD 和实际磁盘占用。不能仅凭删除 RPC 宣称更快；避免小包即写、频繁 fsync、反复扫描放大开销。性能结论使用用户指定的 arm64 真机并注明 debug/release，模拟器用于正确性。

不修改 gVisor 树、systrap 共享布局、映射关联同步、LISAFS、ISA/汇编、安全策略或 assets 供给；不增加进程预创建、预加载、池或工具角色。部署卸载重装，不迁移或清理旧目录。
