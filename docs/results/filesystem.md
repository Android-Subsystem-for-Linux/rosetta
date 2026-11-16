# 宿主文件系统的性能与成本

[文档目录](../README.md) · [使用与能力](../storage/filesystem/architecture.md) · [原生实现](../storage/filesystem/implementation.md)

**当前完整 BusyBox 文件遍历程序约为原生的 23 倍；普通定位写约为原生的 4.8 倍，路径查询仍有较大差距。** decorfs 直接使用宿主 FD，路径重验证、共享属性与恢复事务仍有实际成本。以下测量覆盖完整普通程序，不能据单项数据宣称达到性能下界。

```mermaid
flowchart LR
    P["stat / open / rename"] --> L["名称重验证 / inode 租约"]
    L --> A["真实 statx + 共享属性"]
    W["已有 FD 的写入"] --> C["按发布版本核对 capability"]
    C --> H["宿主定位写入"]
    M["名字和属性修改"] --> T["桶租约 / 决定记录 / 共享槽"]
```

图示表示调用关系，不表示时间比例。

## 每次操作

| 测量条件 | 值 |
|---|---|
| 设备与 CPU | 真机 951bc1ce0622（Redmi 22101317C），`c0`，两颗 A78 |
| 源码 | 提交基点 `3c79312`，所测工作树补丁 SHA-256 `7d355f81360ba591effd17f3c91765432ddba181c4b932443a873a71adf2735e` |
| 构建与入口 | release 独立执行器与 Go Sentry/decorfs，经 [Hosted 普通程序入口](../../shim/tools/hosted-tests/README.md)；不是 APK 性能 |
| 方法 | 同一静态 A64/musl 程序，500 个 4 KiB 文件；原生和 guest 均从 rootfs 根使用相同相对参数 `./fsbench work 500`；每项先预热一轮、再取五轮中位数，三个独立进程交替运行后取中位数；Hosted 每次使用新的 dataDir |

| 操作 | 原生 | Hosted（decorfs） | 倍数 |
|---|---:|---:|---:|
| `stat` 文件 | 1.31 µs | 27.2 µs | 21× |
| `stat` 目录 | 0.704 µs | 15.4 µs | 22× |
| `open` + `close` | 2.44 µs | 34.3 µs | 14× |
| 已打开 FD 的 4 KiB `pread` | 0.507 µs | 3.57 µs | 7.0× |
| 已打开 FD 的 4 KiB `pwrite` | 0.953 µs | 4.57 µs | 4.8× |
| `readdir` 每个目录项 | 0.410 µs | 2.48 µs | 6.0× |
| `rename` 往返一对 | 23.7 µs | 231 µs | 9.8× |
| `link` + `unlink`（l2s 模拟） | 宿主拒绝 | 2.55 ms | — |
| `unlink` | 未完成 | 1.49 ms | — |

原生侧以 shell 身份运行，创建硬链接返回 Permission denied，程序以 1 退出，后续 unlink 没有执行。不能据此给出完整 fsbench 的原生倍数。Hosted 全部操作完成，驱动与 guest 均退出 0；驱动内完整时间为 **10.75 s**，进程外墙钟为 **10.83 s**，均为当前绝对成本。

**上表测于引入桶内映射存储之前**（提交基点 `3c79312`）。存储层替换后尚未重跑完整 fsbench；下面一节是同一设备上的包内机制基准，用于观察替换本身的成本变化，不能与端到端倍数直接换算。

## 存储层替换后的机制成本

条件同上（真机 `951bc1ce0622`，`c0`），包内基准 `go test -bench`，每个 2 s，取单轮：

| 测量项 | 替换前 | 替换后 |
|---|---:|---:|
| `hostState` 初始化 | 2.4 ms | **1.05 ms** |
| 单 inode `stat` | 4.2 µs | 4.17 µs |
| 名称 `lookup` | 6.6 µs | 6.49 µs |
| 别名重验证 | 42 µs | **17.1 µs** |
| `create` + `unlink` 一对 | ~1.12 ms | **0.60–0.79 ms** |
| 已转换对象的 `link` + `unlink` | — | 178 µs |

