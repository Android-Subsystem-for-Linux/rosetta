# 两个数据库与 decorfs 映射各自保存什么

[文档目录](../README.md) · [文件系统](filesystem/architecture.md) · [安全模型](../architecture/security.md) · [术语表](../guide/glossary.md)

Rosetta 用两个独立的 Room 数据库保存进程管理记录与翻译产物，都位于 `<app.dataDir>/databases/`。decorfs 把文件属性保存在 `<app.dataDir>/filesystem/` 的协调页和分桶映射文件，见[属性存储](metadata/storage.md)。容器删除后，其他容器仍可复用共享文件属性与翻译产物。

```mermaid
flowchart LR
    S["Supervisor：Kotlin / Room"] --> M[("supervisor.db
容器、Worker 与启动记录")]
    E["executor 缓存线程：Rust"] -->|"UniFFI"| R["executor：Kotlin / Room"] --> C[("cache.db
翻译产物与用量索引")]
```

## 数据归属

| 数据库 | 保存内容 | 定义与执行者 |
|---|---|---|
| `supervisor.db` | containers、workers、sentries、executors、supervisor_state | Room 定义管理表并生成 DAO；只有 Supervisor 负责业务写入 |
| `cache.db` | 完整翻译包、复用索引与共享用量 | [CacheDatabase](../../workers/src/main/kotlin/com/github/rosetta/workers/CacheDatabase.kt) 定义表和 DAO，只有 executor 的 Room 缓存执行 SQL |

DAO 是数据库访问对象，由 Kotlin 的 SQLite 映射库 Room 根据 schema 和查询生成。各进程共用 Android UID，数据库所有权由代码职责约束。

## 事务与生命周期

```mermaid
flowchart LR
    R["短事务预留 Worker 与组件"] --> C["提交"]
    C --> B["事务外执行 Binder、绑定和初始化"]
    B --> U["短事务更新状态"]
    B -->|失败| D["停止原实例并确认死亡"]
    D --> F["事务释放组件占用"]
```

Worker 的公共启动记录和容器关系在同一短事务中提交。事务不包住 Binder、文件 I/O、角色回调或死亡等待，也不反向获取管理器锁。高频 executor 借出与归还只改 Sentry 内存，不写 Room。

| 事件 | 数据如何处理 |
|---|---|
| 删除容器 | 清理它的管理记录，按依赖顺序回收 Worker 关系 |
| 删除文件名字 | 属性仍跟随真实 inode；原 FD、映射或其他硬链接可能继续使用它 |
| 确认新 inode 创建 | decorfs 重置同一 dev/ino 的旧属性，见[inode 生命周期](metadata/overview.md#inode-生命周期) |
| executor 退出 | 未发布缓存事务回滚，完整包保留供其他实例复用 |
| 版本升级 | 清除应用数据后重装，从空库创建。备份与设备迁移排除整个数据库域 |

## Worker 出生记录

启动快照描述一次固定角色的 Worker 实例，恢复时用来核对原实例身份。

| 数据 | 契约 |
|---|---|
| WorkerId、role_key | 标识实例及角色；角色名来自 Factory 注册，不使用中央角色枚举 |
| arguments_json | Factory 提供 KSerializer，用 kotlinx.serialization 保存不可变启动参数 |
| component | 所有角色共用唯一约束；原实例死亡后才释放槽位 |
| state、instance_token、pid/uid | 保存生命周期状态与诊断身份，不能代替原 Binder 的死亡确认 |
| sentries / executors | 容器业务关系；并不要求每个新 Role 都创建一张表 |
| supervisor_state.boot_count | 限定同一次设备启动内的恢复；设备重启后的处理见[生命周期](../workers/lifecycle.md#设备重启边界) |

FD、Binder、地址窗口和 native 指针不进入快照；Parcelable 只用于 IPC，不把 Parcel 字节存入数据库。详细启动、认养与停止顺序见[管理链](../workers/management.md)和[生命周期](../workers/lifecycle.md)。

## cache.db 的所有权

每个 executor 在第一次缓存回调时打开自己的 Room 实例。Room 通过系统 SQLiteOpenHelper 在打开数据库前启用 WAL，避免并发连接先切回默认日志模式。所有实例使用同一 `cache.db`，由 SQLite 写事务串行化完整包发布、淘汰和用量更新。Rust 缓存线程负责分批从 Room 取包、校验、维护进程内索引，并把待保存的 BLOB 交给 Room。执行线程只查询有界内存索引，存储失败时按需编译。

缓存按编译条件和来源内容复用，不按容器分区。预算、完整包发布、重定位及动态代码的规则见[取码与缓存](../shim/cache.md)。

## 各自进程的 SQLite 引擎

| 运行时 | 引擎 | 打开的库 |
|---|---|---|
| Supervisor | Room / AndroidSQLiteDriver，使用系统 SQLite | supervisor.db |
| executor | Room / 系统 SQLiteOpenHelper，打开前配置 WAL | cache.db |

各库使用 WAL（先写日志）和 NORMAL 同步策略。它们没有跨数据库事务；文件恢复的进程崩溃与掉电边界见[同步与范围](filesystem/recovery.md#同步与范围)。管理库的 busy timeout 为 5 秒，即等待数据库写锁的上限。

decorfs 不再有数据库连接：同一 dataDir 的多个 Sentry 共享 `filesystem/state` 与各桶的 `m` 映射，换代与可见性见[并发一致性](metadata/concurrency.md)。同一 dataDir 只由同一次构建的 Sentry 进程共享。

每个数据库只由一套引擎打开，连接池互不共享。虚拟属性布局见[文件属性存储](metadata/storage.md)，名字与恢复的协调见[恢复协议](filesystem/recovery.md)。
