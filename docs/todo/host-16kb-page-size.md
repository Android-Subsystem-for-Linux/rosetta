# 4 KiB / 16 KiB 宿主内核双兼容选型与子路径 3A 实施蓝图（Agent 上下文）

本文件属于 `docs/todo/`，记录“单一 APK 同时兼容 4 KiB 与 16 KiB Android 宿主内核（普通未 root App UID、不依赖 AVF/KVM）”的选型结论、红队审校后的**子路径 3A（混合子页 4 KiB 虚拟化）**完整架构设计与分阶段落地计划。任务落地完成或决定放弃后，按 [AGENTS.md](../../AGENTS.md) 第 6 节约定删除本文件。

---

## 一、现状基线与行业现实

### 1.1 已就绪底座

常规的“Android 16 KB 打包与对齐合规”已全部落地：

| 层面 | 当前状态 | 关键锚点 |
| --- | --- | --- |
| 宿主 `.so` 与 APK/AAB 打包 | 全仓原生库已加 `-Wl,-z,max-page-size=16384`，强制门禁 `zipalign -c -P 16 4`、ZIP 16 KB 数据偏移与 `PT_LOAD p_align >= 0x4000` | `bazel/toolchains/ndk/ndk_llvm_cc_toolchain_config.bzl:111`、`bazel/rules/{apk_audit.py,aab_audit.py,elf_audit.py}` |
| 只读 EROFS 资产镜像 | 全部 6 张镜像（`core.erofs`、`features/{graphics,codec,audio,inference}.erofs`、`fonts.erofs`）均按 `block_size = 16384` 构建，满足 `BlockSizeBits = 14 >= PageShift` | `guest/BUILD.bazel:8`、`3rdparty/gvisor/pkg/erofs/erofs.go:387-388` |
| 客体桥接缓存与动态页组件 | `ExecutionBridgeCache` 已 `align(16384)`（总长 128 KiB）；`Arena`、`Reservation`、`signal/stack`、`inference/shm`、`hostfonts`、`decorfs` VFS 适配层与 `netring`（2 MiB 单次映射）已兼容 16 KiB 宿主 | `guest/xta64/linux/src/bridges.rs:29`、`runtime/inference/rust/src/shm.rs:135` |
| 上游 gVisor ARM64 底座 | `PageSize`/`PageShift`/`HugePageShift` 已为运行期变量，`vdso_arm64.so` 仅 1 个 `PT_LOAD` 段且 `ParamsFileRange` 已兼容 `PageSize > 4096` | `3rdparty/gvisor/pkg/hostarch/hostarch_arm64.go:59-86`、`3rdparty/gvisor/pkg/sentry/loader/vdso.go:228-240` |

### 1.2 真正的根矛盾

- `shim` 将客体访存直接编译为 `LDR/STR [x27 + guest_va]`（零软件页表查表），gVisor `mm` 经 `platform/asl` 把客体 VMA 1:1 `MAP_FIXED` 进宿主 312 GiB 地址窗口。
- 宿主页为 16 KiB 时，宿主内核 `mmap`/`mprotect`/`munmap` 的最小粒度为 16 KiB，无法在同一张 16 KiB 宿主物理页内为 4 个 4 KiB 子页分别赋予不同的文件偏移或读写保护。

### 1.3 行业时间线与两大伪路径排雷

- **Google Play 审核时间线**（`developer.android.com/guide/practices/page-sizes`，2026-12-09 更新）：
  - 原文口径：所有 Target API 35+ 应用在 Google Play 的 64 位设备上须支持 16 KB 内存页大小；自 **2027 年 2 月 1 日**起，不支持 16 KB 的应用更新将无法发布（此前经历 2025-11-01 → 延期 2026-05-31 → 2027-02-01）。本仓打包审计已满足该要求。
- **零售真机现状**：截至 2026 年底，市面上主流消费级新机出厂默认仍为 4 KB 内核。Linux 6.x + ARM64 `mTHP`/`Large Folios` + `contpte` 已在 4 KB 内核上吸收大量 TLB 收益且零破坏存量应用生态，OEM 默认切换 16 KB 的阻力仍大。
- **两大伪路径排雷**：
  1. `android:pageSizeCompat="enabled"`：仅让 Bionic 链接器兼容加载 4 KB `p_align` 的宿主 `.so`，`getpagesize()` 仍为 `16384`，不解决容器内核与 `shim` 窗口问题。
  2. 在 `platform/asl` / `shim` 中把 4 KB `mmap`/`mprotect`/`munmap` 直接向上取整到 16 KB：会导致 `munmap` 误删相邻 12 KB 活内存、`mprotect` 破坏相邻 VMA 权限、非 16 KB 文件偏移 `EINVAL`，语义不成立。
- **测试设备口径**：
  - 现持 Redmi Note 12 5G（`SM4375` `holi`，Linux `5.4.289-qgki`，API 30 闭源 Vendor，BL 已锁）硬件 `TGran16=1`，但无 16 KB Vendor 驱动与 6.1+ 内核，无法刷成 16 KB Android（EDL 9008 也受 Firehose 鉴权与 AVB 验签限制，且无 16 KB Vendor 闭源库）。保留该机作 **4 KB 回归真机**。
  - 16 KB 开发与验证使用 Android SDK 官方 **API 35 / API 36 ARM64 `16 KB Page Size` 模拟器**（`adb shell getconf PAGE_SIZE` 返回 `16384`），或支持官方 4 KB / 16 KB 一键切换的真机（如解锁 BL 的 Pixel 8 / 8a / 9 系列）。

---

## 二、4 条适配路径横向对比与选型原则

| 路径 | 4K 宿主 | 16K ARM64 Linux | 16K x86/x64 (Box64) | 16K Wine (ARM64EC/WoW64) | 16K 性能 | 工程量与长期代价 | 普通无 root App 可用 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **路径 1：原生动态页（`G = H`）** | 原样零回归 | 绝大部分可用 | 大部可用（Box64 16K） | **基本不可用** | **≈ 原生** | **低（2–3 周）**，跨页大小 Checkpoint 不互通 | 是 |
| **路径 2：动态页 + 4K 兼容装载** | 原样零回归 | 几乎全兼容（含老 4K ELF） | 大部可用 | 仍不可靠（权限取并集丢失守卫页） | **≈ 原生** | 中低 | 是 |
| **子路径 3A：混合子页 4K 虚拟化（`G = 4K` 恒定解耦 `H = 16K`）** | **0.0% 损耗** | **100% 兼容** | **100% 兼容** | **100% 兼容** | Uniform ~0%；Wine 稳态预估 **~5%–15%** 损耗 | **高（~11.5k–15.4k LOC，3–4 人月）** + `shim` 后端长期维护税 | 是 |
| **子路径 3B：全量 SoftMMU / SoftTLB** | 原样零回归 | 100% 兼容 | 100% 兼容 | 100% 兼容 | **差（2×–5× 退化）** | 高 | 是 |
| **路径 4：16K 走 AVF / KVM 4K microVM** | 原样零回归 | 100% 兼容 | 100% 兼容 | 100% 兼容 | 接近原生 | 极高（另一套内核与外设栈） | **否**（受 `MANAGE_VIRTUAL_MACHINE` 与 OEM 限制） |

