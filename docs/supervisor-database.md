# Supervisor 的共享 Room 数据库

[Kotlin 设计](supervisor-kotlin.md) · [缓存存储](cache-storage.md) · [验收](acceptance.md)

**Room + sqlite-framework，使用系统 SQLite。** 共享 `<app.dataDir>/databases/rosetta.db`，不另建 Supervisor 或 cache 数据库。

```mermaid
flowchart TB
    K["Supervisor Kotlin<br/>Room 2.8.5 / sqlite-framework<br/>系统 SQLite"] --> DB[("rosetta.db / WAL")]
    S["sentry Go：独立连接"] --> DB
    G["gofer Go：独立连接"] --> DB
    DB --> Management["workers / containers"]
    DB --> Cache["native_cache_objects"]
    DB --> Attr["xattr_overlay"]
```

固定依赖：Room 2.8.5、`androidx.sqlite:sqlite-framework:2.7.1`，使用 AndroidSQLiteDriver。直接复用系统引擎，不打包 bundled SQLite，不维护自定义 driver 或 SQLite 分支。

API26 系统 SQLite 通常为 3.18；Go 缓存/xattr 的 UPSERT 由自己的 Go 引擎执行，不要求系统解析该 SQL。Supervisor DAO 使用系统支持的语法，不把新版 Go 语句机械搬过去。[Android SQLite 版本表](https://developer.android.com/reference/android/database/sqlite/package-summary)

Go 侧保留现有独立引擎和连接。系统引擎版本不作为启动阻断或额外选型门槛；不增加引擎探测、自动切换或版本升级路线。schema、锁与事务按验收验证。[系统 driver 说明](https://developer.android.com/kotlin/multiplatform/room#select-a-sqlite-driver)

| 表与职责 | 写入者 |
|---|---|
| workers / containers | Supervisor Room：权威启动记录、角色/归属、状态、父子关系、逻辑容量；Sandbox 自报属性不作为授权来源 |
| native_cache_objects | sentry Go 正常缓存；Supervisor Room 仅在生产者死亡后删除分区记录 |
| xattr_overlay | gofer Go 的属性覆盖层 |
| Room 内部元数据 | 仅 Room；不设计产品接口/目录编号或旧版迁移 |

共享 schema 规范由 Supervisor 初始化协调；Go 的表定义与之精确一致。保留 CHECK、默认值、索引和约束；Room 未直接表达的部分索引（one_live_host_binding）需显式适配并验证，不能改成全表唯一后破坏空值/死 Worker 语义。不让 destructive migration 删除其他进程的表；部署卸载重装。

```mermaid
flowchart LR
    Change["状态变更"] --> Tx["短事务 / 条件更新<br/>检查受影响行数"]
    Tx --> Commit["提交"]
    Commit --> Bind["事务外 Binder / 文件操作"]
    Concurrent["Go 缓存 / xattr 写入"] --> Lock["同一 SQLite 写锁"]
    Lock --> Tx
```

所有连接统一 WAL/NORMAL；管理操作与 xattr 沿用 5s busy timeout，缓存 50ms 并在后台延后。SQLite 仍只有一个写者。DAO 条件更新保留状态冲突、旧所有者隔离、容量定锚和 live binding 唯一性；不以先读后无条件 UPDATE 替代。

Room 的跨实例失效只连接 Room 实例，不能假定它会自动收到 Go 写入通知。管理表只由 Kotlin 写，原 Binder 退出事件直接驱动通知；Go 所属表按实际查询/现有缓存逻辑读取，不新增跨进程通知框架。[Room 失效范围](https://developer.android.com/reference/androidx/room/RoomDatabase.Builder#enableMultiInstanceInvalidation())

验证：空库创建和 Room schema；自定义部分索引；Room/Go 并发写与锁忙；取消/关闭；认养与容量事务；删除失败保留 ID；cache/xattr 表不丢失。[WAL 说明](https://www.sqlite.org/wal.html)
