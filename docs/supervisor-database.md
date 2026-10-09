# 共享 Room 数据库

[Worker 表结构](process-records.md) · [管理链](supervisor-kotlin.md) · [缓存](cache-storage.md) · [文件元数据](file-metadata-storage.md)

**同一个 rosetta.db；Supervisor 用 Room / sqlite-framework，Sentry 用独立 Go 连接。卸载重装、空库创建，无迁移或旧表适配。**

```mermaid
flowchart TB
    K["Supervisor · Kotlin / Room<br/>AndroidSQLiteDriver / 系统 SQLite"] --> DB[("rosetta.db / WAL")]
    S["Sentry Go<br/>cache / MetadataStore"] --> DB
    DB --> M["containers / workers<br/>sentries / gofers / executors"]
    DB --> Boot["supervisor_state / BOOT_COUNT"]
    DB --> Cache["native_cache_objects"]
    DB --> Meta["file_inodes / file_xattrs"]
```

数据库位于 <app.dataDir>/databases/rosetta.db；目录排除 Android 自动备份/设备迁移恢复，避免重装导入旧启动记录。保留系统 SQLite 的 AndroidSQLiteDriver，不引入 bundled SQLite。Go 保留自己的引擎；共享库不要求共享连接池。

| 表 | 正常业务写入者 |
|---|---|
| containers、workers及启动值快照、当前容器关系表、supervisor_state | Supervisor Room |
| native_cache_objects | Sentry；Supervisor 仅在生产者死亡后清容器分区 |
| file_inodes / file_xattrs | Sentry 树外 MetadataStore；Supervisor 仅在生产者死亡后清容器分区 |
| Room 内部元数据 | Room |

这是业务所有权，不是同 UID 内核访问隔离；executor 即使未获 DB 业务接口，也不具备 isolated UID 的目录权限限制。威胁边界见[安全](executor-security.md)。

```mermaid
flowchart LR
    DAO["WorkerDao / 出生快照 / 容器关系DAO"] --> Tx["useWriterConnection<br/>挂起短事务 / 条件更新 / FK"]
    Tx --> Commit["提交"]
    Commit --> Outside["Binder / 绑定 / 等待 / I/O"]
    Go["Sentry Go 短事务"] --> Lock["同一个 SQLite 写锁"]
    Lock --> Tx
```

WorkerDao处理公共生命周期与出生参数快照；容器领域的DAO处理sentry/gofer/executor关系，同一短事务提交。角色Factory/Role不被强制注入Room/DAO；真实Role可通过Context按业务使用数据库，未来角色无需增加表才能注册。组件唯一约束在 workers，所有角色共享；状态热路径不入 DB。管理器锁不包住数据库等待，事务不获取管理器锁。

全部连接 WAL/NORMAL；管理与元数据 busy timeout 5s，缓存50ms，缓存锁忙后台延后。SQL 使用 API26 系统 SQLite 支持的语法；Go 自有引擎的缓存/元数据 SQL 独立核对。[系统 SQLite](https://developer.android.com/reference/android/database/sqlite/package-summary)、[Room driver](https://developer.android.com/kotlin/multiplatform/room#select-a-sqlite-driver)

Room作为Supervisor当前WorkerStore实现，首次创建全部规范表，Go 缓存/元数据遵守同一 DDL；无旧表复制、双写或兼容版本。Room 跨实例失效不通知 Go 写入，生命周期仍由 Binder 驱动，不新增通用数据库通知框架。

```mermaid
flowchart LR
    Changed["BOOT_COUNT 改变"] --> Tx["同一写事务"]
    Tx --> Stop["原活容器 stopped / exit_code=-1"]
    Tx --> Retire["按 FK 退役 executors / gofers / sentries / workers"]
    Tx --> Save["保存当前 boot_count"]
    Data["file_inodes / file_xattrs<br/>native_cache_objects"] --> Keep["保留"]
```

supervisor_state 单行由 Kotlin 维护；Go/Rust 不读取。原 stopped 容器保留退出码。重启处理在绑定认养前完成，无 Binder 调用或数据迁移。[BOOT_COUNT](https://developer.android.com/reference/android/provider/Settings.Global#BOOT_COUNT)

验收空库创建/再次打开、所有角色的组件冲突和 FK、取消/死亡后的复用、Room/Go 并发锁忙、设备重启与同次启动认养、删除失败保留 ID。