**选型原则**：
- 若 16 KB 真机尚未成为刚需、或可接受 16 KB 暂不支持原生 ARM64 Wine，优先落**路径 1**（协议区 16 KB 步长与宿主硬编码清理在后续演进中 100% 复用，不走回头路），按需叠加**路径 2** 兜底老旧 4 KB ELF。
- 若明确要求普通无 root App 在 16 KB 内核上**完整兼容 ARM64 Linux + Box64/Box32 + 原生 ARM64 Wine 10/11** 且保持实用性能，**子路径 3A** 是唯一可行路线（红队定论：**有条件 Go**，须先过 Phase 0 实测门禁）。

---

## 三、为什么 3A 在 Rosetta 上真能落地（业界对照与 3 张独有王牌）

### 3.1 业界同类先例与历史教训

| 先例 | 16K/64K 宿主跑 4K 客体方案 | 实证局限与踩过的致命坑 |
| --- | --- | --- |
| **Asahi Linux（`muvm` + FEX）** | 放弃纯用户态；用 `libkrun`/KVM 起 4K microVM + DRM Native Context 透传 GPU | 硬件 Stage-1 4K MMU 远廉价于软件虚拟 MMU；纯用户态难以同时解决宿主 syscall 与闭源 4K 软件冲突 |
| **FEX-Emu** | 明确拒绝支持 16K 宿主内核 | 纯用户态直调宿主 syscall，无内核控制权；全量软 MMU 摧毁性能目标 |
| **Box64（16K 模式）** | `box64_pagesize=16384` 尽力而为；混页退化 `PROT_NEVERCLEAN` + `always_test=1` | 对混有数据的代码页 `mprotect` 去写会导致宿主内核 `read()` 直接报 `EFAULT`，只能放弃写保护退回每次哈希校验 |
| **Wine / Hangover** | 在 16K 内核上无解 | `VirtualProtect`/`PAGE_GUARD`/4K PE 节冲突，易报 `virtual_setup_exception stack overflow` |
| **Apple Rosetta 2（XNU）** | 不走用户态软模拟；XNU 按进程切换硬件 `TCR_EL1.TG0` 至 4K 页表 | 全栈可控的前提下仍优先选择硬件切换 MMU 粒度 |
| **QEMU `linux-user`** | `mmap_frag` + `target_mprotect` + `page_set_flags`（定位 best-effort） | 权限取**并集**导致 `PAGE_GUARD`/`PROT_NONE` 失效；非对齐 `MAP_SHARED` 用 `pread` 拷入匿名页直接破坏共享一致性；稀疏大区间页表内存爆炸；多线程/信号 `EFAULT` 竞态 |
| **Linux / Android P3S** | 内核态 16K + 用户态按进程切 4K 页表 | 需设备内核支持，普通无 root App 无法依赖 |

### 3.2 Rosetta 独有的 3 张王牌（vs 缺失筹码）

1. **gVisor Sentry 全托管内核（最关键红利）**：
   - 所有客体 `read`/`write`/`futex`/`ioctl` 均经 Sentry 内部 `MemoryFile` 读写，**绝不把去写/禁读的主窗口直接交给 Android 宿主内核**，从根上消灭 Box64/QEMU 的宿主 `EFAULT` 绝症。
   - Sentry 已在 `mm/pma.go:398-496` 完成全部 CoW；`runtime/sentry/go/pkg/sentry/platform/asl/address_space.go:523-541` 对一切可写映射 **100% 下发 `MAP_SHARED` + backing FD**（仅只读非 dmabuf 映射用 `MAP_PRIVATE` 规避 `F_SEAL_WRITE` 的 `EPERM`）。这意味着**主窗口 `x27` 与 Mixed 别名槽映射的是 Linux 内核中完全相同的物理页帧（ARM64 PIPT 硬件缓存一致）**，Uniform ↔ Mixed 切换零脏页拷贝、零 CoW 分裂。
2. **三前端全托管 `shim`**：A64 / x86 / x64（含原生 ARM64 Wine `ntdll.so`、glibc、`asl.xtajit64.dll`）全部运行于 `shim` 之下，3A 信号恢复与局部重编无死角覆盖，不存在“原生 A64 运行时绕过保护直接崩溃”的撕裂。
3. **gVisor 改动面可控**：`3rdparty/gvisor/pkg/` 中非测试代码对 `hostarch.PageSize` 等的引用剔除未启用平台/设备后为 147 行 / ~37 文件，其中 **>90% 本身就是客体页语义**。保持 `hostarch.PageSize = 4096` 并新增 `HostPageSize`，`3rdparty/gvisor/` 只需改 **~8–10 个文件（~500–700 LOC）**，上游 rebase 成本仅约 0.5–1 天/版。

**缺失的 3 张筹码**：无硬件 MMU `TG0` 切换权；39-bit 宿主 VA 紧约束（312/512 GiB 已占）；不修改上游 Wine 与闭源 Windows PE，无法阻止客体主动制造“64K 保留 + 4K 提交”和 4K PE 节交界热混页。

---

## 四、子路径 3A 统一架构设计（红队定稿）

三层协同：**Layer 1（gVisor/Sentry/外设/Guest）**负责最大化 16K Uniform 命中率并保证宿主 syscall 合法；**Layer 2（`platform/asl` + Executor 内存子系统）**负责 1 级平坦 PTE、Mixed Alias Pool 与 4 态机；**Layer 3（`shim` DBT 后端）**负责零额外 GPR 内联查表、原子/跨页安全与防 `memcpy` 多态污染重编。

### 4.1 Layer 1：gVisor + Sentry + 外设 + Guest

