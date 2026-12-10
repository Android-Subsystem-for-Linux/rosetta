# 内存文件与 FD

[文档目录](../../README.md) · [术语表](../../guide/glossary.md)

**动态内存文件直接创建普通 memfd，创建失败返回错误；没有普通文件、ashmem 或磁盘后端。**

```mermaid
flowchart TB
    S["sentry"] --> MF["memfd_create / CLOEXEC<br/>原 pgalloc MemoryFile"]
    MF --> Shared["systrap 共享区"]
    MF --> Guest["guest / 独立 tmpfs 页面"]
    Shared --> E["Worker / executor"]
    Guest --> E
    E --> JIT["JIT arena<br/>memfd / 原 W^X 发布"]
```

| 对象 | 创建 / 传递 | 生命周期 |
|---|---|---|
| systrap 共享区 | Sentry CreateMemFD，原共享布局，经 Binder 一次交付 executor，作为同一关联表的引导条目 | 引用归零并完成[原 executor 死亡确认](../workers/executor-pool.md#最终退役)后回收，可增长，不加内容 seal |
| guest/tmpfs MemoryFile | 普通 memfd，原 pgalloc；通过[映射关联表](../ipc/mapping-files.md)按需批量交付，稳定映射复用 | 扩容、打洞、清零与复用沿上游，不启用磁盘后端 |
| sentry 内部 MemoryFile | 普通 memfd | 原本地生命周期 |
| JIT code arena | executor 自有普通 memfd / 原 W^X 管理 | 翻译代码发布与执行引用由原机制管理 |
| [共享内存字节流](../ipc/binder.md#共享内存字节流sharedbytestream) | Sentry 创建固定大小的 memfd，随流的控制 FD 一次交付 Android 消费方 | 一次输出一个环，结束或取消后随 FD 和映射释放 |
| DBT 持久缓存 | 普通文件，`code_cache/shim/<group>/` 下按代追加的数据与索引，由 executor 的 Rust 缓存线程读写，见[持久缓存的文件](../execution/cache-and-coherence.md#持久缓存的文件) | 不是 memfd：进程内只留键表，包内容留在页缓存由各 executor 共享；命中后在本进程 Arena 发布再执行 |
| decorfs/stdio | 真实普通文件/流 FD | 保留真实文件语义，不视为内存降级 |

memfd_create 失败直接返回真实错误，不试探另一种存储；产品不调用 ASharedMemory_create。

```mermaid
flowchart TB
    Create["memfd_create 创建匿名内存文件"] --> Grow["ftruncate 扩缩 · 上游 pgalloc 管理页"]
    Grow --> Map["跨进程 MAP_SHARED 共享映射与 futex"]
    Map --> Release["各方解除映射并关闭所持 FD"]
    Release --> Last["最后一个引用释放后由内核立即回收"]
```

仅重启界面或 Supervisor 不保证释放存活 Worker 的引用。动态内存没有宿主临时目录、命名创建/unlink 或残留扫描。

gVisor 上游 pgalloc/memutil 的通用实现保留，包括回收、清零能力和上游自带的 DiskBackedFile 选项，本产品不选 DiskBackedFile。Android 的 statx/membarrier/I/O 兼容在 [hostcompat](hostcompat.md)，与内存文件无关。

静态资源的只读 FD 及其回收遵循[运行期资产与 rootfs](assets-and-rootfs.md)。

## 容器内存用量

CLI 和 UI 都通过容器 Sentry 的 `ISentry.memoryUsage(full)`（Kotlin 侧经 `SentryClient.memoryUsage(full)` 解码为 `MemoryUsage`）查询内存。Sentry 为运行或暂停中的容器调用 gVisor 的 `control.Usage.Collect`，`MemoryUsage.total` 是总用量的字节数。容器尚未启动或已经退出时，查询返回错误。

默认查询读取 MemoryFile 已分配的字节数 `Unknown` 和 gVisor 记账的 `Mapped`。详细查询按 gVisor 类别拆分内存，沿用上游扫描限频。这个口径涵盖 gVisor 记账的内存，Android 进程 RSS 和 executor 的 JIT 容量另有各自的口径。
