# 共享 Room 数据库

[表与关系](process-records.md) · [Supervisor](supervisor-kotlin.md) · [缓存存储](cache-storage.md)

**同一个 rosetta.db。新架构必须卸载重装，空库创建；无迁移、旧表导入或自动兼容路径。数据库目录排除Android自动备份/设备迁移恢复，避免重装带回旧启动记录。**

```mermaid
flowchart TB
    K["Supervisor · Room 2.8.5<br/>sqlite-framework 2.7.1 / 系统 SQLite"] --> DB[("rosetta.db / WAL")]
    S["sentry Go · cache / 文件元数据连接"] --> DB

    DB --> M["containers<br/>systems + sentries/gofers<br/>sandboxes + executors/probes"]
    DB --> Cache["native_cache_objects"]
    DB --> Meta["file_inodes<br/>guest UID/GID/mode/ACL"]
    Meta --> Attr["file_xattrs<br/>guest 命名属性"]
```

位置为 <app.dataDir>/databases/rosetta.db。Kotlin 使用 AndroidSQLiteDriver，保留已选系统 SQLite；不引入 bundled SQLite、自定义驱动或新版本选择门禁。Go 保留现有独立引擎与连接。Sentry 可直接访问 DB；表的正常写入者表示业务所有者，不限制可信 System 角色的数据库访问能力。

| 表 | 正常写入者 |
|---|---|
| containers、两类进程表及四张角色表 | Supervisor Room |
| native_cache_objects | sentry；Supervisor 仅在生产者死亡后清理容器分区 |
| file_inodes / file_xattrs | sentry 的树外 MetadataStore；Supervisor 仅在角色全部死亡后清容器分区；[schema review](file-metadata-storage.md) |
| Room 内部元数据 | Room |

SystemDao 与 SandboxDao 独立，角色创建方法专用；容器编排可在同一个 Room 事务使用两类 DAO。容器外 probe 只创建 sandboxes/probes，不创建伪容器或父 sentry。进程寿命与 stub 活跃/空闲状态的划分见 [记录设计](process-records.md)。

```mermaid
flowchart LR
    Tx["短事务 / 条件更新 / 检查行数"] --> Commit["提交"]
    Commit --> External["Binder / 等待 / 文件 I/O"]
    S["Go 缓存 / 文件元数据"] --> Lock["同一个 SQLite 写锁"]
    Lock --> Tx
```

全部连接 WAL/NORMAL；管理与文件元数据 busy timeout 5s，缓存 50ms、锁忙后台延后。组件占用使用各表普通 UNIQUE(component)，死亡后置 NULL。

Supervisor 首次创建全部目标表，Go 对 cache/统一文件元数据使用同一规范 DDL。删除 xattr_overlay 与分散 ACL 表，不迁移旧 BLOB。Room 管理实体、FK、索引与实际库一致；Go 不写管理表，Room 不接管文件权限或缓存热路径。

DAO 使用 API26 系统 SQLite 支持的 SQL；Go 缓存/文件元数据 的现有 UPSERT 由其引擎执行。[系统 SQLite](https://developer.android.com/reference/android/database/sqlite/package-summary)、[系统 driver](https://developer.android.com/kotlin/multiplatform/room#select-a-sqlite-driver)

Room 跨实例失效不通知 Go 写入，管理事件由原 Binder 生命周期驱动；Go 表按其业务读取，不新增通知框架。[失效范围](https://developer.android.com/reference/androidx/room/RoomDatabase.Builder#enableMultiInstanceInvalidation())

验证空库创建/再次打开、角色与 FK 事务、同家族组件冲突、死亡后的复用、Room/Go 并发锁忙、删除失败保留 ID，以及 cache/文件元数据不丢失。

## 设备启动记录

supervisor_state 仅一行：singleton=0、boot_count。由 Kotlin Supervisor 读取 [Settings.Global.BOOT_COUNT](https://developer.android.com/reference/android/provider/Settings.Global#BOOT_COUNT) 并在 Room 事务中登记；Go/Rust 不访问该表。

```mermaid
flowchart LR
    Changed["系统启动次数改变"] --> Tx["同一 Room 写事务"]
    Tx --> Stop["活容器置 stopped / exit_code=-1"]
    Tx --> Retire["清 probes / executors / sandboxes<br/>gofers / sentries / systems"]
    Tx --> Save["保存当前 boot_count"]
    Keep["file_inodes / file_xattrs<br/>native_cache_objects"] --> Untouched["继续保留"]
```

原来已 stopped 的容器保留退出码。清理顺序遵守角色表的外键；在创建管理器和启动认养前执行，不调用 Binder，不迁移旧库。同一次设备启动只认养原实例。