#### 1. `hostarch` 双轨页大小
- 锚点：`3rdparty/gvisor/pkg/hostarch/{hostarch.go:32-42,hostarch_arm64.go:62-128,sizes_util.go}`
- 因 `arch/arch_arm64.go:46-49,88`、`loader/elf.go:46`、`mm/vma.go:408`、`mm/aio_context.go:290`、`kernel/pipe/pipe.go:35,39`、`syscalls/linux/sys_thread.go:44`、`fsimpl/tmpfs/regular_file.go:1088` 都在**包级 `var` 初始化期**读取 `hostarch.PageSize`/`PageShift`（早于 `asl.New()`），必须在托管构建下于 `hostarch` 初始化期锁定：
  - 客体轨：`PageShift = 12`、`PageSize = 4096`、`HugePageShift = 21`（2 MiB）；`AT_PAGESZ`（`loader/loader.go:518`）与 `fscheckpoint.Manifest.PageSize` 恒为 4K，跨 4K/16K 宿主 Checkpoint 天然互通。
  - 宿主轨：新增运行时读取 `unix.Getpagesize()` 的 `HostPageShift`/`HostPageSize`/`HostPageMask` 及 `HostPageRound{Down,Up}`/`IsHostPageAligned`；`IsSupportedPageSize` 放行 `4096 | 16384 | 65536`；`CheckHostPageSize` 校验 `HostPageSize >= PageSize && HostPageSize % PageSize == 0`。

#### 2. `pgalloc.MemoryFile` 三项硬修复
- 锚点：`3rdparty/gvisor/pkg/sentry/pgalloc/{pgalloc.go,pgalloc_unsafe.go,save_restore.go}`（新增独立 `hostpage.go` 降低 rebase 冲突）
  1. **16K 相位对齐分配（Uniform 成败前提）**：`AllocOpts` 新增 `AlignHostPage bool` 与 `Phase uint64`（仅 `HostPageSize > PageSize` 生效，4K 宿主短路），令匿名页分配满足 `(guest_va & 0x3FFF) == (file_off & 0x3FFF)`；否则整块匿名堆/栈都会因相位错位 100% 退化为 Mixed。同步从 `fsutil/file_range_set.go:180` 与 `fsimpl/tmpfs/regular_file.go:1049` 透传相位提示。
  2. **16K 物理内存回收（`subreleased16k`）**：Linux `shmem_fallocate` 对非 16K 对齐的 4K `PUNCH_HOLE` 仅做 `zero_user_segment` 清零而**不释放 16K 物理 folio**，会导致内存永久泄漏。同时 `releaseLocked` 在 `decommitOrManuallyZero` 前会释放 `f.mu`，先出表再执行 16K punch 会被并发 `Allocate(4K)` 抢槽误清零。**强制复刻 `unfreeHuge` 的 `subreleased` 状态机**（`pgalloc.go:1522-1600`）实现 `subreleased16k map[uint64]uint8`：4K 释放先留在 `unfreeSmall`（`refs=0`，不入 `unwasteSmall`），凑齐同一 16K 页内全部 4 个 4K 后单次执行 16K `fallocate(PUNCH_HOLE)` 再整页移出 `unfreeSmall`。
  3. **`mincore` 与 `MADV_POPULATE_WRITE` 对齐**：
     - `updateUsageLocked`（`pgalloc.go:1886-1950`）外扩对齐至 `HostPageSize` 后调 `SYS_MINCORE`，按 `HostPageShift` 解析位图回填 `chunkFR`（避免 16K 宿主 `EINVAL` 及 4× 记账错乱）；
     - `tryPopulateMadv`（`pgalloc.go:1049-1062`）仅对内嵌完整 `[HostPageRoundUp, HostPageRoundDown)` 区间调用 `MADV_POPULATE_WRITE`（避免首次未对齐 `EINVAL` 永久置位 `madvPopulateWriteDisabled`）。

#### 3. `mm` / `arch_arm64` / `erofs` / `vdso` 最大化 Uniform 命中率
- **ASLR / 选址 / `mremap` 保相位**：
  - `3rdparty/gvisor/pkg/sentry/arch/arch_arm64.go:46-49,88,288-385` 与 `mm/syscalls.go:286`（`MapStack`）：按 `HostPageSize` 对齐随机基址、`TopDownBase`/`BottomUpBase`、`PIELoadAddress` 与栈顶（防 75% PIE/栈非 16K 对齐）。
  - `3rdparty/gvisor/pkg/sentry/mm/vma.go:185-296`（`findAvailableLocked`）：所有非 `Fixed` 映射默认优先尝试 `va % HostPageSize == opts.Offset % HostPageSize`（空间不足再退回 4K）。
  - `mm/syscalls.go:542` + `mm/pma.go:840`（`MRemapMayMove`）：搬迁匿名 VMA 时向 `findAvailableLocked` 传递 `oldAddr & HostPageMask`（或首 PMA `off & HostPageMask`）保相位。
  - `mm/pma.go:454-460`：栈 CoW 断链 `stackMaskAR` 按 `HostPageSize` 对齐。
- **4K `p_align` ELF / PE 错位段：共享相位重对齐缓存**：
  - **严禁对可变文件或 `.text` 做每进程私有 Phase-Repair**：在 gVisor `mm/pma.go:367-379` 中，clean `MAP_PRIVATE` 保持 `pma.private = false` 以维持后续其他进程 `write(2)` 与外部截断 `SIGBUS` 可见性；提前拷贝到私有 `MemoryFile` 既破 POSIX 语义，又在多进程 Wine（5–15 并发进程）下触发 N× 内存放大（且 `.text` 拷贝 100% 白耗，`shim` 不在 `x27` 原生执行 `.text`）。
  - **正确边界**：
    1. `.text` 永不做 Phase-Repair（编译期冷读走别名/`pread`，零执行损耗）；
    2. 可变文件（`decorfs`/`tmpfs`）绝不提前拷贝 clean `MAP_PRIVATE`，仅在真正写 CoW 断链（`mm/pma.go:420`）时按 `copyAR.Start & HostPageMask` 相位对齐分配 `MemoryFile`；
    3. 不可变只读文件（**EROFS + `F_SEAL_WRITE` memfd**，覆盖全部系统库/Wine/Mesa `.rodata`/`.rdata`）建 **Sentry 全局共享相位重对齐缓存**（key `(mappable_id, host_page_16k, phase)`，注册为 `pgalloc.EvictableMemoryUser`，设 32–64 MiB LRU 上限），1× RAM 跨进程共享、0% 语义违背、100% Uniform 直读。
