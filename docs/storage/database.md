# Supervisor 与文件系统数据库

[文档目录](../README.md) · [文件系统架构](filesystem/architecture.md)

**两个库各玩各的;Supervisor 用 Room / sqlite-framework 管 supervisor.db,文件系统目标由 FileBackend 属性存储用独立 Go 连接管 filesystem.db(directfs 在 Sentry,保留路径在 Gofer)。卸载重装、空库创建,无迁移或旧表适配。**

文件系统表由同源 FileBackend 维护,职责与操作恢复见[统一架构](filesystem/architecture.md)和[恢复协议](filesystem/recovery.md)。管理表及 Worker 生命周期保持既有职责。

```mermaid
flowchart TB
    K["Supervisor · Kotlin / Room<br/>AndroidSQLiteDriver / 系统 SQLite"] --> SDB[("supervisor.db / WAL")]
    F["FileBackend 属性存储<br/>本地 / Gofer 同源实现<br/>modernc SQLite"] --> FDB[("filesystem.db / WAL")]
    SDB --> M["管理表<br/>containers / workers<br/>sentries / gofers / executors<br/>supervisor_state"]
    FDB --> Meta["文件表<br/>file_ownership / file_xattrs<br/>file_links"]
    FDB --> Recovery["操作记录<br/>file_operations<br/>file_operation_scopes"]
```

supervisor.db 与 filesystem.db 都位于 `<app.dataDir>/databases/`;备份与设备迁移排除整个 database 域,避免重装导入旧启动记录。保留系统 SQLite 的 AndroidSQLiteDriver,不引入 bundled SQLite。Go 保留自己的引擎;两边不再打开同一个文件,不要求共享连接池。

| 表 | 所在库 | 正常业务写入者 |
|---|---|---|
| containers、workers及启动值快照、当前容器关系表、supervisor_state | supervisor.db | Supervisor Room |
| file_ownership / file_xattrs | filesystem.db | FileBackend 属性存储；按真实 dev/ino 共享，Supervisor 不删除文件属性 |
| file_links | filesystem.db | FileBackend 名称操作维护；按原 inode 共享，不随容器删除 |
| file_operations / file_operation_scopes | filesystem.db | FileBackend 操作恢复；完成后删除,Supervisor 不解释或清理 |
| Room 内部元数据 | supervisor.db | Room |

这是业务所有权，不是同 UID 内核访问隔离；executor 即使未获 DB 业务接口，也不具备 isolated UID 的目录权限限制。威胁边界见[安全](../architecture/security.md)。

```mermaid
flowchart LR
    DAO["WorkerDao / 出生快照 / 容器关系DAO"] --> Tx["useWriterConnection<br/>挂起短事务 / 条件更新 / FK"]
    Tx --> Commit["提交"]
    Commit --> Outside["Binder / 绑定 / 等待 / I/O"]
    Go["FileBackend Go 短事务"] --> FCommit["filesystem.db 提交<br/>写锁与 Room 独立"]
```

WorkerDao处理公共生命周期与出生参数快照；容器领域的DAO处理sentry/gofer/executor关系，同一短事务提交。角色Factory/Role不被强制注入Room/DAO；真实Role可通过Context按业务使用数据库，未来角色无需增加表才能注册。组件唯一约束在 workers，所有角色共享；状态热路径不入 DB。管理器锁不包住数据库等待，事务不获取管理器锁。

