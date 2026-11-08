# 宿主文件系统原语成本

[文档目录](../README.md) · [宿主文件系统](../storage/filesystem/architecture.md) · [appfs 宿主操作与元数据](../storage/filesystem/backend.md) · [术语表](../guide/glossary.md)

**数据读取接近一次 syscall 往返的成本；目录枚举约为原生的 6.5 倍；stat、open、rename 等名字与属性操作仍比原生慢 25–67 倍。主要成本是逐级重验宿主路径时的桶锁与 SQLite 读事务。**

```mermaid
flowchart LR
    P["路径类操作：stat / open / rename"] --> L["逐级核对宿主路径与锁"]
    L --> D["共享属性缓存或 SQLite"]
    F["已有 FD 的数据操作"] --> H["宿主 pread / pwrite"]
    H --> C["必要时清除文件 capability"]
```

图中是操作路径，不是耗时比例。FD 是打开文件的句柄；capability 是文件携带的 Linux 特权属性。

## 每次操作的耗时

条件：真机 951bc1ce0622，`c0`（两颗 A78），源码 `90a2a2e`，release 独立执行器与 Go Sentry/appfs（[hosted-tests](../../shim/tools/hosted-tests/README.md)，不是 APK）；同一静态 A64 程序在 `/data` 目录下建 500 个 4 KiB 文件，每项循环 500 次、程序内预热一轮后取五轮中位数，原生与 Hosted 交替各三个进程取中位数。Hosted 每次均从新的数据目录开始，驱动与 guest 退出码均为 0。

| 操作 | 原生 | Hosted（appfs） | 倍数 |
|---|---:|---:|---:|
| `stat` 两级路径上的文件 | 1.90 µs | 127 µs | 67× |
| `stat` 一级目录 | 1.28 µs | 81.4 µs | 64× |
| `open` + `close` | 3.06 µs | 140 µs | 46× |
| 已打开 FD 的 4 KiB `pread` | 0.51 µs | 3.76 µs | 7× |
| 已打开 FD 的 4 KiB `pwrite` | 0.95 µs | 24.3 µs | 26× |
| `readdir` 每个目录项 | 0.40 µs | 2.57 µs | 6.5× |
| `rename` 往返一对 | 26.5 µs | 652 µs | 25× |
| `link` + `unlink`（link2symlink 模拟） | 不允许 | 3.68 ms | — |
| `unlink` | 未测 | 2.05 ms | — |

原生侧以 shell 身份运行，宿主拒绝创建硬链接（Permission denied），因此 `link` 一行没有原生对照，程序随后的 `unlink` 也未执行。Hosted 的硬链接经 [link2symlink](../storage/hardlinks/architecture.md) 模拟。

同一完整文件程序的 guest 运行时间为 **16.80 s**，包括启动与关闭为 **16.94 s**。这是当前绝对成本：原生路径未完成全部操作，不能给出完整程序的原生倍数。

## 成本在哪里

条件：同一设备、源码与 c0 配置，`simpleperf record -e cpu-clock -f 4000` 覆盖整个 Hosted 进程树，不带调用栈；记录 65,992 个样本、丢样 0。采样运行只用于下面的 CPU 比例，不混入上表的未采样时延。

| 部分 | 占 CPU 样本 |
|---|---:|
| 内核（未解析符号） | 33.8% |
| SQLite（modernc 及其 libc 实现）与 `database/sql` | 32.2% |
| Go 运行时、标准库与同步 | 15.5% |
| Sentry 其余（VFS、kernel 与文件系统框架） | 8.2% |
| 执行端（Rust 与生成码） | 6.3% |
| appfs 自身逻辑 | 3.3% |
| 其余（vdso、其他库） | 0.7% |

`InteropModeShared` 仍要求逐级重验已缓存的 dentry。每次操作在每一级都要取桶锁并核对一次元数据版本：`PRAGMA data_version` 是 SQLite 读事务，经 `database/sql` 至少一次内存分配与若干次接口转换，stat 一个四级路径就要执行 3–4 次。[共享属性缓存](../storage/metadata/concurrency.md#元数据缓存如何保持一致)在版本不变时避免按 inode 的查询，但版本检查本身仍在每次取锁后执行；名称变更仍须写入事务和恢复记录，`pwrite` 的 capability 清除也仍访问共享库。数据读取和映射不经过这些属性查询。缓存虚拟属性、名字查询与操作表读取如上表所示，是除内核外最大的两部分。

CPU 比例覆盖整个程序，不能直接按比例拆分单次 stat 的墙钟延迟，也不能把未归因部分当作不可优化的成本。把版本检查移出每次取锁需要新的桶内共享版本计数；这属于协调机制的重新设计，尚未实施。

## 覆盖缺口

| 缺口 | 影响 |
|---|---|
| 内核符号受设备权限限制 | 不能区分宿主 lookup、statx、flock 与调度各占多少 |
| 匿名生成码未逐 guest 指令归属 | 其余样本尚不能全部归因 |
| APK 性能 | 正确性已走 APK assets 和完整产品路径；上表性能来自独立 Hosted |
| 并发吞吐与更大工作集 | 并发与恢复正确性已有用例；频繁写入造成的缓存失效、超过容量的扫描及锁等待尚未单独计时 |
| 增量驻留内存 | 缓存和连接数量有界，新增驻留内存尚未单独测量 |
