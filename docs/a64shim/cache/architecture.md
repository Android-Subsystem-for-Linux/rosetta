# DBT 共享缓存数据库

[文档目录](../../README.md) · [存储与缓存包](storage.md) · [并发与回收](concurrency.md)

**a64shim 在 App 的 `databases/cache.db` 中共享可重定位的翻译结果。SQLite 保存完整 BLOB 和索引；执行线程只访问进程内准备区，未命中立即本地翻译。**

```mermaid
flowchart TB
    K["Kotlin ExecutorRole<br/>Context.dataDir"] --> A["a64shim 初始化<br/>Rust 拼接 databases/cache.db"]
    A --> E["执行线程<br/>已准备代码 / 本地翻译"]
    E -.有界队列.-> B["本进程 a64-cache<br/>预取 / 解码 / 合批保存"]
    B --> DB[("cache.db<br/>BLOB / group 索引 / 淘汰索引 / 用量")]
    Other["其他 executor<br/>自己的后台连接"] --> DB
```

共享内容不含寄存器现场、guest 内存、FD、执行入口或本进程指针。Sentry、Binder/D-Bus 和 Supervisor 不参与缓存存储。映射关联表继续按 [FilesUpdated](../../ipc/mapping-files.md) 工作；缓存没有容器分区，容器删除和 executor 退出不清理共享结果。

## 初始化与所有权

Kotlin 将 `Context.dataDir.absolutePath` 传给 `Executor`。路径只在 Rust 定义，不增加 Worker 出生字段、PB 字段或 Room DAO。每个 executor 的后台线程按需打开一个长期连接，退出时关闭；数据库不可用不阻止 guest 本地翻译。

`cache.db` 的 schema 只在 `a64shim/src/runtime/sys/cache.sql` 定义，由 Rust 的 bundled SQLite 执行。Room 只打开 supervisor.db，Go 只打开 filesystem.db；三种引擎不打开彼此的文件。[数据库职责](../../storage/database.md)

## 访问流程

```mermaid
sequenceDiagram
    participant E as 执行线程
    participant B as 本进程 a64-cache
    participant DB as cache.db
    E->>E: 查询进程内候选
    E-->>B: try_send(group)
    E->>E: 继续本地翻译
    B->>DB: group 索引分页查询，逐包读取
    DB-->>B: 自有 BLOB 字节，结束读事务
    B->>B: 校验、解码、填入准备区
    E-->>B: 新翻译结果进入有界队列
    B->>B: 归一化、合批、编码
    B->>DB: 短写事务：淘汰、写完整 BLOB、更新用量
    DB-->>B: 整批提交后才标记已保存
```

执行线程不调用 SQLite、不等待数据库锁、不做磁盘 I/O。后台读事务不跨越解码和准备区互斥锁。没有全库目录副本、修订订阅、轮询或缓存 RPC；其他进程的新内容在下一次预取该 group 时发现。

## 实现入口

| 层 | 职责 |
|---|---|
| `runtime/cache/CacheRuntime` | 准入、进程内候选、有界队列、合批包编解码 |
| `runtime/sys/cache.rs` 的 CacheStorage | SQLite 连接、group 查询、事务发布、配额与日志准入 |
| `runtime/sys/cache.sql` | BLOB 表、索引、用量及事务内计数触发器 |
| Kotlin ExecutorRole | 从 Context 提供 dataDir |

跨实例导入、SIGKILL、坏包、SQLite FULL、共享配额及日志回收见[验收](../../development/validation.md)。
