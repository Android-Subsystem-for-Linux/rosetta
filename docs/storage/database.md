# 应用数据库的职责

[文档目录](../README.md) · [文件系统架构](filesystem/architecture.md)

**三个库分别管理进程、文件属性和翻译缓存：Supervisor 用 Room 管 supervisor.db，appfs 用 Go 管 filesystem.db，执行端用 Rust 管 cache.db。卸载重装、空库创建，无迁移或旧表适配。**

文件系统表由appfs 维护,职责与操作恢复见[统一架构](filesystem/architecture.md)和[恢复协议](filesystem/recovery.md)。管理表及 Worker 生命周期保持既有职责。

```mermaid
flowchart TB
    K["Supervisor · Kotlin / Room<br/>AndroidSQLiteDriver / 系统 SQLite"] --> SDB[("supervisor.db / WAL")]
    F["Sentry 内 appfs<br/>共享属性与恢复<br/>modernc SQLite"] --> FDB[("filesystem.db / WAL")]
    R["执行端<br/>rusqlite / bundled SQLite"] --> CDB[("cache.db / WAL")]
    CDB --> Cache["翻译 BLOB / 索引 / 共享用量"]
    SDB --> M["管理表<br/>containers / workers<br/>sentries / executors<br/>supervisor_state"]
    FDB --> Meta["文件表<br/>file_ownership / file_xattrs<br/>file_links"]
    FDB --> Recovery["操作记录<br/>file_operations<br/>file_operation_scopes"]
```

三个数据库均位于 `<app.dataDir>/databases/`；备份与设备迁移排除整个 database 域。Supervisor 使用系统 SQLite 的 AndroidSQLiteDriver，Go 使用 modernc 引擎，执行端使用自己的 bundled SQLite。各引擎只打开自己负责的文件，不共享连接池。

| 表 | 所在库 | 正常业务写入者 |
|---|---|---|
| containers、workers及启动值快照、当前容器关系表、supervisor_state | supervisor.db | Supervisor Room |
| file_ownership / file_xattrs | filesystem.db | appfs 属性存储；按真实 dev/ino 共享，Supervisor 不删除文件属性 |
| file_links | filesystem.db | appfs 名称操作维护；按原 inode 共享，不随容器删除 |
| file_operations / file_operation_scopes | filesystem.db | appfs 操作恢复；完成后删除,Supervisor 不解释或清理 |
| Room 内部元数据 | supervisor.db | Room |
| 翻译缓存表 | cache.db | 执行端 |

这是业务所有权，不是同 UID 内核访问隔离；executor 即使未获 DB 业务接口，也不具备 isolated UID 的目录权限限制。威胁边界见[安全](../architecture/security.md)。

```mermaid
flowchart LR
    DAO["WorkerDao / 出生快照 / 容器关系DAO"] --> Tx["useWriterConnection<br/>挂起短事务 / 条件更新 / FK"]
    Tx --> Commit["提交"]
    Commit --> Outside["Binder / 绑定 / 等待 / I/O"]
    Go["appfs Go 短事务"] --> FCommit["filesystem.db 提交<br/>写锁与 Room 独立"]
```

WorkerDao处理公共生命周期与出生参数快照；容器领域的DAO处理sentry/executor 关系，同一短事务提交。角色Factory/Role不被强制注入Room/DAO；真实Role可通过Context按业务使用数据库，未来角色无需增加表才能注册。组件唯一约束在 workers，所有角色共享；状态热路径不入 DB。管理器锁不包住数据库等待，事务不获取管理器锁。

