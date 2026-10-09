# Supervisor 的 Worker 记录

[数据库](supervisor-database.md) · [Role框架](worker-role-framework.md) · [生命周期](process-lifecycle.md)

**出生与生命周期由Supervisor记录；Role不承担框架出生记录存储。一个新Role不需要Room实体或DAO即可成为Worker。**

```mermaid
flowchart TB
    Manager["WorkerManager"] --> Store["WorkerStore / 共同出生记录"]
    Store --> W["workers<br/>身份 / RoleKey / 参数快照 / 状态"]
    Container["Supervisor容器领域"] --> Relations["sentries / gofers / executors<br/>仅当前容器关系"]
    Relations --> W
    Registry["RoleFactoryRegistry"] --> Restore["按RoleKey查Factory<br/>KSerializer恢复类型明确的参数"]
    W --> Restore
```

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

| 内容 | 所有者 / 存放处 |
|---|---|
| 公共状态、出生参数与令牌 | Supervisor / WorkerStore；当前后端为Room |
| 当前容器关系 | Supervisor的容器业务DAO；与Role抽象无依赖 |
| RoleFactory | RoleFactoryRegistry只读map；Factory无Context、存储连接或角色运行资源 |
| Role | 所属Worker，持有Context、参数、业务Binder/作用域/资源，可按业务需要使用DB |
| 原Binder/重要绑定 | WorkerManager及sentry子引用，不持久化 |
| executor Active/Cleaning/Idle/Retiring | 原sentry池内存，借出/归还零Room/Binder |
| guest PID/task/context | gVisor / 原systrap，不是Worker记录 |

公共状态和受影响行数条件更新，FK使用RESTRICT，按实际生命周期回收；没有trigger、租约或自注册。已回收实例及时删公共记录，当前容器关系按依赖顺序清除，避免guest fork累积无限历史。

BOOT_COUNT改变时旧进程已终结：同一事务退役Worker/当前关系，活容器置stopped；保留缓存和宿主文件元数据。只有Supervisor理解这个存储/恢复策略，角色不承担框架出生恢复；自己的业务仍可使用数据库。
