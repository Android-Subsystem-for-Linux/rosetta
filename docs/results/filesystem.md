# 宿主文件系统的性能与成本

[文档目录](../README.md) · [decorfs](../subsystems/decorfs/overview.md) · [原生实现](../subsystems/decorfs/internals.md#原生-vfs-实现与-exclusive-缓存) · [术语表](../guide/glossary.md)

**v2 最终一致性 + Exclusive VFS 缓存架构下，真机 release 实测：宿主存储层默认 `0:0` 创建+删除降至 39.1 µs（较 v1 4.90 ms 提速约 125×），自定义属主创建+删除降至 110.9 µs（提速 44×）。** Sentry VFS 层在 `Exclusive` 模式下，3 级路径 `StatAt` 降至 581 ns（11.4×）、负查找降至 543 ns（14.6×）、overlay `GetXattr(trusted.overlay.opaque)` 降至 510 ns（12.6×）、50 项目录枚举降至 2.52 µs（22.7×）。

```mermaid
flowchart TB
    subgraph ExclusiveVFS["Exclusive 挂载热路径（rootfs / overlay）"]
        P["stat / open / getxattr / readdir"] --> E["内存正/负 dentry · 元数据 · xattr · dirents 缓存<br/>+ 1 ns state.attrEpoch 跨挂载核对（零宿主 syscall）"]
    end
    subgraph Write["已打开 FD 写入"]
        W["pwrite / write"] --> C["1 ns 原子读 state.capTotal（为 0 直接跳过）"] --> H["宿主直写 pwritev2"]
    end
    subgraph Mutate["名字创建与删除"]
        M["create(0:0) / unlink / rmdir / rename"] --> D["直接单步宿主 syscall（零 flock · 零决定记录）"]
    end
```

图示表示调用关系，不表示时间比例。

## 当前真机实测：宿主存储层（v1 vs v2）

条件：Redmi 22101317C（`951bc1ce0622`），Android API 34，双 Cortex-A78（`taskset c0`），基点 `ec5adbc7` 与 v2 提交 `b88cfc4e`，`--config=android_release` 交叉编译 `decorfs_test`，`-test.benchtime=500ms -test.count=3` 取三轮中位数。

| 基准项 | v1（强一致事务） | v2（最终一致 + Scrub） | 变化 |
|---|---:|---:|---:|
| `CreateUnlink`（自定义属主 `42:43`） | 4,901 µs/op | **110.9 µs/op** | **44.2× 提速** |
| `CreateUnlinkDefaultOwner`（默认属主 `0:0`） | ~4,900 µs/op | **39.1 µs/op** | **~125× 提速** |
| `Names`（l2s 模拟硬链接 + 删除） | 170.7 µs/op（11,714 names/s） | **105.9 µs/op（18,881 names/s）** | **1.61× 提速** |
| `DataFD/WriteWithKillPriv`（4 KiB 写 + 能力检查） | 1,328 ns/op（3,085 MB/s） | **1,118 ns/op（3,664 MB/s）** | **+19%**（`DropCapability` ~220 ns → ~2 ns） |
| `DataFD/Read`（4 KiB 读，对照） | 677 ns/op（6,049 MB/s） | 657 ns/op（6,233 MB/s） | 持平（直通宿主 `pread`） |
| `ReadDir`（100 个普通文件，零逐项 `statx`） | — | **56.1 µs/op**（560 ns/项） | 新基准 |
| `Revalidation/ManagedAlias/Revalidate` | 12.8 µs/op（927 B / 13 allocs） | **11.5 µs/op（543 B / 10 allocs）** | 堆分配 -41% |

v1 的 `CreateUnlink` 高达 4.90 ms，主因是每次创建都在父桶写入携带路径字符串的决定记录、频繁写满 arena 触发 `m.new` 重写及 flash `fsync`，叠加三阶段 8 次 `flock` 和临时 `.decorfs-*` 文件重命名；v2 取消决定记录和暂存阶段后完全消除该开销。

## 当前真机实测：Sentry VFS 层（`Shared` vs `Exclusive`）

条件：同机 `951bc1ce0622`、`taskset c0`、提交 `b88cfc4e`、`--config=android_release` 交叉编译 `boot_test`，`BenchmarkDecorFSExclusiveVsShared`（3 级路径 `/a/b/file-00`、50 项目录 `/a/b`），`-test.benchtime=500ms -test.count=3` 取三轮中位数。

| VFS 操作 | `Shared`（bind 挂载） | `Exclusive`（rootfs / overlay） | 提速倍数 |
|---|---:|---:|---:|
| `StatAt`（`/a/b/file-00`） | 6,634 ns/op | **581 ns/op** | **11.4×** |
| `StatAtMissing`（负查找 `/a/b/does-not-exist`） | 7,935 ns/op | **543 ns/op** | **14.6×** |
| `GetXattrOpaque`（`trusted.overlay.opaque`） | 6,439 ns/op | **510 ns/op** | **12.6×** |
| `OpenClose`（`OpenAt(O_RDONLY)` + `DecRef`） | 9,004 ns/op | **2,083 ns/op** | **4.3×** |
| `IterDirents50`（打开 + 枚举 50 文件 + 关闭） | 57,195 ns/op | **2,516 ns/op** | **22.7×** |

## 历史参考：早期 SQLite 时期完整程序成本

下表仅用于定位早期基线，取自 `3c79312`（属性存在 SQLite 中、无 Exclusive 缓存、无 v2 桶表）的独立 Hosted release 产物，在同机 `951bc1ce0622`（`c0`）上运行静态 A64 BusyBox `find tree -type f -exec ./bin/busybox stat -c %s {} +`（32 目录、2048 文件，五次中位数）：

| 程序 | 原生完整墙钟 | 早期 SQLite Hosted | 倍数 |
|---|---:|---:|---:|
| BusyBox find + stat | 42.2 ms | 965 ms | 23× |

## 测量边界

| 缺口 | 结论边界 |
|---|---|
| 完整端到端程序（含 `platform/asl` + DBT） | 上述 v2 数据覆盖宿主存储层与 Sentry VFS 层微基准；完整 guest 进程（BusyBox / 编译工作负载）还包含 `platform/asl` 切换与执行端开销 |
| APK 全链路性能 | 以上来自 release 独立 Go 测试二进制，未计入 APK assets、AMS 与 Employee 生命周期成本 |
| 超过缓存工作集的冷遍历 | `Exclusive` 缓存命中建立在工作集位于 dentry 缓存上限内（rootfs/上层 2048，每只读下层 1000）的前提上 |
| 掉电与外部绕过 | 最终一致性边界与 Scrub 修复范围见 [decorfs](../subsystems/decorfs/overview.md#需要知道的限制) |
