# 4 KiB / 16 KiB 双宿主页与子页虚拟化

[文档目录](../../README.md) · [shim 概览](overview.md) · [Hosted 执行](hosted.md) · [代码生成](codegen.md) · [精确恢复](recovery.md) · [asl 执行平台](../kernel/asl-platform.md)

> 对应代码：`runtime/executor/rust/src/soft_mmu.rs` · `runtime/executor/rust/src/runtime/memory/` · `runtime/executor/rust/src/runtime/soft_mmu/` · `runtime/executor/rust/src/backend/memory/soft_mmu/` · `runtime/sentry/go/pkg/sentry/platform/asl/` · `runtime/sentry/go/pkg/sentry/extensions/internal/hostdev/` · `3rdparty/gvisor/`

ASL 将所有客体 Linux 与 Wine 程序的逻辑虚拟页大小锁定为 **4 KiB**，同时原生兼容 **4 KiB 与 16 KiB 宿主页 Android 内核**（拒绝 64 KiB 等其他宿主页尺寸）。在 4 KiB 宿主页设备上，客体地址空间 1:1 映射进主窗口，零 Soft-MMU 或别名池开销；在 16 KiB 宿主页设备上，系统通过三层协作（Sentry/gVisor 相位对齐 → Executor 平坦 PTE 与别名池调和 → DBT 局部 Soft-MMU 与块级快路径）在 `Uniform` 页保持原生直映速度，并在混合子页精确维持 4 KiB 权限、空洞、写监视与异常语义。APK 原生库与 EROFS 镜像的 `16 KB Page Size` 构建期封装对齐见[运行期资产与 rootfs](../kernel/assets-and-rootfs.md)与[构建指南](../../development/building.md)。

```mermaid
flowchart TB
    L1["Layer 1 · Sentry 与 gVisor 内核层：HostPageSize 双轨 · pgalloc 相位对齐 · PhaseCache · ProtectIfMapped · hostdev 缓冲对齐"]
    L2["Layer 2 · Executor 内存与调和层：624 MiB 平坦 4 KiB PTE · 128 MiB AliasPool · 4 态 reconcile_host_page"]
    L3["Layer 3 · DBT Soft-MMU 与恢复层：Direct / SingleStep / Deopt · Fast/Slow Split · A64 SP 缓存 · BRK 与无反表恢复"]
    L1 -->|"16 KiB 对齐协议区与映射命令"| L2
    L2 -->|"Uniform 主窗直映（PTE = 0）或 Mixed 别名槽"| L3
    L3 -->|"冷单步 · 达阈值去优化 · 懒建槽 / 精准异常"| L2
```

---

## Layer 1: Sentry 与 gVisor 双页兼容

Layer 1 在 gVisor 内核与 `platform/asl` 层解耦客体页（`PageSize = 4096`）与宿主页（`HostPageSize`），目标是让尽可能多的 16 KiB 宿主页在分配与装载阶段自然收敛为 `Uniform` 直映，减少运行期落入混合子页的概率。

