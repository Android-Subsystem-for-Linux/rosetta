# 进程与角色记录

[数据库](supervisor-database.md) · [生命周期](process-lifecycle.md) · [Supervisor](supervisor-kotlin.md)

**两张进程表记录生死；四张窄角色表记录各自必填归属与参数。管理表只由 Supervisor 写。卸载重装后从空库创建全部目标表，不做数据迁移。**

```mermaid
erDiagram
    containers ||--|| sentries : owns
    systems ||--o| sentries : sentry_role
    systems ||--o| gofers : gofer_role
    sentries ||--o| gofers : owns
    sandboxes ||--o| executors : executor_role
    sandboxes ||--o| probes : probe_role
    sentries ||--o{ executors : owns
```

一个 System 必须且只能对应 sentries/gofers 中的一条角色记录；一个 Sandbox 必须且只能对应 executors/probes 中的一条。出生记录和角色记录在专用 DAO 同一事务创建；不留裸进程、不允许改角色。GPU 角色表随其功能另行设计。

每个sentry最多一个gofer：启动前引用可为空，内核运行期间一对一；gofers.sentry_id的唯一约束禁止同一sentry创建第二个gofer。

| 表 | 字段与约束 |
|---|---|
| containers | id TEXT PK；spec_json TEXT；status INTEGER；exit_code INTEGER；logical_capacity INTEGER（首次协商后固定） |
| systems | system_id TEXT PK；role TEXT（sentry/gofer）；component TEXT NULL UNIQUE；state TEXT；process_token TEXT NULL；pid/uid INTEGER NULL |
| sandboxes | sandbox_id TEXT PK；role TEXT（executor/probe）；component TEXT NULL UNIQUE；state TEXT |
| sentries | system_id TEXT PK/FK → systems；container_id TEXT NOT NULL UNIQUE/FK → containers |
| gofers | system_id TEXT PK/FK → systems；sentry_id TEXT NOT NULL UNIQUE/FK → sentries |
| executors | sandbox_id TEXT PK/FK → sandboxes；sentry_id TEXT NOT NULL/FK → sentries；native_threads INTEGER NOT NULL |
| probes | sandbox_id TEXT PK/FK → sandboxes；operation_id TEXT NOT NULL UNIQUE |

System 的 process_token 标识可信进程的实际出生，防止把 AMS 重建当成原实例，初次连接后固定。Sandbox 不提供管理身份描述，PID/TID 仅运行协商与诊断。容器归属从 sentries 推导，不在每条子记录复制 container_id。

```mermaid
flowchart LR
    Reserve["事务：占用本家族组件<br/>创建进程 + 专属角色记录"] --> Start["STARTING"]
    Start --> Ready["READY"]
    Start --> Stop["STOPPING"]
    Ready --> Stop
    Stop --> Death["确认原实例死亡"]
    Death --> Dead["事务：DEAD<br/>component = NULL"]
```

component 表示当前占用，活实例期间固定，只有确认死亡才置 NULL。普通 UNIQUE 允许多条 NULL，无需部分索引。出生前先在事务中占用；绑定失败/超时也先回收原实例，未确认终结时保留占用。两类表分别索引、分别查询与写入，跨家族操作由Supervisor编排。

| 状态 | 存放处 | 原因 |
|---|---|---|
| STARTING/READY/STOPPING/DEAD | 各自进程表 | 启动、恢复与组件占用依据 |
| executor Active/Cleaning/Idle/Retiring | sentry 的原 subprocess 池 | 高频地址空间复用不写 SQLite、不调 Binder |
| 原 Binder 与重要绑定 | 各家族管理器、sentry 的分类型子引用 | 引用不能持久化；从存活 sentry 接续 |
| 探测结果 | Supervisor 内存、存活可信 sentry | 不跨系统升级持久缓存；probes 只记录待回收操作 |
| guest PID/task/context | gVisor / 原 systrap | 不属于 Android 进程记录 |

容器停止保留容器及 sentry 归属记录，供状态/退出回放；已回收子实例和 probe 记录及时删除，避免 fork 产生无限历史行。旧 ID 的迟到回调找不到活记录即无效。删除容器先确认全部生产者死亡、清理数据，再按 FK 顺序删除角色/进程/容器记录；失败保留容器 ID。

FK 使用 RESTRICT，回收由明确的生命周期驱动。角色一致性、状态单向转换及受影响行数由两类专用 DAO 的短事务保证；不引入 trigger、自注册或新的通知框架。

Supervisor 的设备启动记录位于 supervisor_state 单行表，保存 BOOT_COUNT；不作为统一进程表或角色路由。启动次数改变时按[设备重启边界](process-lifecycle.md#设备重启边界)一次退役两类旧进程，文件元数据与缓存分区保留。
