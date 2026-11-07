# 宿主文件系统原语成本

[文档目录](../README.md) · [宿主文件系统](../storage/filesystem/architecture.md) · [appfs 宿主操作与元数据](../storage/filesystem/backend.md) · [术语表](../guide/glossary.md)

**数据读取接近一次 syscall 往返的成本；目录枚举约为原生的 10 倍；stat、open、rename 等名字与属性操作仍比原生慢数十倍。共享属性缓存减少了重复 SQL，宿主路径重验、锁与写事务仍然存在。**

```mermaid
flowchart LR
    P["路径类操作：stat / open / rename"] --> L["逐级核对宿主路径与锁"]
    L --> D["共享属性缓存或 SQLite"]
    F["已有 FD 的数据操作"] --> H["宿主 pread / pwrite"]
    H --> C["必要时清除文件 capability"]
```

图中是操作路径，不是耗时比例。FD 是打开文件的句柄；capability 是文件携带的 Linux 特权属性。

## 每次操作的耗时

条件：真机 951bc1ce0622，`c0`（两颗 A78），源码 `c7ec5b6`，release 独立执行器与 Go Sentry/appfs（[hosted-tests](../../shim/tools/hosted-tests/README.md)，不是 APK）；同一静态 A64 程序在 `/data` 目录下建 500 个 4 KiB 文件，每项循环 500 次、程序内预热一轮后取五轮中位数，原生与 Hosted 交替各三个进程取中位数。Hosted 每次均从新的数据目录开始，驱动与 guest 退出码均为 0。

| 操作 | 原生 | Hosted（appfs） | 倍数 |
|---|---:|---:|---:|
| `stat` 两级路径上的文件 | 1.88 µs | 183 µs | 97× |
| `stat` 一级目录 | 1.27 µs | 113 µs | 89× |
| `open` + `close` | 3.07 µs | 203 µs | 66× |
| 已打开 FD 的 4 KiB `pread` | 0.51 µs | 3.85 µs | 8× |
| 已打开 FD 的 4 KiB `pwrite` | 0.95 µs | 25.4 µs | 27× |
| `readdir` 每个目录项 | 0.39 µs | 4.02 µs | 10× |
| `rename` 往返一对 | 26.5 µs | 0.996 ms | 38× |
| `link` + `unlink`（link2symlink 模拟） | 不允许 | 4.04 ms | — |
| `unlink` | 未测 | 2.42 ms | — |

原生侧以 shell 身份运行，宿主拒绝创建硬链接（Permission denied），因此 `link` 一行没有原生对照，程序随后的 `unlink` 也未执行。Hosted 的硬链接经 [link2symlink](../storage/hardlinks/architecture.md) 模拟。

同一完整文件程序的 guest 运行时间为 **19.55 s**，包括启动与关闭为 **19.70 s**。这是当前绝对成本：原生路径未完成全部操作，不能给出完整程序的原生倍数。

## 成本在哪里

条件：同一设备、源码、输入与 c0 配置，`simpleperf record -e cpu-clock -f 4000` 覆盖整个 Hosted 进程树，不带调用栈；记录 77,398 个样本、丢样 0。采样运行只用于下面的 CPU 比例，不混入上表的未采样时延。

| 部分 | 占 CPU 样本 |
|---|---:|
| 内核（未解析符号） | 37.3% |
| SQLite（modernc 及其 libc 实现）与 `database/sql` | 29.3% |
| Go 运行时与同步 | 16.3% |
| 执行端 Rust | 4.8% |
| appfs 自身逻辑 | 2.9% |
| 其余（含匿名生成码与其他库） | 9.5% |

`InteropModeShared` 仍要求逐级重验已缓存的 dentry，每一级保留宿主 lookup、statx 和固定桶 flock。[共享属性缓存](../storage/metadata/concurrency.md#元数据缓存如何保持一致)在锁内核对 SQLite 版本，复用虚拟 UID/GID、l2s 计数和“没有待恢复操作”的结果；版本变化时重新查询。名称变更仍须写入事务和恢复记录，`pwrite` 的 capability 清除也仍访问共享库。数据读取和映射不经过这些属性查询。

CPU 比例覆盖整个程序，不能直接按比例拆分单次 stat 的墙钟延迟，也不能把未归因部分当作不可优化的成本。

## 覆盖缺口

| 缺口 | 影响 |
|---|---|
| 内核符号受设备权限限制 | 不能区分宿主 lookup、statx、flock 与调度各占多少 |
| 匿名生成码未逐 guest 指令归属 | 其余样本尚不能全部归因 |
| APK 性能 | 正确性已走 APK assets 和完整产品路径；上表性能来自独立 Hosted |
| 并发吞吐与更大工作集 | 并发与恢复正确性已有用例；频繁写入造成的缓存失效、超过容量的扫描及锁等待尚未单独计时 |
| 增量驻留内存 | 缓存和连接数量有界，新增驻留内存尚未单独测量 |