| 组件 | 机制与不变量 |
|---|---|
| `hostarch` 与 `asl.New` 双轨校验 | `pkg/hostarch` 锁定 ARM64 客体 `PageSize = 4096`，运行期读取实际 `HostPageSize`；`platform/asl` 启动校验客体页为 `4096` 且宿主页仅为 `4096` 或 `16384` |
| 静态协议区对齐 | `contracts/abi/go/hosted/wire.go` 固定 `GuestPageSize = 4096`、`ProtocolAlign = 16384`、`ProtocolBytes = 0x814000`，两种宿主页内核共用同一静态 ABI，见 [asl 执行平台](../kernel/asl-platform.md) |
| `pgalloc` 相位分配与回收 | `AllocOpts.{Align,Phase}` 由 `mm`/`fsutil`/`tmpfs`/`erofs` 透传，优先分配 16 KiB 相位一致的后备页；4 KiB 子页释放经 `subreleased16k` 归并为整张 16 KiB 宿主页后再打洞归还，`mincore`/`MADV_POPULATE_WRITE` 按宿主页对齐 |
| `mm` 同余选址与 48 MiB `PhaseCache` | 16 KiB 对齐 ASLR、`MapStack` 与栈 CoW，匿名 `MRemapMayMove` 保持 16 KiB 相位；对只读 EROFS 与 `F_SEAL_WRITE\|F_SEAL_SHRINK` memfd 提供 48 MiB LRU 共享不可变相位重对齐缓存（`mm/phase_cache.go`，配合 `DelayedEvictionManual` 与 `EvictableMemoryUser`） |
| `ProtectIfMappedAddressSpace` 降权 | 纯降权（`oldPerms.SupersetOf(newPerms)` 且 `newPerms.Any()`，如 `mprotect` `RW→R`/`RWX→RX` 或 `fork` CoW 降权）走 `MappingChannel` 的 `SYS_MPROTECT`，静默跳过未映射空洞并在执行端保留逻辑 `PROT_EXEC`；降至 `PROT_NONE` 走 `Unmap`；提权及 `RW/RX` 混合变更由 `mm.MProtect` 走 `mapASLocked`（`MapFile`），避免对只读 `MAP_PRIVATE` 映射调用 `SYS_mprotect` 破坏共享一致性 |
| `[vvar+vdso]` 16 KiB 合并 | `pkg/sentry/loader/vdso.go` 将连续的 `vvar` 与 `vdso` 合并到同源 16 KiB 区域，在执行端直接收敛为 `Uniform`（`R` + `RX` 同源合并） |
| 4 KiB / 16 KiB Checkpoint 互通 | 同一构建的 `checkpoint.img` 在 4 KiB 与 16 KiB 宿主页内核间互通：保存前通过 `MemoryFile.StartEvictions` 排空 `PhaseCache`，恢复时 `pgalloc` `LoadFrom` 自动对账 `subreleased16k`，见 [Checkpoint 与 Restore](../kernel/checkpoint.md) |
| 扩展设备宿主页缓冲对齐 | `extensions/internal/hostdev` 提供 `HostPageRoundUp(size)` 向上取整至 `hostarch.HostPageSize`，统一约束 `virtgpu`（GEM / DRM ioctl）与 `v4l2`（摄像头与硬编解码队列 mmap）；USB 直通池 `usb/urb_pool.go` 通过 `urbSmallBucket() = max(4 KiB, HostPageSize)` 对齐离堆 URB 缓冲 |

