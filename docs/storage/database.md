# 三个数据库各自保存什么

[文档目录](../README.md) · [文件系统](filesystem/architecture.md) · [安全模型](../architecture/security.md) · [术语表](../guide/glossary.md)

Rosetta 把进程管理、文件属性与翻译缓存放在三个独立数据库中。它们都位于 `<app.dataDir>/databases/`，由各自的语言运行时管理；容器删除不会清空共享文件属性或翻译缓存。

```mermaid
flowchart LR
    S["Supervisor：Kotlin / Room"] --> M[("supervisor.db
容器、Worker 与启动记录")]
    A["Sentry 中的 appfs：Go"] --> F[("filesystem.db
文件属性与未完成操作")]
    E["executor 后台线程：Rust"] --> C[("cache.db
翻译产物与用量索引")]
```

## 数据归属

| 数据库 | 保存内容 | 定义与执行者 |
|---|---|---|
| `supervisor.db` | containers、workers、sentries、executors、supervisor_state | Room 定义管理表并生成 DAO；只有 Supervisor 负责业务写入 |
| `filesystem.db` | 所有权、xattr、模拟硬链接计数、未完成文件操作 | [filesystem.sql](../../core/assets/files/schema/filesystem.sql) 定义，Go appfs 经 Resources 执行 |
| `cache.db` | 完整翻译包、复用索引与共享用量 | [cache.sql](../../shim/src/runtime/cache/cache.sql) 定义，Rust 执行 |

DAO 是数据库访问对象。Room 是 Kotlin 的 SQLite 映射库；它不管理另外两个数据库。这里区分的是业务所有权，各进程仍共用 Android UID，不具备数据库之间的内核权限隔离。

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
| 确认新 inode 创建 | appfs 重置同一 dev/ino 的旧属性，见[inode 生命周期](metadata/overview.md#inode-生命周期) |
| executor 退出 | 未发布缓存事务回滚，完整包保留供其他实例复用 |
| 版本升级 | 从空数据部署，不提供表迁移；备份与设备迁移排除整个数据库域 |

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

Rust 根据 Kotlin 提供的 `dataDir` 拼接路径，后台线程负责连接、装载、写入和淘汰。执行线程只查询有界内存索引，不访问 SQLite，也不等待存储；缓存故障不阻止本地编译。

缓存按编译条件和来源内容复用，不按容器分区。预算、完整包发布、重定位及动态代码的规则见[取码与缓存](../shim/cache.md)。

## 各自进程的 SQLite 引擎

| 运行时 | 引擎 | 打开的库 |
|---|---|---|
| Supervisor | Room / AndroidSQLiteDriver，使用系统 SQLite | supervisor.db |
| Sentry | Go modernc SQLite | filesystem.db |
| executor | Rust rusqlite，自带 SQLite | cache.db |

各库使用 WAL（先写日志）和 NORMAL 同步策略。它们没有跨数据库事务；文件恢复的进程崩溃与掉电边界见[同步与范围](filesystem/recovery.md#同步与范围)。管理库和文件属性库的 busy timeout 为 5 秒，即等待数据库写锁的上限。

多个 Sentry 可同时打开 filesystem.db。首次切换 WAL 与创建表时，appfs 对 `databases` 目录加排他 flock，完成后释放；运行期事务由 SQLite 协调，缓存的提交发布另遵守[按桶发布协议](metadata/concurrency.md#元数据缓存如何保持一致)。同一 dataDir 只由同一次构建的 Sentry 进程共享。锁不能放在额外打开的数据库文件 FD 上：关闭该 FD 可能释放进程在该 inode 上的 POSIX 锁，破坏 SQLite 锁的生命周期。

每个数据库只由一套引擎打开，连接池互不共享。虚拟属性表结构见[文件属性存储](metadata/storage.md)，文件与 SQL 的操作恢复见[恢复协议](filesystem/recovery.md)。