- **权限变更双轨（禁止单一 `ProtectObserver`）**：
  - 仅降权且新权限 `Any()`：新增可选单 PMA 接口 **`ProtectIfMapped(ar, pma.effectivePerms)`**（锚点 `mm/syscalls.go:785-798`、`mm/lifecycle.go:340-360`），严格携带 `pma.effectivePerms`（遵守 `pma.needCOW`、保留 `RWX` 页的 `PROT_EXEC`），执行端遇 `Ledger` 空洞静默跳过（永不报 `ENOMEM`）且禁止提权。降为 `PROT_NONE` 仍走 `Unmap`。
  - 提权（`PROT_NONE -> R/RW`、`RO -> RW` 且 `!pma.needCOW`）：**严禁走 `SYS_mprotect`**（`asl/address_space.go:529` 对只读映射赋值 `MAP_PRIVATE` + `O_RDONLY` FD，`SYS_mprotect(RW)` 会产生脱离 Sentry `MemoryFile` 的孤儿宿主 CoW 页或报 `EACCES` 杀进程），直接调用现有 **`mm.mapASLocked(ctx, pseg, pseg.Range().Intersect(ar), PlatformEffectDefault)`** 走 `MapFile` 导入 `O_RDWR` FD + `MAP_SHARED` 并立即合并回 Uniform。
- **其它 gVisor 与树外必改项**：
  - `3rdparty/gvisor/pkg/erofs/erofs.go:294`：偏移校验改 `HostPageSize`；
  - `3rdparty/gvisor/pkg/sentry/hostmm/hostmm.go:142,155`：`IMAWorkAroundForMemFile` 长度改 `HostPageSize`；
  - `3rdparty/gvisor/pkg/sentry/loader/vdso.go:181-374`：将 `[vvar(4K RO) + vdso(8K RX)]` 合并为单次 16K 对齐连续分配 `[vvar(4K RO), vdso(12K RX 尾零填充)]`（`shim` 窗口 `RX` 仅需宿主 `PROT_READ`），使整个 `[vvar+vdso]` 变为 100% Uniform，消除 `clock_gettime()` 混页；
  - `runtime/sentry/go/pkg/sentry/fsimpl/decorfs/regular_mmap.go:37`：`Translate` 显式按 4K `PageRoundUp(i.size)` 截断返回 `BusError{io.EOF}`（防止 16K 宿主越过 4K EOF 不抛 `SIGBUS`）；
  - `runtime/sentry/go/pkg/sentry/extensions/v4l2/{encoder_queue.go:82,device.go,mmap.go}`：NV12M 多平面 `yAligned` 与槽长度按 `HostPageSize` 取整（如 640×480 / 1280×720 的 `uvMmapOffset` 当前非 16K 对齐）；同步对齐 `extensions/virtgpu/gem.go` dumb buffer 与 `extensions/usb/urb_pool.go:14` 记账小桶；
  - `guest/xta64/wine/src/xta64.rs:206-288`：`alloc_rw_page` / `alloc_rx_stub_page` 从 `4096` 改为 `16384` 提交，直接根除 Wine DLL 自造的 100% Mixed 热页（`Arm64EcThreadState`/`Wow64ThreadState`/`RET` 桩/`bopcode`/`unxcode`）。

---

### 4.2 Layer 2：`platform/asl` 协议 + Executor 平坦 PTE + Mixed Alias Pool + 4 态机

#### 1. 协议区统一 16K 对齐（4K/16K 单源静态共享）
- 锚点：`contracts/abi/go/hosted/wire.go:16-37`、`runtime/executor/rust/src/bootstrap.rs:21-37,74-78`、`runtime/executor/rust/src/runtime/protocol/mod.rs:34-101`、`runtime/sentry/go/pkg/sentry/platform/asl/{platform.go:54-66,address_space.go:166-191}`
- 拆分 `GuestPageSize = 4096` 与 `ProtocolAlign = 16384`：
  - `MappingRequestOffset = 0`（`[0x0000, 0x4000)`，Executor **RO**，保持 `wake_for_shutdown` 隔离）
  - `MappingReplyOffset = 0x4000`（`[0x4000, 0x8000)`，RW）
  - `DispatchQueueOffset = 0x8000`（`0x9000` B，对齐填充至 `0x14000`）
  - `ContextSlotsOffset = 0x14000`（`0x800000` B，已 16K 对齐）
  - `ProtocolBytes = 0x814000`（仅比现 `0x80B000` 多 36 KiB 虚拟跨度，4K 宿主未触页零 RSS）
- `memoryFile.Allocate(hosted.ProtocolBytes, ...)` 传 `AlignHostPage: true`；`platform.go` 与 `bootstrap.rs` 放行宿主页 `4096 | 16384` 并校验 `protocol_file_offset % 16384 == 0`、`minimum_capacity % host_page_size == 0`、`GuestPageSize == 4096`。
- `MappingChannel` 与 `IExecutor` AIDL **无需新增 RPC 或修改字段**。`runtime/sentry/go/pkg/hosted/host/host.go:330` `F_SETPIPE_SZ` 建议改 `os.Getpagesize()`。

#### 2. 1 级平坦稀疏 4K PTE 阵列（红队裁决否决 2 级表）
- 39-bit 宿主 VA 占用现状：`DEFAULT_CAPACITY = 312 GiB`、`JumpTables` Root 12 MiB + 按需 Leaf、`Arena` 48 MiB、`ProtocolRegion` ~8 MiB，剩余可用 VA **~180–195 GiB**。
- 在 16K 宿主页下，1 级平坦阵列每页 16 KiB = `2048 × 8B` = 8 MiB guest VA，与 2 级 Leaf 物理粒度完全相同，但热路径少 1 次依赖 `LDR` 且不耗尽 `x16/x17`（不破坏 A64 独占区零 `Frame` 访存约束）。
- 仅 16K 宿主分配（4K 宿主 0 B VA / 0 B RSS）：`capacity / 512 = 624 MiB` 的 `MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE` 稀疏映射（占剩余 VA 0.3%），基址写入 `Frame` 供生成码直接读取。
- **64-bit 平坦 PTE 位布局**：
  - `bits[63:12]`：`alias_delta = (host_4k_va - (B + guest_4k_va)) & !0xfff`（有符号 52-bit 相对主窗口页增量）
  - `bit 0`：`EFF_R`
  - `bit 1`：`EFF_W`（强不变量：`LOGICAL_R && LOGICAL_W && !WATCHED && ALIAS_RESIDENT && !TRANSITION`）
  - `bits[2..5]`：`LOGICAL_R` / `LOGICAL_W` / `LOGICAL_X` / `MAPPED`
  - `bit 6`：`WATCHED`（4K SMC / 折叠写监视）
  - `bit 7`：`DIRECT_WINDOW`
  - `bit 8`：`ALIAS_RESIDENT`
  - `bit 9`：`TRANSITION`（编辑过渡态，强制转 `.Lslow`）
  - `bit 10`：`NON_UNIFORM`（保证任何非 Uniform / 过渡态 / 未驻留项均 `!= 0`）
- **空闲归池（`full_guest_unmap`）**：配 `has_mixed_writes: bool` 守卫，调单次 `Mapping::dontneed(0, 624 MiB)` 零额外缺页、100% 归还 RSS（16K 页下至多 20 个 L3 页表页 = 320 KiB 封顶）。

