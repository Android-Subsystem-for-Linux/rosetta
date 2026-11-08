# 宿主文件系统原语成本

[文档目录](../README.md) · [宿主文件系统](../storage/filesystem/architecture.md) · [appfs 宿主操作与元数据](../storage/filesystem/backend.md) · [术语表](../guide/glossary.md)

**数据读取接近一次 syscall 往返的成本；目录枚举约为原生的 6 倍；stat、open、rename 等名字与属性操作仍比原生慢 10–26 倍。版本检查已不经过 SQL，主要成本是逐级重验宿主路径的桶锁与恢复记录查询。**

```mermaid
flowchart LR
    P["路径类操作：stat / open / rename"] --> L["逐级核对宿主路径与锁"]
    L --> D["共享属性缓存或 SQLite"]
    F["已有 FD 的数据操作"] --> H["宿主 pread / pwrite"]
    H --> C["必要时清除文件 capability"]
```

图中是操作路径，不是耗时比例。FD 是打开文件的句柄；capability 是文件携带的 Linux 特权属性。

## 每次操作的耗时

条件：真机 951bc1ce0622，`c0`（两颗 A78），源码 `79099d3`，release 独立执行器与 Go Sentry/appfs（[hosted-tests](../../shim/tools/hosted-tests/README.md)，不是 APK）；同一静态 A64 程序在 `/data` 目录下建 500 个 4 KiB 文件，每项循环 500 次、程序内预热一轮后取五轮中位数，原生与 Hosted 交替各三个进程取中位数。Hosted 每次均从新的数据目录开始，驱动与 guest 退出码均为 0。

| 操作 | 原生 | Hosted（appfs） | 倍数 |
|---|---:|---:|---:|
| `stat` 两级路径上的文件 | 1.88 µs | 39.4 µs | 21× |
| `stat` 一级目录 | 1.30 µs | 22.0 µs | 17× |
| `open` + `close` | 3.08 µs | 56.4 µs | 18× |
| 已打开 FD 的 4 KiB `pread` | 0.51 µs | 3.77 µs | 7.4× |
| 已打开 FD 的 4 KiB `pwrite` | 0.96 µs | 24.8 µs | 26× |
| `readdir` 每个目录项 | 0.40 µs | 2.40 µs | 6× |
| `rename` 往返一对 | 26.2 µs | 262 µs | 10× |
| `link` + `unlink`（link2symlink 模拟） | 不允许 | 3.22 ms | — |
| `unlink` | 未测 | 1.99 ms | — |

原生侧以 shell 身份运行，宿主拒绝创建硬链接（Permission denied），因此 `link` 一行没有原生对照，程序随后的 `unlink` 也未执行。Hosted 的硬链接经 [link2symlink](../storage/hardlinks/architecture.md) 模拟。

同一完整文件程序的 guest 运行时间为 **13.48 s**，包括启动与关闭为 **13.62 s**。这是当前绝对成本：原生路径未完成全部操作，不能给出完整程序的原生倍数。

## 成本在哪里

条件：同一设备、源码与 c0 配置，`shim/tools/hosted-tests` 的驱动加 `-cpuprofile`，对 Sentry 进程（Go）采样整个 fsbench；共 7.73 s 样本。采样运行只用于下面的比例，不混入上表的未采样时延。

| Sentry 进程内的部分 | 占 Go CPU 样本 |
|---|---:|
| 宿主系统调用（内核侧） | 52.3% |
| SQLite（modernc 及其 libc 实现）与 `database/sql` | 26.8% |
| Go 运行时、标准库与同步 | 14.5% |
| Sentry VFS 与内核语义 | 4.3% |
| appfs 自身逻辑 | 2.1% |
| 其余 | 0.1% |

`InteropModeShared` 仍要求逐级重验已缓存的 dentry，每一级保留宿主 lookup、statx 与固定桶 flock；这是宿主系统调用占一半的原因。SQLite 的剩余部分几乎都在写事务：`link`/`unlink` 与名字变更要写操作记录并提交，读取路径的版本检查已不经过 SQL。属性视图仍按 inode 缓存并在提交计数变化时清空；数据读取和映射不经过这些属性查询。

该表只覆盖 Sentry 进程；执行端（Rust 与生成码）与其他进程不在 Go 样本内，不能据此推算整机比例。CPU 比例覆盖整个程序，也不能直接按比例拆分单次 stat 的墙钟延迟。

## 覆盖缺口

| 缺口 | 影响 |
|---|---|
| 内核符号受设备权限限制 | 不能区分宿主 lookup、statx、flock 与调度各占多少 |
| 执行端与内核的整机比例 | `-cpuprofile` 只覆盖 Sentry 的 Go 进程；执行端 Rust、生成码与内核份额未在同一次测量中归因 |
| APK 性能 | 正确性已走 APK assets 和完整产品路径；上表性能来自独立 Hosted |
| 并发吞吐与更大工作集 | 并发与恢复正确性已有用例；频繁写入造成的缓存失效、超过容量的扫描及锁等待尚未单独计时 |
| 增量驻留内存 | 缓存和连接数量有界，新增驻留内存尚未单独测量 |
