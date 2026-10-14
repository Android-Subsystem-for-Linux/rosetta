# DBT 共享文件缓存

[文档目录](../../README.md) · [目录与缓存包](storage.md) · [并发与回收](concurrency.md)

**a64shim 直接管理 App 范围的共享文件缓存。相同内容与编译条件跨容器复用；Sentry、D-Bus 和数据库不参与 DBT 持久缓存。**

```mermaid
flowchart TB
    K["Kotlin ExecutorRole<br/>Context.dataDir"] --> A["a64shim 初始化<br/>Rust 内部拼缓存路径"]
    A --> E["执行线程<br/>本地已准备代码 / 未命中则编译"]
    E -.有界队列.-> B["本进程 a64-cache<br/>预取 / 解码 / 合批保存"]
    B --> F["App 共享文件缓存"]
    Other["其他容器 / executor<br/>自己的 a64-cache"] --> F
```

共享的是可重定位的翻译结果，不是寄存器、guest 内存、FD、执行入口或本进程指针。映射关联表及其闲置 FD 缓存继续按 [FilesUpdated](../../ipc/mapping-files.md) 工作；systrap、LISAFS、内存文件、seccomp 和 assets 来源保持各自契约。

## 初始化

Kotlin 将 `Context.dataDir.absolutePath` 作为明确的 UniFFI 字符串参数传给 `Executor`，Rust 自己拼接缓存路径。`ExecutorBootstrap` PB、Worker 出生参数和 Room 表不增加缓存字段。Supervisor 只管理进程与容器，不装载 Rust 缓存库、不负责删除缓存。

同一 App 安装中的 executor 共享同一个根目录，按[兼容身份](storage.md#缓存身份)查找。容器删除、同名重建、executor 退出和 Supervisor 重连都不清除共享缓存；回收由 Rust 的后台预算整理与 Android 缓存清理完成。

## 访问流程

```mermaid
sequenceDiagram
    participant E as 执行线程
    participant B as 本进程 a64-cache
    participant F as 共享文件目录
    E->>E: 查询已准备代码
    E-->>B: 未命中时 try_send(group)
    E->>E: 立即继续本地编译
    B->>F: 只枚举该 group 的正式包
    F-->>B: 打开的完整文件
    B->>B: 有界读取、解码，安装本地准备区
    E-->>B: 新翻译结果入有界队列
    B->>B: 归一化、合批、编码
    B->>F: 写唯一临时文件，完成后原子 rename
```

执行线程不访问磁盘、不枚举目录、不等待存储。本地已加载集合和短暂 miss 节流有界；其他进程新发布的包，在下一次需要该 group 时发现。不维护全量目录副本、修订序号、订阅、推送或独立持久账本。

## Box64 的依据

参考[固定版本的磁盘缓存实现](https://github.com/ptitSeb/box64/blob/c6a8c4472f74f9ad204d35195f084b5f996b12e3/src/tools/dynacache.c)，采用以下原则：

| Box64 实现 | 采用的原则 |
|---|---|
| 同用户、同缓存目录下共用正式文件，名字由原文件与翻译设置决定 | 同一 App 共用缓存，不增加容器或进程身份 |
| 文件包含块目录、兼容信息和校验值 | 目录定位包、包内定位块，不引入独立数据库 |
| 唯一临时文件写完后 rename | 只发布完整包，读者忽略临时文件 |
| 加载时校验兼容性与内容，随后重定位 | 沿用现有源码身份、包解码和重定位契约 |
| 读取成功更新 mtime，扫描目录淘汰 | 后台近似回收，不追求事务式精确 LRU 或瞬时硬配额 |

来源：[缓存命名、读写与整理](https://github.com/ptitSeb/box64/blob/c6a8c4472f74f9ad204d35195f084b5f996b12e3/src/tools/dynacache.c)、[首次映射加载与映射回收保存](https://github.com/ptitSeb/box64/blob/c6a8c4472f74f9ad204d35195f084b5f996b12e3/src/tools/env.c#L868-L895)。Box64 的 PID 只用于临时文件防重名，其进程内 mutex 不构成跨实例的全局事务。

## 实现入口

| 层 | 职责 |
|---|---|
| `runtime/cache/CacheRuntime` | `start(data_dir, capacity, hwcap1, hwcap2)`；`candidate/prefetch/store` 与有界后台 |
| `runtime/sys/cache.rs` 的 CacheStorage | `load_group/store_batch/maintain`：读取、完整发布、预算整理 |
| Kotlin ExecutorRole | 从 Context 提供 dataDir；不复制 Rust 路径或格式 |

并发发布、SIGKILL、短读/坏包、ENOSPC、读期间 unlink、Android 清缓存与跨实例导入统一见[验收](../../development/validation.md)。