全部连接使用 [WAL](https://www.sqlite.org/wal.html) / [NORMAL 同步策略](https://www.sqlite.org/pragma.html#pragma_synchronous)；管理与属性存储 busy timeout 5s。Room SQL 使用 API26 系统 SQLite 支持的语法；Go 和 Rust 各自核对其自有引擎。[系统 SQLite](https://developer.android.com/reference/android/database/sqlite/package-summary)、[Room driver](https://developer.android.com/kotlin/multiplatform/room#select-a-sqlite-driver)

WorkerStore 是直接使用 Room 的具体类,负责出生记录编解码与事务,不为假设的后端替换另拆接口;DAO 由 Room 生成实现。Room 建库只创建管理表。appfs 的属性/计数表(file_ownership、file_xattrs、file_links)和恢复表(file_operations、file_operation_scopes)只在 `core/assets/files/schema/filesystem.sql` 定义一次,只由 Go 的 `core/pkg/sentry/fsimpl/appfs` 经 Resources 执行,语句幂等。多个 Sentry 进程共享 filesystem.db：打开连接时切换 WAL 不受 busy timeout 保护，并发首次打开会直接返回 SQLITE_BUSY，所以 appfs 在打开连接与执行 schema 期间对 `databases` 目录加排他 flock，完成后释放。锁不加在 filesystem.db 自身：另开它的 FD 再关闭，会解除本进程在该 inode 上的全部 POSIX 锁，包括 SQLite 的读锁；运行期读写只靠 SQLite 自身的锁。Room 与 Go 不读写同一个文件，生命周期由 Binder 驱动，没有通用数据库通知。

## cache.db 的所有权

- 表只在执行端的一份 SQL 文件中定义（`a64shim/src/runtime/sys/cache.sql`；shim 通过 `include_str!` 使用同一文件），只由 Rust 执行；路径由 Rust 用 Kotlin 提供的 dataDir 拼成 `databases/cache.db`。shim 的 Artifact 身份、装载与预算见 [Hosted 产物复用](../shim/hosted.md#取码与产物复用)。
- 连接只在执行端的后台线程，不经 Sentry、Binder/D-Bus 或 Room，不按容器分区；执行线程不访问 SQLite、不等待存储。
- Room 与 Go 不解释或清理它；容器删除不清除它。a64shim 的实现见[旧缓存文档](../a64shim/cache/architecture.md)。

容器删除只清理容器自身管理记录；所有权、xattr 和 link2symlink 对象不按容器清除，由 appfs 按原 inode 生命周期管理。

## Worker 出生记录

| 表 | 字段与约束 |
|---|---|
| workers | worker_id TEXT PRIMARY KEY；role_key TEXT NOT NULL；arguments_json TEXT NOT NULL；component TEXT NULL UNIQUE；state TEXT NOT NULL；instance_token TEXT NULL；pid/uid INTEGER NULL |
| containers | id TEXT PRIMARY KEY；spec_json TEXT NOT NULL；status/exit_code INTEGER；logical_capacity INTEGER，首次协商后固定 |
| sentries | worker_id TEXT PRIMARY KEY / FK → workers；container_id TEXT NOT NULL UNIQUE / FK → containers |
| executors | worker_id TEXT PRIMARY KEY / FK → workers；sentry_id TEXT NOT NULL / FK → sentries |
| supervisor_state | singleton INTEGER PRIMARY KEY，固定0；boot_count INTEGER NOT NULL |

workers公共行已足以表达一个普通Role实例。sentries/executors 两张角色关系表由 Supervisor 的容器领域维护，不能将“每个Role必须有一张表”设为框架约束。未来GPU是否需要持久化业务关系随实际功能设计。

RoleKey来自自己的注册定义，是稳定字符串，无中央枚举。arguments_json使用kotlinx.serialization编码角色的不可变出生参数；Factory提供该参数类型的KSerializer，Supervisor统一写入/读取，不通过角色专属DAO或按RoleKey写when。Parcelable仅用于Binder传参，不将Parcel字节存DB。角色参数依旧有自己的类型，不是全角色可空字段集合或万能JSON配置。

快照恢复限定同一安装、同一次设备启动；部署卸载重装，BOOT_COUNT改变先退役旧Worker，不做数据迁移。FD、Binder、运行窗口地址和native堆指针不进入快照。容器关系与worker出生公共行在Supervisor同一短事务登记。

一个容器对应一个运行 Sentry；多个 executor 可属于同一 sentry。nativeThreads从固定ExecutorRole参数快照取得。容器从当前业务关系推导，不给所有Worker添加无类型parent_worker_id。

```mermaid
flowchart LR
    Tx["共同预留：worker / 参数快照 / component<br/>当前业务关系按需登记"] --> Start["STARTING"]
    Start --> Ready["READY"]
    Start --> Stop["STOPPING"]
    Ready --> Stop
    Stop --> Death["确认原实例死亡"]
    Death --> Dead["DEAD / component=NULL"]
```

统一组件唯一约束覆盖所有Role；原实例死亡后才释放占用。角色Key、出生参数、所有者与组件不能在活实例中重设。绑定失败/超时不伪造死亡，迟到回调只能作用于原WorkerId与连接身份。

公共状态和受影响行数条件更新，FK使用RESTRICT，按实际生命周期回收；没有trigger、租约或自注册。已回收实例及时删公共记录，当前容器关系按依赖顺序清除，避免guest fork累积无限历史。

设备启动次数的事务处理与同次启动认养见[生命周期](../workers/lifecycle.md#设备重启边界)。

文件恢复记录由appfs 独占解释,Supervisor 不参与恢复和属性清理。显式 guest fsync 与掉电持久化的边界见[操作恢复](filesystem/recovery.md#同步与范围)。

## 各自进程的 SQLite 引擎

Supervisor 在独立的 `:supervisor` 进程使用 Room 的系统 SQLite，只打开 supervisor.db；UI 不初始化 Go。Sentry 内的 appfs 使用 Go 的 modernc SQLite，只打开 filesystem.db。Executor 的后台线程使用 Rust 的 bundled SQLite，只打开 cache.db。同一数据库的所有连接使用同一套引擎，各库 WAL 独立推进，不在同一进程内让两套 SQLite 同时打开同一文件，见 [SQLite 的说明](https://www.sqlite.org/howtocorrupt.html)。

DB 引擎的归属不改变业务边界：[rootfs 由调用方事先准备](../runtime/rootfs.md)，appfs 挂载时不安装示例程序，也不增加跨语言文件内容或 SQL 代理。
