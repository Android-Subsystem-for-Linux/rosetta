# 宿主文件系统的性能与成本

[文档目录](../README.md) · [decorfs](../subsystems/storage/overview.md) · [原生实现](../subsystems/storage/internals.md#原生-vfs-实现与热路径) · [术语表](../guide/glossary.md)

**`9c7e988c` 的真机包级测量中，创建普通文件、写入 15 字节并删除的中位数为 139.5 µs，同轮原生为 42.8 µs，约为原生的 3.3 倍。** 逐项操作和完整 BusyBox 程序的数据取自更早的独立 Hosted 产物，那时属性还存在 SQLite 中，只能作为该产物的成本参考。

```mermaid
flowchart TB
    subgraph Lookup["路径查询与打开"]
        P["stat / open"] --> L["名称逐级重验证 + 桶观察"] --> A["宿主 statx + 合成共享属性"]
    end
    subgraph Write["已打开 FD 写入"]
        W["pwrite / write"] --> C["观察文件能力（存在时取桶 EX 清除）"] --> H["宿主定位写入"]
    end
    subgraph Mutate["名字与属性变更"]
        M["create / unlink / rename / chown"] --> T["桶 EX 租约 + 待办决定记录 + 更新共享槽"]
    end
```

图示表示调用关系，不表示时间比例。

## 当前创建与删除成本

| 设备、源码、构建与方法 | 原生 | decorfs |
|---|---:|---:|
| Redmi 22101317C，API 34，双 A78（`c0`），`9c7e988c`，独立优化编译的 Go 测试程序。每侧每轮 256 次，轮间交替顺序，预热一轮，取三轮中位数 | 42.8 µs | 139.5 µs |

两侧在同一宿主目录中独占创建同名文件，通过取得的数据 FD 写入相同内容，关闭 FD 后删除。原生使用 `openat/unlinkat`，decorfs 使用宿主文件层的创建与删除入口。该测量覆盖名字操作和稀疏属性处理，完整 guest 程序还包含 VFS、执行和调度成本。

## 历史参考：较早 Hosted 产物的逐项成本（SQLite 时期）

| 测量条件 | 值 |
|---|---|
| 设备与 CPU | 真机 951bc1ce0622（Redmi 22101317C），`c0`，两颗 A78 |
| 源码 | 提交基点 `3c79312`，所测工作树补丁 SHA-256 `7d355f81360ba591effd17f3c91765432ddba181c4b932443a873a71adf2735e`；属性存储为 SQLite，早于当前的桶表实现 |
| 构建与入口 | release 独立执行器与 Go Sentry/decorfs，经 [Hosted 普通程序入口](../../tests/shim-device/hosted-tests/README.md)；不是 APK 性能 |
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

原生侧以 shell 身份运行，创建硬链接返回 Permission denied，程序以 1 退出，后续 unlink 没有执行，所以没有完整 fsbench 的原生倍数。Hosted 全部操作完成，驱动与 guest 均退出 0；驱动内完整时间为 **10.75 s**，进程外墙钟为 **10.83 s**。目录枚举在每个进程内只有六次完整遍历。

## 历史参考：较早 Hosted 产物的完整程序成本（SQLite 时期）

条件：同一设备、源码、release 独立 Hosted 和 `c0` 配置；同一个静态 A64 BusyBox 在 32 个目录、2048 个文件上执行 `find tree -type f -exec ./bin/busybox stat -c %s {} +`。原生和 guest 都从各自 rootfs 根使用相同相对参数；每次 Hosted 使用新 dataDir，五次进程取中位数。全部退出 0，2048 个文件大小按输入集合逐项核对。

| 程序 | 原生完整墙钟 | Hosted 完整墙钟 | 倍数 |
|---|---:|---:|---:|
| BusyBox find + stat | 42.2 ms | 965 ms | 23× |

设备内 `time` 计时包含进程出生、执行与退出，不包含 adb 传输。Hosted 驱动内部时间为 913 ms，起止点与进程外计时不同。进程间波动与执行端成本不能全部归因于 decorfs。

| 资源指标与方法 | 原生 | Hosted |
|---|---:|---:|
| 完整 BusyBox 程序，`time -v` 报告的最大 RSS，五次中位数 | 4.99 MiB | 78.8 MiB |
| 完整 fsbench，`time -v` 最大 RSS，三次中位数 | 输入未完整执行，不作比较 | 76.7 MiB |

RSS 是常驻物理内存；这些字段不是所有相关进程的 PSS 总和，也不是 decorfs 自身的增量内存。

## 测量边界

| 缺口 | 结论边界 |
|---|---|
| 当前实现的逐项与完整程序成本 | 只重测了创建加删除；逐项操作、BusyBox、RSS 与 Sentry CPU 构成还停留在 SQLite 时期的产物 |
| APK 的完整性能 | 上述时延来自独立 Hosted 或 Go 测试程序，不能代替 APK assets、AMS 和 Worker 生命周期的性能测量 |
| 宿主内核细分 | 受设备权限限制，不能把 lookup、statx、flock、调度分别归因 |
| 多进程共享与大工作集 | 正确性有独立用例；并发写入下的重读、超过缓存容量的扫描和锁等待没有完整性能矩阵 |
| 全进程资源 | 没有同轮所有进程 PSS 与内核内存的完整归因 |
| 掉电与外部并发追加 | 不在性能数字中隐含更强保证，具体边界见 [decorfs](../subsystems/storage/overview.md#需要知道的限制) |