读路径没有达到设计预期的降幅：`stat` 的时间主要花在两次 `flock` 与 `statx` 上，属性查询从"分片缓存 + 版本核对"换成"一次哈希探测"只省下约 1 µs，被噪声掩盖。`create` 的剩余成本几乎全在宿主系统调用（`openat`/`chmod`/`rename` 与定位用的 `readlink`+`statx`），已经不在存储层。这两项要继续压缩，需要减少系统调用而不是改存储。

目录行在每个进程内只有六次完整枚举，不能用这个短样本推断大目录、并发修改或长期扫描的稳定吞吐。

## 普通程序的完整成本

条件：同一设备、源码、release 独立 Hosted 和 `c0` 配置；同一个静态 A64 BusyBox 在 32 个目录、2048 个文件上执行 `find tree -type f -exec ./bin/busybox stat -c %s {} +`。原生和 guest 都从各自 rootfs 根使用相同相对参数；每次 Hosted 使用新 dataDir，五次进程取中位数。全部退出 0，2048 个文件大小按输入集合逐项核对。

| 程序 | 原生完整墙钟 | Hosted 完整墙钟 | 倍数 |
|---|---:|---:|---:|
| BusyBox find + stat | 42.2 ms | 965 ms | 23× |

设备内 `time` 计时包含进程出生、执行与退出，不包含 adb 传输。Hosted 驱动内部时间为 913 ms，起止点与进程外计时不同。进程间波动与执行端成本不能全部归因于 decorfs。

## 资源占用

| 指标与方法 | 原生 | Hosted |
|---|---:|---:|
| 完整 BusyBox 程序，`time -v` 报告的最大 RSS，五次中位数 | 4.99 MiB | 78.8 MiB |
| 完整 fsbench，`time -v` 最大 RSS，三次中位数 | 输入未完整执行，不作比较 | 76.7 MiB |

RSS 是常驻物理内存；这些字段不是所有相关进程的 PSS 总和，也不能直接作为 decorfs 自身的增量内存。

另一次独立 fsbench 运行对 Sentry 的 `/proc/PID/fd` 每 0.5 秒取样，观察到 1273 个 FD，其中 239 个为实际用到的桶目录。SQLite 主库、WAL、共享内存文件和修订文件各一个 FD；未为可写 inode 另开追加 FD。桶的实际占用随 inode 哈希分布变化，不能把不同运行的原始总数差异直接归因于代码。FD 采样运行不混入时延表，且不覆盖执行器或 Android 管理进程。

连接与缓存预算见[原生实现](../storage/filesystem/implementation.md)，追加写的并发范围见[能力限制](../storage/filesystem/architecture.md#需要知道的限制)。

## Sentry 的 CPU 成本

条件：同一设备、源码与 CPU 配置，对 Go Sentry 驱动的完整 fsbench 单独采样，共 8.01 s CPU 样本；该轮不混入未采样时延。

| 执行位置 | 占 Go CPU 样本 |
|---|---:|
| 宿主系统调用入口 | 43.6% |
| SQLite、其 libc 实现与 `database/sql` | 21.6% |
| Go 运行时、标准库与同步 | 25.1% |
| Sentry VFS 与内核语义 | 2.9% |
| decorfs 自身代码 | 2.9% |
| 其余 | 4.0% |

比例经过四舍五入。decorfs 发起的宿主调用和 SQL 分别计入相应行，不能用 decorfs 自身代码占比推导剩余优化空间。执行器、生成代码及其他进程不在这些 Go 样本内，也不能按上述比例拆分单次系统调用的墙钟时间。

## 测量边界

| 缺口 | 结论边界 |
|---|---|
| APK 的完整性能 | 上述时延来自独立 Hosted，不能代替 APK assets、AMS 和 Worker 生命周期的性能测量 |
| 宿主内核细分 | 受设备权限限制，尚不能把 lookup、statx、flock、调度分别归因 |
| 多进程共享与大工作集 | 正确性有独立用例；并发写入下的缓存失效、超过缓存容量的扫描和锁等待尚无完整性能矩阵 |
| 全进程资源 | FD 只采样 Sentry；没有同轮所有进程 PSS 与内核内存的完整归因 |
| 掉电与外部并发追加 | 不在性能数字中隐含更强保证，具体边界见[文件系统](../storage/filesystem/architecture.md) |
