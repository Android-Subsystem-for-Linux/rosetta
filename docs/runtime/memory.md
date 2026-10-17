# 内存文件与 FD

[文档目录](../README.md)

**动态内存文件直接创建普通 memfd。DBT 持久缓存由 executor 的后台直接读写 cache.db 中的 BLOB。**

```mermaid
flowchart TB
    S["sentry"] --> MF["memfd_create / CLOEXEC<br/>原 pgalloc MemoryFile"]
    MF --> Shared["systrap 共享区"]
    MF --> Guest["guest / 独立 tmpfs 页面"]
    Shared --> E["Worker / executor"]
    Guest --> E
    E --> JIT["JIT arena<br/>memfd / 原 W^X 发布"]
    E --> Cache["a64-cache 后台"]
    Cache --> Files["cache.db<br/>完整 BLOB / 事务发布"]
```

| 对象 | 创建 / 传递 | 生命周期 |
|---|---|---|
| systrap 共享区 | Sentry CreateMemFD，原共享布局，经 Binder 一次交付 executor，作为同一关联表的引导条目 | 引用归零并完成[原 executor 死亡确认](../workers/executor-pool.md#最终退役)后回收，可增长，不加内容 seal |
| guest/tmpfs MemoryFile | 普通 memfd，原 pgalloc；通过[映射关联表](../ipc/mapping-files.md)按需批量交付，稳定映射复用 | 扩容、打洞、清零与复用沿上游，不启用磁盘后端 |
| sentry 内部 MemoryFile | 普通 memfd | 原本地生命周期 |
| JIT code arena | executor 自有普通 memfd / 原 W^X 管理 | 翻译代码发布与执行引用由原机制管理 |
| DBT 持久缓存 | executor 后台持有 SQLite 连接，复制完整 BLOB 后结束读事务再解码 | 已解码数据归本进程所有；数据库不作为 guest 映射源或可执行代码区 |
| gofer/stdio | 真实普通文件/流 FD | 保留真实文件语义，不视为内存降级 |

memfd_create 失败直接返回真实错误；不按 SDK、readlink、NDK 后端或共享写回试探另一种存储。产品不调用 ASharedMemory_create，不实现 ashmem 大小或保护接口。

```mermaid
flowchart LR
    Create["memfd"] --> Grow["ftruncate / 原 pgalloc"]
    Grow --> Map["MAP_SHARED / 原 futex"]
    Map --> Release["解除各方映射 / 关闭各方 FD"]
    Release --> Last["最后引用消失，内核回收"]
```

仅重启界面或 Supervisor 不保证释放存活 Worker 的引用。动态内存没有宿主临时目录、命名创建/unlink 或残留扫描；[持久缓存数据库](../storage/cache/concurrency.md)不承载 MemoryFile 或 assets 原始资源。

gVisor 上游 pgalloc/memutil 的通用实现保留，包括上游自带 DiskBackedFile 选项；本产品不选它。不能误删上游回收/清零能力或独立的 Android 兼容。

assets 仍运行时从 API 读取，只进入内存 blob/独立 guest tmpfs，不产生宿主资源副本。

[映射 FD](../ipc/mapping-files.md#引用与回收)与[缓存数据库](../storage/cache/concurrency.md#发布与读取)分别管理所有权。活跃映射引用不按闲置预算淘汰；闲置索引使用 simplelru，容量与保留集合按负载和原生 FD 余量调整；有界影子模型只存统计元数据，不持实际 FD 或页引用。Sentry 只在必要交付期间固定额外 dup；最后 FD/映射释放后才回收底层资源。