#### 3. Mixed Alias Pool
- 预留 `128 MiB`（默认 8,192 槽）~ `256 MiB` 连续 `Reservation`，内部支持 **extent/run 连续合并**（大段非对齐映射只占 1 个 VMA，且段内相邻 4K 在别名 VA 中连续）。
- **VMA 硬上限与 SELinux 回退**：读取 `/proc/sys/vm/max_map_count` 遇 Android SELinux `EACCES` 时回退保守常量 **`8192`**，同时按槽数与 VMA 数触发 25% 冷 LRU 淘汰（`max_map_count` 为每宿主进程独立配额）。
- **非 16K 偏移物理映射原语**：对 4K 子页 `(resource, file_off, prot, share_flag)`，取 `host_off = file_off & !0x3FFF`、`sub_off = file_off & 0x3FFF`，在槽位 `slot_va` 映射整块 16K（`host_prot = prot & !PROT_EXEC`，保留 Sentry `MAP_SHARED`/`MAP_PRIVATE`），真实地址即 `host_4k_va = slot_va + sub_off`。
- **槽位去重键**：`AliasKey { resource_id: u64, host_off_16k: u64, writable: bool, shared: bool }`（区分 `resource_id` 防 `O_RDONLY` FD 误作可写映射；区分 `writable` 保硬件只读兜底）。
- **FD 即时释放与 Quarantine 防 UAF**：每槽维护 `active_subpages: u32`，归零瞬间立刻 `reset(slot_va, 16384)` 并 drop `Arc<FileResource>`（兼容 `NoIdleCache` dma-buf 与 `reclaimFiles`），槽位先进 `quarantine`（`PROT_NONE`）待自然发生的 `RunControl::suspend()` 排空后复用（旧 `slot_va` 误解引用必撞 `PROT_NONE` 重查 PTE）。
- **防锁序自死锁**：`a64-exec-*` 在慢路径缺槽触发淘汰时，绝不在持有 `ExecutionPermit` 或 `State::space` 锁时调用 `RunControl::suspend()`，必须回退 `run_context` 先 `drop_permit()` 再 `suspend_if(...)`（严守 `RunControl::edit -> State::space -> State::code` 锁序）。

#### 4. 4 态统一状态机 `reconcile_host_page(H)` 与 `watch.rs` 融合

每张 16K 宿主页 `H = [G_16K, G_16K + 0x4000)` 由唯一函数计算：

| 状态 | 条件 | 主窗口权限 | 平坦 PTE 编码与收益 |
| --- | --- | --- | --- |
| **`Empty`** | 4 子页全未映射 | `PROT_NONE` | 全 `0`（撞主窗报 `SEGV_MAPERR`） |
| **`Uniform`** | 4 子页全 `MAPPED`、同 `FileResource` & 兼容 `share_flag`、连续且相位对齐（`base_off % 16384 == 0`）、有效宿主权限（去 `PROT_EXEC`、去 `watched` 的 `PROT_WRITE`）一致 | 直映 16K | 全 `0`（零别名槽、100% 硬件全速；`RX` 与 `R` 同源连续归入 Hardware-Uniform `PROT_READ`） |
| **`MixedSameBacking` (M1)** | 已映射子页共享同一 16K 对齐 `(resource, host_off_16k)` 且交集 `!= PROT_NONE`（典型：`RO + RW` 节首、`RW(watched) + RW(热数据)`） | 交集 `PROT_READ` | **`RO`/`RX`/`RW+WATCHED` 均写 `PTE = 0`**（读直走主窗零损耗，写自然撞硬件 `PROT_READ`）；**仅未监视 `RW` 子页**写非零 `alias_rw` PTE（省掉所有 RO 别名槽，根治 x64 SMC 16K 假共享写风暴） |
| **`MixedDisjoint` (M2)** | 含空洞/`PROT_NONE`、多源 FD、非连续偏移或相位错位 | `PROT_NONE` | 空洞写 `PTE = 0`（`SEGV_MAPERR`）；已映射子页写 `alias_delta \| flags`；`ALIAS_RESIDENT=0` 与 `TRANSITION=1` 设 `NON_UNIFORM=1, EFF_R=0, EFF_W=0` 强制走 `.Lslow` |

- **TLB 射杀不变量**：任何降权/卸载编辑若无法在硬件层撤销曾授权该子页的全部宿主 VA（如 `active_subpages > 1` 的共享别名槽），返回 Sentry 前**必须**执行 `RunControl::suspend()` 排空所有 `ExecutionPermit`。
- **`watch.rs` 统一融合**：移除 `watch.rs:169-174` 直接调用 4K `guest.protect` 的路径，所有 `watch_code`/`watch_data`/`unwatch_code`/`rewatch_code`/`unwatch_all` 仅修改 4K `watched` 集合并调 `reconcile_host_page(H)`。热数据写命中 M1 中 `WATCHED=0 && EFF_W=1` 时不解除 `watch_code`、不消耗 `FOLD_FAULTS=64`。
- **必须同步改造的 5 个旁路点**：
  1. `runtime/executor/rust/src/runtime/memory/address_space/source.rs`：以逐 4K `for_each_host_chunk` 取代单一 `source_range`；遇 `ALIAS_RESIDENT=0` 的只读/共享 `FileResource`（因持 `&self` 不可原地 `mmap`）直接回退 `pread(resource.file(), off)`；同步覆盖 `process_vm_readv` 与 `fetch_fault`；
  2. `runtime/gate.rs`：`Gate::{read,write,check_doorbell,resident}` 失败后按 4K 查平坦 PTE 经别名槽分段读写；
  3. `runtime/executor/rust/src/runtime/asm/fixup.rs:33-34,77-78`（`shim_native_check_guarded`）：`PEB->EcCodeBitMap` 落 M2 `PROT_NONE` 时严禁直接跳 `shim_interwork_native_check_miss`（会把原生 ARM64EC 代码当 x64 错译崩溃），必须内联查平坦 PTE 或转 Rust 慢路径查 `is_native_code`；
  4. `runtime/hosted/state/synchronization.rs:43-47`：`code_write()` 必补 `&& (esr & (1 << 8) == 0)`（ARM64 缓存维护指令故障同时置 `ESR.WnR=1` 和 `ESR.CM=1`，不检查会把 Wine `DC CVAU` 误判为 SMC 写而解除监视）；
  5. `runtime/executor/rust/src/runtime/memory/address_space/projection.rs:76`：`unmap` 须按 `Ledger`/`mixed_host_pages` 重叠项做 `O(mapped)`（应对 `mm.invalidateLocked` 外推数百 GiB 空洞），首尾 16K 走 `reconcile_host_page`，中段整块 `owner.reset`。
