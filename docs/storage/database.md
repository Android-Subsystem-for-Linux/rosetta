# 应用数据目录里保存什么

[文档目录](../README.md) · [decorfs](decorfs/overview.md) · [安全模型](../architecture/security.md) · [术语表](../guide/glossary.md)

**Rosetta 在 App 数据目录下有三类持久数据：Supervisor 的管理库 `supervisor.db`、executor 的翻译缓存 `code_cache/shim/`，以及 decorfs 的文件属性目录 `filesystem/`。** `supervisor.db` 由 Kotlin 的 Room 定义和执行 SQL，位于 `<dataDir>/databases/`；翻译缓存的文件格式只归 Rust 的 shim，见[持久缓存的文件](../shim/cache.md#持久缓存的文件)；decorfs 不使用数据库，`filesystem/` 的格式只归 Go 的 decorfs，见[存储布局](decorfs/layout.md)。容器删除后，其他容器仍可复用共享文件属性与翻译产物。

```mermaid
flowchart LR
    S["Supervisor：Kotlin / Room"] --> M[("supervisor.db<br/>Worker 进程树与启动记录")]
    E["executor 缓存线程：Rust"] --> C[("code_cache/shim/<br/>按代追加的翻译包")]
    D["Sentry：decorfs"] --> F[("filesystem/<br/>state 页与 256 个桶表")]
```

| 数据 | 保存内容 | 定义与执行者 | 引擎与配置 |
|---|---|---|---|
| `supervisor.db` | workers、supervisor_state | Room 定义管理表并生成 DAO，只有 Supervisor 写业务数据 | AndroidSQLiteDriver（系统 SQLite），WAL，`synchronous=NORMAL`，busy timeout 5 秒 |
| `code_cache/shim/` | 按代追加的翻译包与索引 | shim 的缓存线程 | 追加写文件，目录 `flock` |
| `filesystem/` | guest owner、xattr、l2s 计数、待办记录与承载对象 | Go 的 decorfs | 共享 mmap 与目录 `flock`，见[并发协调](decorfs/concurrency.md) |

DAO 是数据库访问对象，由 Room 根据 schema 和查询生成。各进程共用 Android UID，数据所有权由代码职责约束。每个数据库只由一套引擎打开，连接池互不共享，也没有跨数据库事务。同一 dataDir 只由同一次构建的进程共享；版本升级时清除应用数据后重装，从空数据开始，备份与设备迁移排除整个数据域。

## supervisor.db：事务与 Worker 出生记录

```mermaid
flowchart LR
    R["短事务预留 Worker 与组件"] --> C["提交"]
    C --> B["事务外执行 Binder、绑定和初始化"]
    B --> U["短事务更新状态"]
    B -->|失败| D["停止原实例并确认死亡"]
    D --> F["事务释放组件占用"]
```

Worker 的启动记录与它的父进程、名字在同一短事务中提交。事务不包住 Binder、文件 I/O、角色回调或死亡等待，也不反向获取管理器锁。高频 executor 借出与归还只改 Sentry 内存，不写 Room。

启动快照描述一次固定角色的 Worker 实例，恢复时用来核对原实例身份：

| 数据 | 契约 |
|---|---|
| WorkerId、role_key | 标识实例及角色；角色名来自 Factory 注册，不使用中央角色枚举 |
| arguments_json | Factory 提供 KSerializer，用 kotlinx.serialization 保存不可变启动参数；Sentry 的参数含 OCI 原文与 runsc 的 bundle 路径，供 [state 快照](../ipc/runsc-grpc.md#state) 使用 |
| parent、name | 创建者的 WorkerId，顶层为空；全表唯一的 Worker 名字（支持顶层与子 Worker），见[进程树](../workers/management.md#进程树) |
| component | 所有角色共用唯一约束；原实例死亡后才释放槽位 |
| state、instance_token、pid/uid | 保存生命周期状态与诊断身份，不能代替原 Binder 的死亡确认 |
| exit_code | Worker 经 `IWorkerHost.exited` 报告的退出码；命名顶层 Worker 死亡后与 DEAD 记录一起保留 |
| supervisor_state.boot_count | 限定同一次设备启动内的恢复，设备重启后的处理见[生命周期](../workers/lifecycle.md#设备重启) |

FD、Binder、地址窗口和 native 指针不进入快照；Parcelable 只用于 IPC，Parcel 字节不存入数据库。启动、认养与停止顺序见[管理链](../workers/management.md)和[生命周期](../workers/lifecycle.md)。

## code_cache/shim：翻译缓存

所有 executor 共享同一目录，由 Rust 直接读写，写入用目录 `flock` 串行化；格式、预算与崩溃处理见[持久缓存的文件](../shim/cache.md#持久缓存的文件)。目录在 Android 的 `code_cache` 下，平台在 App 升级时清空它，与编译器指纹随版本变化的情况一致。缓存按编译条件和来源内容复用，不按容器分区。

## 删除与退出时数据怎样处理

| 事件 | 处理 |
|---|---|
| 删除容器 | 停止它的 Sentry 及 executor 子进程，删除它们的记录；不清理文件属性和翻译缓存 |
| 删除文件名字 | 属性仍跟随真实 inode，原 FD、映射或其他硬链接可能继续使用它 |
| 确认新 inode 创建 | decorfs 重置同一 dev/ino 的旧属性，见 [inode 生命周期](decorfs/ownership.md#inode-生命周期) |
| executor 退出 | 已追加的完整包保留供其他实例复用，写到一半的包只占空间、不被索引 |
| 进程崩溃或掉电 | 数据库按 SQLite WAL 语义恢复；翻译缓存不 fsync，掉电丢失的尾部按未命中处理；decorfs 的范围见[同步与持久化](decorfs/layout.md#同步与持久化) |