gVisor 树内接缝主题与基线查法见[上游子模块分支与补丁维护](../../development/forks.md#当前分支基线总览)。

---

## Layer 2: Executor 子页内存与别名池

在 4 KiB 宿主页内核上，Executor 不分配平坦 PTE 表或别名池。在 16 KiB 宿主页内核上，Executor 以**平坦 4 KiB PTE 表 + 128 MiB `AliasPool` + 4 态宿主页调和机**维护精确的 4 KiB 客体视图，并与代码/数据写监视机制融合。

```mermaid
flowchart TB
    H["16 KiB 宿主页 H（含 4 个 4 KiB 客体子页）"] --> C{"4 个子页的映射与权限状态"}
    C -->|"全未映射"| E["Empty：主窗 PROT_NONE · PTE 全 0（硬件直报 SEGV_MAPERR）"]
    C -->|"全映射 · 同底层 · 连续相位对齐 · 宿主权限一致"| U["Uniform：主窗 16 KiB 直映 · PTE 全 0（零别名槽 · 全速）"]
    C -->|"全映射可读 · 同 16 KiB 底层 · 权限或监视不同"| M1["MixedSameBacking M1：主窗 PROT_READ · 只读/监视页 PTE = 0 · 未监视可写页指别名槽"]
    C -->|"含空洞 / PROT_NONE / 多源 FD / 相位错位"| M2["MixedDisjoint M2：主窗 PROT_NONE · 空洞 PTE = 0 · 已映射页指 AliasPool 或置 NON_UNIFORM"]
```

### 平坦 4 KiB PTE 表（624 MiB 懒分配）

平坦 4 KiB PTE 表按 4 KiB 客体页号直索，每项为 1 个 64 位 `AtomicU64`（覆盖默认 312 GiB 地址窗口共 624 MiB 匿名私有保留区，仅非零写入页占物理内存）。当地址窗口 `>= 1 GiB` 时，窗口两端各设 4 GiB `PROT_NONE` 保护带（总保留 320 GiB），防止负规范地址回绕命中平坦 PTE 表等宿主元数据。

**全零项（`PTE == 0`）**表示该 4 KiB 子页直接由主窗口硬件承载（`Empty` 或 `Uniform`），不消耗别名槽也不占 PTE 物理页。非零项采用统一位布局（单源定义于 `runtime/executor/rust/src/soft_mmu.rs`）：

| 位段 | 常量名 | 含义 |
|---|---|---|
| `bits [63:12]` | `PTE_DELTA_MASK`（`!0xfff`） | 相对主窗口的有符号页增量 `(host_4k_va - (B + guest_4k_va)) & !0xfff` |
| `bit 0` | `PTE_EFF_R` | 宿主页有效可读权限 |
| `bit 1` | `PTE_EFF_W` | 宿主页有效可写权限（被写监视时清零） |
| `bits [4:2]` | `PTE_LOGICAL_R` / `W` / `X` | 客体逻辑 `PROT_READ` / `PROT_WRITE` / `PROT_EXEC` |
| `bit 5` | `PTE_MAPPED` | 该 4 KiB 客体子页已映射 |
| `bit 6` | `PTE_WATCHED` | 启用了代码自修改或折叠数据写监视 |
| `bit 7` | `PTE_DIRECT_WINDOW` | 主窗口本身已直映可读（M1 只读/监视子页快路径标记） |
| `bit 8` | `PTE_ALIAS_RESIDENT` | 已在 `AliasPool` 分配并驻留 16 KiB 别名槽 |
| `bit 9` | `PTE_TRANSITION` | 宿主页重调和或槽位切换过渡标记 |
| `bit 10` | `PTE_NON_UNIFORM` | 位于 M2 混合页且尚未分配别名槽，触发懒建槽 |

### 128 MiB `AliasPool` 别名池

`AliasPool` 为无法直接合入主窗口的 M1 可写子页与 M2 已映射子页分配 16 KiB 别名槽：

| 机制 | 契约与参数 |
|---|---|
| 容量与去重键 | 固定 128 MiB VA 预留（`DEFAULT_POOL_BYTES = 128 MiB`）；只读与共享槽按 `AliasKey(FileResource, host_off_16k, writable, shared)` 去重并支持连续区段合并，多个客体 VA 可共享同一物理别名槽 |
| 私有脏槽（`private_dirty`） | 匿名页或文件 `MAP_PRIVATE` 写时复制槽不可驱逐，固定保留至对应客体映射解映射 |
| 隔离队列（Quarantine） | 槽位活跃引用归零时立即重置映射并释放 `Arc<FileResource>`，先转入 `PROT_NONE` 隔离队列，待下一次 `RunControl::suspend()` 排空全部执行线程后复用，防止并发执行线程访问旧 VA |
| VMA 配额与冷淘汰 | 读取 `/proc/sys/vm/max_map_count`（SELinux 拒读时回退 `8192`），按 `(max_map_count / 4).clamp(512, 4096)` 计算别名 VMA 预算（回退时为 `2048`）。满额时在锁外经 `Entry::EvictAliasPool` 暂停执行线程，淘汰最冷的 25% 可驱逐共享槽并清零其 `PTE_ALIAS_RESIDENT` |

### 4 态宿主页调和机与写监视融合

每次映射编辑或写监视状态变化后，`reconcile_host_page(H)` 按 4 个子页的最终逻辑状态将 16 KiB 宿主页统一收敛至上图的四种形态之一：

| 宿主页状态 | 主窗口权限 | 平坦 PTE 策略 | 典型场景 |
|---|---|---|---|
| `Empty` | `PROT_NONE` | 全 `0` | 未映射区，硬件直接报告 `SEGV_MAPERR` |
| `Uniform` | 16 KiB 直映 | 全 `0` | 绝大多数匿名堆、16 KiB 对齐段与 `[vvar+vdso]`（`R` + `RX` 同源合并），零别名槽、原生全速 |
| `MixedSameBacking`（M1） | 交集 `PROT_READ` | `RO`/`RX`/`RW+WATCHED` 保持 `PTE = 0`（读直走主窗）；仅未监视 `RW` 子页指向可写别名槽 | 同源 ELF `.text`/`.rodata` 与 `.data` 共用 16 KiB 页，或 x86/x64 监视代码页紧邻可写数据页；写监视只改 `PTE_WATCHED` 并重调和，消除 16 KiB 假共享 SMC 写风暴 |
| `MixedDisjoint`（M2） | `PROT_NONE` | 空洞写 `0`；已映射子页指向 `AliasPool` 槽或置 `PTE_NON_UNIFORM` 触发懒建槽 | 小于 16 KiB 的非连续 `mmap`、带 `PROT_NONE` 守卫页的栈或跨源映射 |

**同步、锁序与旁路一致**：
- **锁序与预暂停**：写监视若需射杀共享别名 TLB，经 `Entry::WatchSuspend` 在 `RunControl::suspend()` 内完成，严格遵守 `RunControl::edit -> State::space -> State::code` 锁序。映射编辑若无法靠单次宿主映射原子撤销曾授权给其他线程的共享别名 VA，或涉及 `interwork` 路径，则触发 `edit_requires_pre_suspend` 预先暂停全部执行线程。
- **整窗 `munmap` 回收**：空闲归池执行整窗 `munmap` 时，在 16 KiB 宿主上对 624 MiB 平坦 PTE 表执行 `MADV_DONTNEED`（纯 Uniform 跳过）并单次重置 `AliasPool`（归还物理页与 VMA）。
- **全旁路一致**：`Gate`（`read`/`write`/`check_doorbell`/`resident`）按 4 KiB 查平坦 PTE 分段读写；`source.rs` 逐 4 KiB 切块取码并遵守 4 KiB EOF 边界，对已驱逐的只读/共享别名槽直接回退 `pread`；纯汇编 `shim_interwork_bridge_direct` 与 `shim_native_check_guarded` 均支持按平坦 PTE 解析落在 M2 页中的 `stack_record`、`ExecutionStateView` 与 `PEB->EcCodeBitMap`（`PTE == 0` 零额外访存）。

---

## Layer 3: DBT Soft-MMU 与故障恢复

后端经 `Compiler::compile_block_with(..., SoftMmuMode)` 共用同一套 Soft-MMU 发射机制实现冷单步与热去优化，不另写客体 ISA 解释器。

```mermaid
flowchart TB
    D["Direct 原生块（4 KiB 与 Uniform 零改动）"] -->|"首次命中 Mixed 宿主页故障"| SS["SingleStepScratch 线程私有 16 KiB 暂存页（SoftMmuMode::SingleStep）"]
    SS -->|"累计命中小于 DEOPT_THRESHOLD 24"| D
    SS -->|"达到阈值 24 或 A64 独占块首击 1"| DO["登记 Code.deopt_pcs 并重编为 SoftMmuMode::Deopt"]
    DO --> FS{"满足快路径分析条件？"}
    FS -->|"A64 [sp, #off] 块"| SP["块级 SP 缓存 + collect_block_sp_access_pcs 批量去优化"]
    FS -->|"循环或至少 2 处去优化访存"| BI["Block-Entry Fast/Slow Split（块首 PTE == 0 守卫分流）"]
    FS -->|"A64 独占区"| EX["整区去优化：PreResolved 预解载体或 AtomicSync 排他回退"]
    FS -->|"一般稀疏去优化点"| SM["仅在去优化 PC 发射内联平坦 PTE 序列"]
```

### 零额外 GPR、零 `NZCV` 内联翻译序列

Soft-MMU 内联发射仅使用后端临时寄存器 `x16`/`x17`，零 `NZCV` 副作用，覆盖全部 A64/x64/x86 访存族（标量、成对、SIMD、`LD1–LD4`、`FX`/`XSAVE`/`x87`、字符串与原子指令）；全路径禁用基址影子、`a64_mapped_base` 与 `Location::GuestAddress(16)`（A64 `SP` 前/后索引写回改用 `Location::DisplacedSp(delta)`）：

1. **跨 4 KiB 检测（`N > 1`）**：`add x17, x16, #(N-1); eor x17, x17, x16; tbnz x17, #12, .Lslow_cross`。
2. **动态窗口边界检查**：`ldr x17, [x28, #WINDOW_SIZE]; sub x17, x16, x17; bic x17, x17, x16; tbz x17, #63, .Lslow_oob`，零 `NZCV` 副作用精确拦截 `[window_size, u64::MAX]`。
3. **平坦 4 KiB PTE 查询**：`ldr x17, [x28, #PAGE_TABLE]; ror x16, x16, #12; ldr x17, [x17, w16, uxtw #3]; ror x16, x16, #52`。
4. **主窗直通或别名平移**：`cbz x17, .Luniform` 直通主窗（加 0）；否则校验 `PTE_EFF_R` / `PTE_EFF_W`（失败跳 `.Lslow`），清除低 12 位取有符号 `alias_delta` 计算 `host_va = x27 + x16 + x17`。`SingleStep` 模式在 `.Luniform` 前无条件记录 `Frame.soft_mmu_ea` 供截断文件 `SIGBUS` 精确恢复。

### 跨 4 KiB 跳板、去优化阈值与块级快路径

| 机制 | 触发条件与实现细节 |
|---|---|
| 跨 4 KiB 跳板（`shim_soft_mmu_trampoline`） | `.Lslow_cross` 冷桩在产物末尾写 `Frame.soft_mmu_ea`，于 `.Lret - 8` 内嵌 8 字节对齐 64 位 `SoftMmuCrossDesc` 并跳入跳板。跳板在宿主栈建立 **832 B 栈帧**（64 B 控制头 + 768 B `SoftMmuContext` 保存 `x0..x30`、`guest_sp`、`q0..q31`、`NZCV`、`FPCR`/`FPSR` 并切回宿主 `x18`）。Rust 助手 `shim_helper_soft_mmu_cross` 先 P0 后 P1 校验权限与 EOF，写前经无竞态 `shim_probe_write_u8`（`ldxrb`/`stxrb`）探测两页防半提交，随后分半读写并直接提交目标槽、写回、`LD1–LD4` 交织或 10 字节 `x87` 扩展精度数；成功返 `.Lret + 4`（已提交点），故障返 `.Lret + 0`（执行 1 字 `BRK`） |
| 冷单步与延迟去优化阈值 | 非独占产物遇到混合页故障先在每线程独立双映射 16 KiB `SingleStepScratch`（`ActiveOwner::Single`，不消耗 64 MiB Arena，支持 `atomic_resume` 与闭合 A64 独占区）执行单步。同一客体 PC 累计命中达 **`DEOPT_THRESHOLD = 24`**（A64 独占块为 **`1`**）后登记入 `Code.deopt_pcs` 并重编，防止偶发混合页访问污染 `libc`/`ntdll` 共享函数 |
| 块首 `PTE == 0` 快慢双路径分流（Fast/Slow Split） | 适用于含循环（含 `REP MOVS/STOS/LODS/CMPS/SCAS`）或 ≥2 处去优化访存的块（上限 `MAX_DUAL_BODY_INSTRUCTIONS = 256` 条指令、至多 `MAX_SPLIT_GUARDS = 4` 个独立入口/前缀拷贝基址、不含原子/独占指令）。块首以零 `NZCV` 守卫核对全部基址非跨 4 KiB、在窗口内且 `PTE == 0`：全命中进入 100% 原生 `[x27 + reg]` Fast Body（循环回边留在 Fast Body 内），任一未命中进入 Soft-MMU Slow Body；Uniform 推进至 Mixed 边界至多触发 1 次单步即切入 Slow Body，无活锁 |
| A64 块级 `SP` 基址缓存与批量去优化 | 保持硬件 `SP = B + guest_sp` 不变。当 A64 块内去优化点为 `[sp, #off]`（支持整块 `SP` 不变、序言常量 `add/sub sp, sp, #imm12` 与尾声恢复，排除循环改 `SP` 或偏移跨度 `> 4096`），借用 1 个空闲 GPR 在块首一次完成 16 B 对齐检查（保 `SCTLR_EL1.SA0`）、单 4 KiB 跨度校验与 PTE 翻译，装入 `carrier = sp + sp_delta + alias_delta`（同时覆盖 Uniform 与 M2 混合栈），块内标量/成对/SIMD `[sp, #off]` 退化为单条 `[carrier, #off]`。运行时经 `collect_block_sp_access_pcs` 将同块全部 `[sp, #off]` 一次批量登记去优化 |
| A64 独占区整区去优化 | 含 `LDXR`/`LDXP`（`Artifact::has_a64_exclusive`，经 `SHC3` 零解码物化后保留）首击即整区去优化：独占窗内无其他混合访存且基址不变时走 `PreResolved`（在 `LDXR`/`LDXP` 前一次查 PTE 并将 `alias_va` 存入额外空闲 GPR 或 Q lane，bit 63 编码 `!EFF_W`，`STXR`/`STXP` 测到无写权时跳冷桩带 `guest_ea` 发 `BRK #0x7001` 防只读 M2 页活锁）；否则退回 `AtomicSync`（入口经 `ExitKind::AtomicBegin` 取进程内 `atomic_sync::exclusive()`，用 `Frame.soft_mmu_val[1]` 维护局部独占标志并将 `STXR`/`STXP` 降级为普通 Soft-MMU 写） |
| x64/x86 跨 4 KiB 原子与缓存维护指令 | `CMPXCHG16B` 先校验 16 B 对齐 `#GP` 再翻译；单 4 KiB 原子翻译一次原地执行原生 LSE/LL-SC 或 16 B 内宽原子；跨 4 KiB 原子经 `ExitKind::AtomicBegin` 持 `atomic_sync::exclusive()` 分半提交。Soft-MMU 下 `DC CVAU`/`CVAC` 走 `CacheRead`，`DC CIVAC` 走 `CacheWrite`，`DC ZVA` 走 `Write`，`IC IVAU` 直接记录逻辑 `guest_ea`（不从 `alias_va - x27` 反推） |

### 专用 `BRK` 陷阱、无反表恢复与 `SHC3`/Guest 约定

| 陷阱 / 场景 | 编码与处理契约 |
|---|---|
| `BRK #0x7000..#0x7005` | 依次对应 `SlowRead`、`SlowWrite`（含 `DC ZVA`）、`OobRead`、`OobWrite`、`CacheRead`（`IC IVAU`/`DC CVAU`/`DC CVAC`）、`CacheWrite`（`DC CIVAC`），附带 `StatePoint { memory: true }` 与 `x16 = guest_ea`。`signal/recovery.rs` 仅在 `signal == SIGTRAP && point.memory == true` 时解码为 `NativeOutcome::SoftMmuTrap` 回 Rust 懒建槽、补权或合成精确中止，不与 guest `BRK` 混淆 |
| `BRK #0x7007`（跨页跳板异步中止） | `shim_soft_mmu_trampoline` 还原全部 guest 寄存器与 `NZCV` 后进入 `shim_soft_mmu_window` 检查待处理通知；命中时跳往 `shim_soft_mmu_abort` 将最终续点（`.Lret + 0` 或 `.Lret + 4`）置入 `x16` 并执行 `BRK #0x7007`，信号处理器按 `active.owner(native.gpr[16])` 精确恢复 |
| `AliasPool` 无反表恢复（`AliasRetry` / `AliasBusRetry`） | 因 `AliasKey` 按物理底层多对一去重，系统不维护 `alias_va -> guest_va` 反表。故障落在 `AliasPool` 区间时：`SIGSEGV`（并发淘汰/隔离队列竞态）不交 Sentry，返回 `NativeOutcome::AliasRetry` 回恢复后的 `Frame.pc` 重查 PTE；`SIGBUS`（截断文件 EOF）返回 `NativeOutcome::AliasBusRetry` 经 `SingleStepScratch` 重演并以 `Frame.soft_mmu_ea` 交付比特精确 `si_addr` |
| `ESR.CM` 区分缓存维护与写监视 | ARMv8 对全部缓存维护中止（含只读 `IC IVAU`/`DC CVAU`）均同时置位 `ESR.CM`（bit 8）与 `ESR.WnR`（bit 6）：`code_write()` 强制校验 `ESR.CM == 0` 防误判代码写监视；监视页上的 `DC CIVAC` 经可写别名执行 `shim_dc_civac` 而不解除监视 |
| `SHC3` 持久缓存豁免 | 含局部 Soft-MMU 的去优化产物（`Artifact::has_soft_mmu` 或命中 `deopt_pcs`）不查也不写 `SHC3`；未去优化的 `Direct` 产物正常复用，并在 `CachedPackage` 中保留 `has_a64_exclusive` 标志 |
| Guest 侧 16 KiB 对齐约定 | `/dev/xta64` 的 `ExecutionBridgeCache` 强制按 `EXECUTION_BRIDGE_CACHE_ALIGN = 16 KiB` 对齐并独占所在页；`guest/xta64/wine` 辅助读写与桩代码页（`alloc_rw_page`、`alloc_rx_stub_page`）统一按 16 KiB 提交，确保热结构与跳转桩始终落入 `Uniform` 直映 |

---

## 能力边界与限制

- **宿主页尺寸范围**：仅支持 `4 KiB` 与 `16 KiB` 宿主页内核；64 KiB 等其他宿主页在 `asl.New` 与 Executor 启动阶段直接拒绝。
- **独占监视器跨冷边界**：即使经过整区去优化，跨 `BR`/`BL`/`RET` 冷边界保持硬件独占监视器进展仍不受支持。
- **跨进程跨 4 KiB/16 B 原子**：经 `atomic_sync::exclusive()` 串行化的跨页原子仅覆盖同进程内由 `shim` 登记的执行线程，不覆盖跨进程共享内存的跨页未对齐原子写。
- **封装期对齐**：APK 原生库 `zipalign -P 16 4`、16 KiB 块 EROFS 镜像与 ELF `PT_LOAD` 16 KiB 对齐属于构建与资产分发层，详见[构建指南](../../development/building.md)与[运行期资产与 rootfs](../kernel/assets-and-rootfs.md)。