- **`FixedError::NativeUpdate` 恢复**：`Mixed -> Uniform` 主窗 `replace` 失败时 `reacquire` 并回落保持 `Mixed`，绝不抹掉同 16K 内其余存活子页的 `Ledger`。
- **归池收尾（`full_guest_unmap`）**：`dontneed(0, 624 MiB)`（守卫跳过纯 Uniform）+ 单次 `alias_reservation.reset(0, pool_cap)` 清空 `quarantine`/索引/`Arc<FileResource>` + 清空 `mixed_host_pages`/`watched`/`folded_readonly`/`faults`/`execution`。

---

### 4.3 Layer 3：`shim` DBT 后端、原子/跨页、信号恢复与防污染重编

#### 1. 统一 Soft-MMU 后端发射（冷单步 + 热去优化共用一套代码）
- **否决**在 Rust 中手写 15k–25k LOC 客体 ISA 全访存解释器（违背单源与无解释器原则）。
- 先收口 `runtime/executor/rust/src/backend/` 中分布于 50 个文件的 **106 处** `checkpoint(..., true)` 访存点为统一 Soft-MMU 发射抽象；冷单步扩展 `State::single_step` 为 `single_step_soft_mmu` 并使用**每线程 1 页 16 KiB 可复用 scratch 可执行页**（不塞进 24 MiB `Arena::publish_transient`）。
- **零额外 GPR、零 `NZCV` 破坏的最小内联序列（仅用 `x16`/`x17`）**：

```asm
; 输入: x16 = guest_ea; 仅破坏 x16/x17; 100% 保持 NZCV
add  x17, x16, #(N-1)          ; [1] N>1 时跨 4K 检测（N=1 省略 1..3）
eor  x17, x17, x16             ; [2]
tbnz x17, #12, .Lslow_cross    ; [3] 跨 4K 转产物尾部慢路径
ldr  x17, [x28, #WINDOW_SIZE]  ; [4] 动态 capacity（312 GiB <= 2^63）
sub  x17, x16, x17             ; [5] 必须精确检查 capacity，不可用 lsr #39！
bic  x17, x17, x16             ; [6] bit 63 == 1 当且仅当 0 <= x16 < capacity
tbz  x17, #63, .Lslow_oob      ; [7] 全 u64 域精确拦截越界
ldr  x17, [x28, #PAGE_TABLE]   ; [8] 平坦 624 MiB 4K PTE 表基址
ror  x16, x16, #12             ; [9] w16 = vpn (bits[31:27]==0), 高 12 位保 page_off
ldr  x17, [x17, w16, uxtw #3]  ; [10] 单次访存读 PTE[vpn]
ror  x16, x16, #52             ; [11] 比特精确还原 x16 = guest_ea
cbz  x17, .Luniform            ; [12] Uniform/M1-RO/M2-空洞走主窗硬件
tbz  x17, #PERM_BIT, .Lslow    ; [13] 权限不足 / watched / 未驻留 / 过渡态
bic  x17, x17, #0xfff          ; [14] x17 = alias_delta
.Luniform:
add  x16, x27, x16             ; [15] x16 = B + guest_ea
add  x16, x16, x17             ; [16] host_va（Uniform 加 0，Mixed 加 delta）
ldr/str ..., [x16]             ; [17] 真实访存（保留寄存器源在 x16 算完后借 x17 加载）
```

- **`.Lslow` / `.Lslow_oob`**：严禁靠读主窗造故障（M1 下过渡态/未驻留不会故障，OOB 会越界读宿主内存）；走专用冷退场（`BRK #SOFT_MMU` 或新 `ExitKind`），经 `RecoveryTable` 恢复精确 `Frame.pc` 回 Rust 锁 `space` 串行化/懒建槽/报精确 `SEGV`。
- **`.Lslow_cross`（跨 4K 非对齐访存）**：扩展 `shim_helper_trampoline` 提供 A64 全寄存器版；拆分 `P0`/`P1`，**双页前置权限/监视/EOF 校验**（`P1` 文件写先做 1B 探针拦截截断 `SIGBUS`），借 64B 栈缓冲分半读写（`LD1–LD4` 原地交织/去交织），两半均成功后才提交前后变址写回（保证故障对 `P0` 零副作用写入）。`x64/fx.rs`、`xsave.rs`、`x86.rs`、`x87.rs`、`string.rs` 等多偏移块访存逐偏移走 Soft-MMU。

#### 2. 精确恢复与弃用多对一别名反表
- 去优化点禁用 `Shadows`、`a64_mapped_base`、`x64_rebuilt_base` 与 `Location::GuestAddress(16)`（此时 `x16` 为 `alias_va` 而非 `B + guest_va`）。
- **禁止建立 `alias_va -> guest_va` 槽位反表**：因 `AliasKey` 按 `(resource_id, host_off_16k, writable, shared)` 去重，同一物理页可映射多个客体 VA（ring buffer / `mremap` / 共享库），反表数学上多对一无解。
- **替代方案**：`signal/recovery.rs:90` 检测到 `native_address` 落在 `AliasPool` 区间时：
  - `SIGSEGV`（必然是 `quarantine`/淘汰竞态）：不交付 Sentry，直接回恢复后的 `Frame.pc` 重试重查 PTE；
  - `SIGBUS`（极冷截断文件 EOF）：回恢复后的 `Frame.pc` 执行 1 次 `single_step_soft_mmu` 以精确 `guest_ea` 交付 `si_addr`。

#### 3. 原子指令、缓存维护与 `futex`
- **A64 `LDXR`/`STXR`/`LDXP`/`STXP` 活锁根治**：含独占区的产物一遇任何 Mixed 故障（含区间内热栈 spill），立即**整区去优化**——在 `LDXR`/`LDXP` **之前**预查 4K PTE 并将 `alias_va` 缓存于空闲 GPR/Q-lane，保证 **`LDXR..STXR` 之间零额外内存访问**（规避 ARMv8 B2.9.5 清除本地独占监视器）；罕见区间内含其他 Mixed 访存或变基址 `STXR` 的手写汇编兜底退回进程内 `atomic_sync::exclusive()`。
- **LSE / `LOCK` / `CMPXCHG16B` / `futex`**：对齐及 16B 内未对齐原子指令在 `alias_va` 上执行真实原生原子（保跨进程与 Sentry `futex` 硬件一致，对齐 4B `futex` 绝不退回进程内 `atomic_sync`）；跨 16B 且跨 4K 改造 `runtime/executor/rust/src/backend/control/x64/atomic.rs:51-78` 在 `atomic_sync::exclusive()` 下走双页拆分读写。
- **`IC IVAU` / `DC CVAU/CVAC/CIVAC/ZVA`**：纳入 Soft-MMU 在 `alias_va` 上执行真实维护指令；`backend/cache.rs:51` 的 `record_invalidation` **必须记录 `guest_ea`**（不可用 `alias_va - window_base`）。

