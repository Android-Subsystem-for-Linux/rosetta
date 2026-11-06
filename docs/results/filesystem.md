# 宿主文件系统原语成本

[文档目录](../README.md) · [宿主文件系统](../storage/filesystem/architecture.md) · [appfs 宿主操作与元数据](../storage/filesystem/backend.md)

**数据读写接近一次 syscall 往返的成本；目录枚举约为原生的 9 倍；stat、open、rename 等名字与属性操作比原生慢 50–130 倍，主要花在共享属性库的 SQL 查询和逐级路径重验上。**

## 每次操作的耗时

条件：真机 951bc1ce0622，`c0`（两颗 A78），源码 `180a826`，release 独立执行器与 Go Sentry/appfs（[hosted-tests](../../shim/tools/hosted-tests/README.md)，不是 APK）；同一静态 A64 程序在 App 风格的 `/data` 目录下建 500 个 4 KiB 文件，每项循环 500 次、程序内取 5 轮中位数，原生与 Hosted 交替各 3 个进程取中位数。

| 操作 | 原生 | Hosted（appfs） | 倍数 |
|---|---:|---:|---:|
| `stat` 两级路径上的文件 | 1.91 µs | 262 µs | 137× |
| `stat` 一级目录 | 1.32 µs | 154 µs | 116× |
| `open` + `close` | 3.11 µs | 274 µs | 88× |
| 已打开 FD 的 4 KiB `pread` | 0.51 µs | 3.91 µs | 8× |
| 已打开 FD 的 4 KiB `pwrite` | 0.96 µs | 24.4 µs | 25× |
| `readdir` 每个目录项 | 0.39 µs | 3.58 µs | 9× |
| `rename` 往返一对 | 26.4 µs | 1.34 ms | 51× |
| `link` + `unlink`（link2symlink 模拟） | 不允许 | 3.99 ms | — |
| `unlink` | 未测 | 2.31 ms | — |

原生侧以 shell 身份运行，SELinux 拒绝在 `/data` 下建硬链接，因此 `link` 一行没有原生对照，程序随后的 `unlink` 也未执行。Hosted 的硬链接经 [link2symlink](../storage/hardlinks/architecture.md) 模拟。

## 成本在哪里

同一程序在源码 `597d6e4`（目录枚举仍逐项完整解析名字）上的 `simpleperf` cpu-clock 采样（4000 Hz，覆盖整个程序）：

| 部分 | 占 CPU 样本 |
|---|---:|
| 内核（宿主文件 syscall、flock 与调度） | 34.8% |
| SQLite（modernc 纯 Go 实现）与 `database/sql` | 32.0% |
| Go 运行时（分配、GC、调度） | 16.5% |
| 执行端 | 4.9% |
| appfs 自身逻辑 | 3.0% |
| 其余 | 8.8% |

机制上，`InteropModeShared` 下每次路径解析都要逐级重验已缓存的 dentry：每一级做一次宿主 lookup 与 `fstat`、取放一次固定桶的共享 flock，并用一条 SQL 查询该 inode 的稀疏所有权和模拟链接数（`store.attributes`）。`stat` 一级目录的 155 µs 基本就是一级重验的成本。`pwrite` 每次还要查询共享库中的 capability 以执行 KillPriv。目录枚举在父目录的一次共享锁下完成，普通条目只取一次宿主 statx，只有符号链接条目要按 l2s 解析承载对象。数据读写不经过 SQL，`pread` 的 4.0 µs 中约 1.9 µs 是一次 syscall 往返（见[系统调用层](shim.md#系统调用层)），其余是 Sentry 的 VFS 与内存拷贝。

当前设计按[共享属性一致性](../storage/metadata/concurrency.md)只缓存 SQL 计划、不缓存属性，因此这些查询在每次操作都重复发生。

## 覆盖缺口

| 缺口 | 影响 |
|---|---|
| 内核样本未符号化 | 不能区分宿主 lookup、`fstat`、flock 与调度各占多少 |
| APK 条件 | 只测了独立 Hosted；产品中的 Sentry 同样在 Worker 进程内运行 appfs，未单独复测 |
| 并发与多容器 | 只测单线程；共享 flock 与 SQLite 写锁在并发下的等待未测 |