全部连接使用 [WAL](https://www.sqlite.org/wal.html) / [NORMAL 同步策略](https://www.sqlite.org/pragma.html#pragma_synchronous)；管理与属性存储 busy timeout 5s。SQL 使用 API26 系统 SQLite 支持的语法；Go 自有引擎的文件元数据 SQL 独立核对。[系统 SQLite](https://developer.android.com/reference/android/database/sqlite/package-summary)、[Room driver](https://developer.android.com/kotlin/multiplatform/room#select-a-sqlite-driver)

WorkerStore 是直接使用 Room 的具体类,负责出生记录编解码与事务,不为假设的后端替换另拆接口;DAO 由 Room 生成实现。Room 建库只创建管理表。文件后端的属性/计数表(file_ownership、file_xattrs、file_links)和恢复表(file_operations、file_operation_scopes)只在 `core/assets/files/schema/filesystem.sql` 定义一次,只由 Go 的 `core/pkg/database` 经 Resources 执行,语句幂等;无旧表复制、双写或兼容版本。两边不再读写同一个文件,Room 跨实例失效不通知 Go 写入,生命周期仍由 Binder 驱动,不新增通用数据库通知框架。

DBT 持久缓存由 a64shim 直接读写 App 共享文件,目录和访问时间不进入 supervisor.db 或 filesystem.db,见[缓存架构](cache/architecture.md)。容器删除只清理容器自身管理记录;所有权、xattr、l2s 和翻译缓存均不按容器清除。文件属性由 FileBackend 按原 inode 生命周期管理。

## Worker 出生记录

| 表 | 字段与约束 |
|---|---|
| workers | worker_id TEXT PRIMARY KEY；role_key TEXT NOT NULL；arguments_json TEXT NOT NULL；component TEXT NULL UNIQUE；state TEXT NOT NULL；instance_token TEXT NULL；pid/uid INTEGER NULL |
| containers | id TEXT PRIMARY KEY；spec_json TEXT NOT NULL；status/exit_code INTEGER；logical_capacity INTEGER，首次协商后固定 |
| sentries | worker_id TEXT PRIMARY KEY / FK → workers；container_id TEXT NOT NULL UNIQUE / FK → containers |
| gofers | worker_id TEXT PRIMARY KEY / FK → workers；sentry_id TEXT NOT NULL UNIQUE / FK → sentries |
| executors | worker_id TEXT PRIMARY KEY / FK → workers；sentry_id TEXT NOT NULL / FK → sentries |
| supervisor_state | singleton INTEGER PRIMARY KEY，固定0；boot_count INTEGER NOT NULL |

workers公共行已足以表达一个普通Role实例。当前三张容器关系表由Supervisor的容器领域维护，不能将“每个Role必须有一张表”设为框架约束。未来GPU是否需要持久化业务关系随实际功能设计。

RoleKey来自自己的注册定义，是稳定字符串，无中央枚举。arguments_json使用kotlinx.serialization编码角色的不可变出生参数；Factory提供该参数类型的KSerializer，Supervisor统一写入/读取，不通过角色专属DAO或按RoleKey写when。Parcelable仅用于Binder传参，不将Parcel字节存DB。角色参数依旧有自己的类型，不是全角色可空字段集合或万能JSON配置。

快照恢复限定同一安装、同一次设备启动；部署卸载重装，BOOT_COUNT改变先退役旧Worker，不做数据迁移。FD、Binder、运行窗口地址和native堆指针不进入快照。容器关系与worker出生公共行在Supervisor同一短事务登记。

gofers.sentry_id的UNIQUE保持一个sentry至多一个gofer；运行Kernel为一对一。多个executor可属于同一sentry。nativeThreads从固定ExecutorRole参数快照取得，不再另存一份出生线程参数。容器从当前业务关系推导，不给所有Worker添加无类型parent_worker_id。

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

文件恢复记录由同源 FileBackend 独占解释,Supervisor 不参与恢复和属性清理。显式 guest fsync 经后端同步原 FD 并对 filesystem.db 执行 SQLite FULL checkpoint,不再顺带刷 supervisor.db,错误原样返回;普通操作继续 WAL/NORMAL,进程恢复与掉电持久化的边界见[操作恢复](filesystem/recovery.md)。

## 各自进程的 SQLite 引擎

Supervisor 在独立的 `:supervisor` 进程使用 Room 的系统 SQLite,只打开 supervisor.db;UI 不初始化 Go。Sentry 与 Gofer 在各自 Worker 进程使用 Go 的 modernc SQLite,只打开 filesystem.db。两边不再打开同一个文件,原先"同一进程不能让两套独立引擎同时打开它"的约束随之解除;跨进程也不再经同一 POSIX 锁协议协调,各库的 WAL 由各自持有者独立推进,见 [SQLite 的说明](https://www.sqlite.org/howtocorrupt.html)。

因此 App 只计算默认测试 rootfs 的位置,内容准备在实际 Gofer 首次挂载前执行。资源仍从原 APK assets 读取,不引入准备用 Worker、跨语言 SQL 代理或新元数据 RPC。