#### 4. 防 `memcpy` 全局污染、热栈与 L2 缓存
- **延迟去优化阈值（`DEOPT_THRESHOLD = 16–32`）**：杜绝启动期一次性 Mixed 访存污染 `libc`/`ntdll`/`ucrtbase` 共享通用函数。
- **块首 `PTE == 0` 快慢双路径分流（Block-Entry Fast/Slow Split，~150 LOC，必选）**：对达阈值的热点块/循环（如 `memcpy`/`memset`/`strlen`），在块首对基址寄存器做 1 次平坦 PTE 判零（~5–6 指令）：`PTE == 0` 进原 100% 无损 `[x27 + reg]` 快速循环体，`PTE != 0` 进 Soft-MMU 慢路径体。64 KiB Uniform `memcpy` 额外开销从 3–4× 退化压回 **`<0.1%`**（+12 条指令）。
- **A64 块级 `SP` 基址缓存**：保持硬件 `SP = B + guest_sp` 不变；同块内 `SP` 未改写且偏移落在同 4K 页时，块首仅翻译 1 次 `host_sp_base`，后续 `[sp, #off]` 退回单条 `[x16, #off]`，且同块 `[sp, #off]` 批量去优化防连续重编撑爆 Arena。
- **L2 持久缓存 `SHC3`**：`Code::persistent()` 增加 `&& deopt_pcs.is_empty()` 豁免去优化产物；Uniform 产物键（`entry & 0xfff`）与 4096 B 重定位零改动。

---

## 五、11 项红队必打漏洞补丁检查表（验收门禁）

| # | 漏洞 / 冲突 | 源码锚点 | 强制补丁 |
| --- | --- | --- | --- |
| 1 | `lsr #39` 越界检查放过 `[312G, 512G)`，可越界读 624 MiB PTE 甚至直写宿主内存 | 内联查表序列 | 改用动态 `WINDOW_SIZE` 4 指令精确检查（`ldr/sub/bic/tbz #63`）；采纳 1 级平坦 PTE 否决 2 级表 |
| 2 | `.Lslow` 退场未定义 / M1 下靠主窗造故障失效 | 内联查表 `.Lslow` | `.Lslow`/`.Lslow_oob` 走 `BRK`/冷退场回 Rust；`.Lslow_cross` 走全寄存器 `shim_helper_trampoline` |
| 3 | `alias_va -> guest_va` 槽位反表多对一数学无解 | `signal/recovery.rs:90` | 废弃反表：`AliasPool` 内 `SIGSEGV` 原 PC 重试，`SIGBUS` 走 `single_step_soft_mmu` 拿精确 `guest_ea` |
| 4 | `code_write()` 漏检 `ESR.CM` 误把 Wine `DC CVAU` 当 SMC 写解除监视 | `hosted/state/synchronization.rs:43` | 补 `&& (esr & (1 << 8) == 0)` |
| 5 | `IC IVAU` `record_invalidation` 记录垃圾地址 `alias_va - window_base` | `backend/cache.rs:51` | 加 `alias_delta` 前记录真实 `guest_ea` |
| 6 | `source.rs` 持 `&self` 遇 LRU 淘汰槽（`ALIAS_RESIDENT=0`）无法取码 | `address_space/source.rs` | 只读/共享 `FileResource` 回退 `pread(resource.file(), off)` |
| 7 | `MAP_PRIVATE` 每进程私有 Phase-Repair 破可见性且引发 N× 内存放大 | `mm/pma.go:367-420` | 仅对 EROFS/`F_SEAL_WRITE` 建 Sentry 全局共享相位缓存（`EvictableMemoryUser`）；可变文件仅写 CoW 对齐；永不修 `.text` |
| 8 | `pgalloc` 4K 释放触发 16K `PUNCH_HOLE` 存在并发 `Allocate` 误清零竞态 | `pgalloc/pgalloc.go:1522-1600` | 复刻 `unfreeHuge` 实现 `subreleased16k`，凑齐 4×4K 后单次 16K `PUNCH_HOLE` 再出 `unfreeSmall` |
| 9 | 单一 `ProtectObserver` 破 CoW、触发只读 `MAP_PRIVATE` 孤儿分叉、`ENOMEM` 与剥 `PROT_EXEC` | `mm/{syscalls.go:785,lifecycle.go:340}` | 拆为单 PMA `ProtectIfMapped`（仅降权、跳空洞、保 `EXEC`）+ 提权走现有 `mm.mapASLocked` (`MapFile`) |
| 10 | `shim_native_check_guarded` 遇 M2 位图静默错译原生 ARM64EC 代码 | `runtime/executor/rust/src/runtime/asm/fixup.rs:33-34,77-78` | 内联查平坦 PTE 或转 Rust 慢路径查 `is_native_code` |
| 11 | `memcpy` 多态去优化污染全进程 3–5× 退化 + SELinux 拒读 `max_map_count` | DBT 去优化 / `AliasPool` | `DEOPT_THRESHOLD=16..32` + 块首 `PTE==0` 快慢双路径 + `xta64.rs` 16K 提交 + `max_map_count` 失败回退 `8192` |

---

## 六、Wine / Box64 / 外设核查结论备忘

- **原生 ARM64 Wine 10/11（`guest/xta64/wine/`）**：
  - 上游 Wine 默认满提交 `>= 1 MiB` 线程栈，`PAGE_GUARD` 位于栈底而非栈顶；真正高频 Mixed 源是：① `xta64.rs:210,272` 自造 4K 混页（改 `16384` 即根除）；② 4K PE `.rdata`/`.data` 节交界（共享重对齐缓存清掉段内 ~95%，节首 4K 为 M1 仅写慢）；③ `VirtualAlloc(4K)` / 懒提交栈 / Fiber / Mono GC 哨兵 / 部分 TEB 4K 提交。
  - `PEB->EcCodeBitMap`（4K/bit）、`chkstk_arm64.S` / `load_config_arm64ec.S`（`#-4096`）在 3A 下语义 100% 匹配。
- **Linux x86/x64（`guest/xta64/linux/`）**：`boot` 编译未定义 `-DDYNAREC`（Box64 `protectDB` 未激活，代码监视唯一归属 `shim`），`ExecutionBridgeCache` 已 16K 对齐，`guest/xta64/linux/` 几乎零改动即可获与 4K 宿主等价兼容性。
- **外设零拷贝**：现有 guest 图形/编解码/摄像头/推理库全部以 `addr = NULL` + `MAP_SHARED` 映射（零 `MAP_FIXED`），配合 gVisor `mm` 16K 优选同余选址与 `v4l2`/`virtgpu` `HostPageSize` 对齐可保 99.9% 硬件直映；极端 `MAP_FIXED` 非对齐走 Alias Pool 真 `MAP_SHARED` 零拷贝。

