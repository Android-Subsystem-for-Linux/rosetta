# 宿主文件系统的性能与成本

[文档目录](../README.md) · [decorfs 概览](../subsystems/decorfs/overview.md) · [decorfs 内部实现](../subsystems/decorfs/internals.md) · [测量方法](../testing/performance.md) · [术语表](../guide/glossary.md)

**在现行最终一致性存储（`AFS2`/`AFM2` + 256 桶）与 `Exclusive` VFS 缓存架构下，真机 release 实测：宿主存储层默认 `0:0` 创建+删除为 39.1 µs，自定义属主创建+删除为 110.9 µs，4 KiB 写含能力检查达 3,664 MB/s；Sentry VFS `Exclusive` 模式下 3 级 `StatAt` 降至 581 ns（较 `Shared` 快 11.4×），50 项目录枚举降至 2.52 µs（快 22.7×）。**

```mermaid
flowchart TB
    P["Exclusive VFS 热路径：stat / open / getxattr / readdir"] --> E["内存正/负 dentry 与元数据缓存 · 1 ns attrEpoch 核对（零宿主 syscall）"]
    W["已打开 FD 写入：pwrite / write"] --> C["1 ns 原子读 state.capTotal（为 0 直接跳过）"] --> H["宿主直写 pwritev2"]
    M["名字变更：create(0:0) / unlink / rmdir / rename"] --> D["单步宿主 syscall（零 flock · 零决定记录）"]
```

---

## 现行条件与对比

### 宿主存储层（`framework/decorfs`）

条件：Redmi 22101317C（Android 14 / API 34），双核 Cortex-A78（`taskset c0`），源码 `b88cfc4e`，`--config=android_release` 交叉编译 `decorfs_test`，`-test.benchtime=500ms -test.count=3` 取三轮中位数（纯宿主存储绝对成本，无原生 Linux ext4 同口径对照）。

| 基准项 | 现行实测（绝对成本） | 吞吐 / 说明 |
|---|---:|---|
| `CreateUnlinkDefaultOwner`（默认属主 `0:0`） | **39.1 µs/op** | 零 `flock` 新建快路径 |
| `CreateUnlink`（自定义属主 `42:43`） | **110.9 µs/op** | 单桶原子属性槽写入 |
| `Names`（l2s 模拟硬链接 + 删除） | **105.9 µs/op** | **18,881 names/s** |
| `DataFD/WriteWithKillPriv`（4 KiB 写 + 能力检查） | **1,118 ns/op** | **3,664 MB/s**（`DropCapability` 快速路径 ~2 ns） |
| `DataFD/Read`（4 KiB 读，对照） | **657 ns/op** | **6,233 MB/s**（直通宿主 `pread`） |
| `ReadDir`（100 普通文件，零逐项 `statx`） | **56.1 µs/op** | **560 ns/项** |
| `Revalidation/ManagedAlias/Revalidate` | **11.5 µs/op** | 543 B / 10 allocs |

### Sentry VFS 层（`Shared` vs `Exclusive`）

条件：同机 `taskset c0`，源码 `b88cfc4e`，`--config=android_release` 交叉编译 `boot_test`，`BenchmarkDecorFSExclusiveVsShared`（3 级路径 `/a/b/file-00`、50 项目录 `/a/b`），`-test.benchtime=500ms -test.count=3` 取三轮中位数。

| VFS 操作 | `Shared`（bind 挂载） | `Exclusive`（rootfs / overlay） | `Exclusive` 提速 |
|---|---:|---:|---:|
| `StatAt`（`/a/b/file-00`） | 6,634 ns/op | **581 ns/op** | **11.4×** |
| `StatAtMissing`（负查找 `/a/b/does-not-exist`） | 7,935 ns/op | **543 ns/op** | **14.6×** |
| `GetXattrOpaque`（`trusted.overlay.opaque`） | 6,439 ns/op | **510 ns/op** | **12.6×** |
| `OpenClose`（`OpenAt(O_RDONLY)` + `DecRef`） | 9,004 ns/op | **2,083 ns/op** | **4.3×** |
| `IterDirents50`（打开 + 枚举 50 文件 + 关闭） | 57,195 ns/op | **2,516 ns/op** | **22.7×** |

---

## 成本归因

- **存储层无全局锁与单步新建**：默认 `0:0` 文件跳过桶锁与属性槽分配，单步宿主 syscall 完成创建/删除；写数据前以 `state.capTotal` 单原子读跳过非特权文件的能力清除检查，使 4 KiB 写吞吐接近原生直写。
- **`Exclusive` 挂载零重验热路径**：rootfs 与 overlay 独占层缓存正/负 dentry、元数据、xattr 与 dirents，命中时仅做 1 ns `state.attrEpoch` 核对即可跳过全部宿主 syscall；`Shared` bind 挂载须逐级向宿主重验，反映外部可见共享目录的必要成本。

---

## 覆盖缺口

| 未覆盖项 | 结论边界 |
|---|---|
| 完整端到端 guest 程序 | 上表覆盖宿主存储层与 Sentry VFS 层 Go 微基准；真实 guest 程序（BusyBox / 编译负载）还包含 `platform/asl` 切换与 DBT 开销，现行 v2 端到端完整程序尚待补采 |
| APK 全链路开销 | 以上来自 release 独立 Go 测试二进制，未计入 APK assets、AMS 与 Employee 生命周期成本 |
| 超出缓存工作集的冷遍历 | `Exclusive` 收益依赖工作集命中 dentry 上限（rootfs/上层 2,048，每只读下层 1,000） |
| 掉电与外部绕过 | 最终一致性边界与 Scrub 修复范围见[decorfs 限制](../subsystems/decorfs/overview.md#需要知道的限制) |