---

## 七、工程量、性能预估与分阶段实施计划

### 7.1 全栈工程量重估

| 层次 | 核心范围 | 净增/改 LOC | 预估人周 | 风险 / 长期维护代价 |
| --- | --- | --- | --- | --- |
| **gVisor + Sentry + 外设 + Guest** | `hostarch` 双轨、`pgalloc`（`subreleased16k` + 相位对齐 + `mincore`/`madvise`）、`mm`（对齐/`MRemap` 保相位/`ProtectIfMapped` + `mapASLocked`）、共享相位重对齐缓存、`decorfs` 4K EOF、`v4l2`/`virtgpu`/`usb` 16K、`vdso` 16K、`xta64.rs` 16K | ~1,360–1,960 | 2.5–3.5 | 中 / 低（`3rdparty/gvisor/` 改动约 10 文件，rebase 0.5–1 天/版） |
| **Executor 内存与协议** | `wire.go`/`bootstrap`/`ProtocolRegion`/`shared.rs` 16K、1 级平坦 624 MiB PTE + `AliasPool`（extent/quarantine/8192 VMA cap）、4 态 `reconcile_host_page` + `watch.rs` 融合 + `O(mapped)` `unmap` + `source.rs`/`gate.rs`/`fixup.rs`/`ESR.CM` | ~3,180–3,980 | 2.5–3.5 | 中高 / 中（核心在并发 TLB 射杀与锁序） |
| **`shim` DBT 后端与去优化** | 106 访存点统一抽象 + Soft-MMU 发射（精确 `capacity` 检查/跨 4K 拆分/`IC`/`DC`）+ 块首快慢双路径防污染 + 块级 `SP` 缓存 + 独占区整区去优化 + `atomic_sync` 跨 4K + 每线程 16K scratch 单步页 | ~4,950–6,650 | 4.5–6.5 | 高 / 中高（永久税：后续新增访存指令均须走统一抽象） |
| **专项与 16K 压力测试** | 4K 零回归、16K 跨页/并发 `LDXR`/`STXR`/SMC/CoW/`mremap`/`fork`/VMA 耗尽/Wine 全链路 | ~2,000–2,800 | 2.0–3.0 | 中 |
| **全栈合计** | — | **~11,500–15,400** | **11.5–16.5 人周（3–4 人月）** | **高复杂度，边界清晰** |

### 7.2 性能预估

| 场景 | 指令膨胀 | 额外延迟 / 吞吐开销 | 端到端影响 |
| --- | --- | --- | --- |
| 4 KiB 宿主 | 1.00× | 0 cycles | **0.0% 损耗** |
| 16 KiB 宿主 · Uniform 纯色热路径 | 1.00× | 0 cycles | **~0.0%（<0.5% 边界噪声）** |
| 16 KiB 宿主 · Mixed 冷故障（未去优化） | — | ~15–50 µs（scratch 单步存根） | 仅容忍极冷路径 |
| 16 KiB 宿主 · Mixed 热数据去优化 | 单点 6×–15×；整块 ~1.5×–2.5× | +6–10c（L1D）/ +14–20c（L2D） | 访存密集 2.5×–4.0×；配块首快慢分流后 Uniform `memcpy` <0.1% |
| 16 KiB 宿主 · Mixed 热栈去优化 | 无 SP 缓存 3×–5×；有块级缓存 1.4×–2.0× | 每块 +8–12c（块级缓存） | 1.3×–2.0× |
| 16 KiB 宿主 · ARM64 Wine 10/11 稳态 | — | — | 配齐 4 项防污染后预估 **~5%–15%**（高密度 `VirtualAlloc(4K)`/Mono GC 局部热点 ~1.3×–2.0×） |

### 7.3 分阶段实施路线图

1. **Phase 0（3–5 天，零入侵立项门禁）**：
   - 在现有 4K 真机/模拟器采集 ARM64 Wine 11.16（`smoke_x64` / `mono_smoke` / DXVK）与 Box64 的 `/proc/<pid>/maps` 与热点采样；
   - 按 16K 桶离线统计 Mixed 桶占比及 TEB / 热栈 / PE 节交界热访存占比，确认热 Mixed 访存占比在可接受区间（如 `< 5%–10%`）后再正式立项投入。
2. **Phase 1（2.5–3.5 周，协议 + gVisor/Sentry + 16K 基础联通）**：
   - 落地 `wire.go`/`ProtocolRegion` 16K 对齐、`hostarch` 双轨、`pgalloc`（`subreleased16k` + 相位对齐 + `mincore`/`madvise`）、`mm` 16K 优选对齐 + `MRemap` 保相位 + `ProtectIfMapped`、`decorfs` 4K EOF、`v4l2`/`virtgpu`/`usb` 16K 对齐、`vdso` 16K 合并、`xta64.rs` 16K 提交。
   - **验收**：API 35/36 16K 模拟器启动容器并跑通全部 Uniform ARM64 Linux 负载；4K 真机零回归。
3. **Phase 2（3–4 周，Executor 4 态机 + 1 级平坦 PTE + AliasPool + 正确性闭环）**：
   - 落地 624 MiB 平坦 PTE + `AliasPool`（extent/quarantine/8192 VMA cap + SELinux 回退）+ 4 态 `reconcile_host_page` + `watch.rs` 融合 + `O(mapped)` `unmap` + `source.rs`/`gate.rs`/`fixup.rs`/`ESR.CM` 修复 + 冷路径统一 Soft-MMU 单步存根 + 独占区整区去优化 + `signal/recovery.rs` 弃反表。
   - **验收**：ARM64 Linux / Box64 官方 58 项测试 / Wine 探针与并发压力测试（`LDXR`/`STXR`、SMC、CoW、`mremap`/`fork`）**100% 功能正确通过**。
4. **Phase 3（3–4 周，性能闭环与防污染）**：
   - 重构 `backend/` 106 处访存点为统一 Soft-MMU 发射 + 块首 `PTE==0` 快慢双路径分流（根治 `memcpy` 污染）+ 块级 `SP` 缓存 + `DEOPT_THRESHOLD` + Sentry 全局 EROFS 共享相位重对齐缓存。
   - **验收**：16K 模拟器/真机端到端性能与内存压测（Uniform ~0%、Wine 稳态压至 ~5%–15% 损耗），完成后回填正式文档并删除本 `docs/todo/` 文件。
