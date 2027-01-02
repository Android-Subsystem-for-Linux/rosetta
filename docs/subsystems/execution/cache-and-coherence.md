# 取码、持久缓存、跳转表与代码一致性

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [Hosted 执行](hosted.md) · [代码生成](codegen.md) · [双宿主页虚拟化](subpage-virtualization.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/src/runtime/cache/` · `runtime/executor/rust/src/runtime/arena/` · `runtime/executor/rust/src/runtime/native/` · `runtime/executor/rust/src/source.rs` · `bindings/zstd/`

动态二进制翻译既要跑得快（避免反复重新翻译同一段代码），又要保正确（一旦原代码被 `mmap` 换页或自修改，绝不能继续跑旧机器码）。`shim` 采用三层代码复用与一致性架构来兼顾这两点：
1. **L1 Arena（进程内 64 MiB 代码区）**：存放当前正在执行的原生机器码；
2. **L2 `SHC3` 持久缓存（跨进程共享 mmap 文件）**：把编译好的代码块落盘，让下次冷启动免去重复编译；
3. **两级跳转表（每种 ISA 独立一张）**：在已编译产物之间直接做原生跳转，不退回 Rust。

产物经过校验并写入跳转表（即**准入**）后，就会一直走原生分派直跑，直到[失效事件](#源码一致性)撤销它的入口。写入 L2 磁盘时，产物会裁掉来源字节和展开后的恢复表，变成紧凑的 `CachedPackage`；命中时校验、解压并原地重定位，直接发布为精简的 L1 `Executable`，只有真发生冷故障或中断时，才在普通栈上按需解码恢复表。

```mermaid
flowchart TB
    PC["guest PC 与 ISA"] --> J{"已有准入入口？"}
    J -->|"是"| Run["直接执行原生产物"]
    J -->|"否"| Pre["栈上读 16 B 前缀 · 无锁探测共享 mmap"]
    Pre -->|"快速命中"| V["核对 128 位精确键 · 解压重定位直通 L1 并准入"]
    Pre -->|"未命中"| Read["读取完整来源页并扫描 Block"]
    Read --> E{"已有可复用产物？"}
    E -->|"进程内命中"| V
    E -->|"共享 mmap 命中"| P["释锁后解压 · 5 项校验 · 零解码直通 L1"]
    E -->|"未命中"| B["编译 + 编码恢复表并发布"]
    P --> V
    B --> V
    V --> Run
    B -.-> Q["后台线程批量拉取 · 锁外 Zstd 与字典压缩"]
    Q -->|"校验 inode 后目录 flock 批量追加并原子发布槽位"| R["code_cache/shim 共享 mmap 当前代"]
```

---

## 取码、L1 Arena 与 L2 持久缓存

当某段 guest 代码还没有可执行的产物时，执行线程会先走冷取码：先检查目标地址是否拥有逻辑 `EXEC`（可执行）权限，再通过同 PID `process_vm_readv` 读取当前 guest 映射的有界指令字节，同时保留私有 CoW 与文件末尾（EOF）尾页语义（16 KiB 宿主的 4 KiB 切块、EOF 截断与已驱逐只读/共享别名槽的 `pread` 回退见[Layer 2: Executor 子页内存与别名池](subpage-virtualization.md#layer-2-executor-子页内存与别名池)）。如果入口首个字真实不可读，就由同一个执行线程跑一遍引擎预编译的 `LDR W0, [X0]` 探针（16 KiB 宿主按 `SoftMmuMode::SingleStep` 编译），以真实 `SIGSEGV`/`SIGBUS` 作为取指故障证据；如果根本无映射或缺少 `EXEC` 权限，则直接产生软件取指异常（虚拟 IABT）。

汇编叶函数 `runtime/executor/rust/src/runtime/asm/source.S` 登记了两类同步故障修正点，防止取码探针自身崩溃：
- **不可读返回修正（5 处）**：`shim_source_load{16,8,4,1}` 与 `shim_source_probe4` 遇到 `SEGV`/`BUS` 时重定向到 `shim_source_unreadable` 并返回 `-1`。
- **精确故障地址修正（`CopyFault`）**：`shim_source_copy`、`shim_guest_write` 与单拷贝原子加载 `shim_source_load_u32_acquire` 在故障时返回 `siginfo` 里的精确故障地址。

| 策略 | 内容 |
|---|---|
| 区域来源 | 冷入口会读取所在完整页，让入口之前的同页循环也能一并纳入；独占区域则沿可达 PC 扩取所需页。区域跨度上限为 16 KiB（见[代码区域](codegen.md#控制流与代码区域)），发布的 `Source` 只记录实际译码的字节段 |
| 复用键与准入 | `Code.entries` 以 `(入口 PC, ISA)` 为键，A64、x64 与 x86 产物各自独立索引并持有所有权；未准入产物逐段检查 `READ`/`EXEC` 权限与精确字节一致后，才写入跳转表 |
| 缺边 | 独占活动路径允许先发布已知子图并登记待补缺边（`deferred` 边，区别于 x86/x64 延迟标志），等缺边变得可读后再撤销重建；普通区域不登记缺边 |
| L1 Arena 满额回收 | 每个实例分配一块 64 MiB 稀疏双映射代码区（刚好落在 ARM64 `B` 指令 ±128 MiB 跳程内，未触碰的页不占物理内存）并顺序追加发布。写满时取得写许可、等执行线程全部安全退出并按 `arena_epoch` 合并同代回收请求，清空索引与目录后把分配指针退回到取码探针之后 |
| 物理页归还与闲置回收 | 满额回收或整窗 `munmap` 时，对未用代码页调用 `fallocate(FALLOC_FL_PUNCH_HOLE \| FALLOC_FL_KEEP_SIZE)` 打洞归还物理页，对未用 owner 与 4 KiB 页 rank 目录调用 `MADV_DONTNEED`，并唤醒执行线程清空冷恢复 LRU 与执行 `mi_collect(true)`。`deopt_pcs` 与 `tso_unaligned_pcs` 在满额 `flush` 期间保留；整窗 `munmap` 会解除全部跳转表叶并清理改写页、`deopt_pcs` 与 `tso_unaligned_pcs`（16 KiB 平坦 PTE 归还与 `AliasPool` 重置见[双宿主页虚拟化](subpage-virtualization.md#layer-2-executor-子页内存与别名池)） |

### 持久缓存的文件

L2 持久缓存位于 `{dataDir}/code_cache/shim/{group}/`（存储归属见[应用数据目录与存储布局](../../architecture/storage-layout.md)），由 Rust 侧直接读写，同一 App 内所有 `executor` 进程共享。每个 `group` 目录采用 **`SHC3` 两代共享 `MAP_SHARED` 布局**——开放寻址索引表配合只追加数据文件，跨进程读者可以无锁直接查表，避免每个进程各自维护一份私有键表。

```mermaid
flowchart TB
    X["executor A（只读 MAP_SHARED）"] -->|"跨进程无锁开放寻址查表 · 零拷贝切片"| M
    X --> I1
    X --> I2
    Y["executor B（后台缓存线程）"] -->|"持目录 flock 追加 .data 并原子写 .table / .meta"| M
    Y --> I2
    subgraph Dir["code_cache/shim/{group}/（两代共享 mmap SHC3）"]
        L["lock：写者排他 flock"]
        M["meta：4 KiB 原子代际头（SHC3META / current_gen）"]
        I1["N-1.table 与 N-1.data：上一代（命中时前移）"]
        I2["N.table 与 N.data：当前追加代"]
    end
```

| 文件 | 布局与职责 |
|---|---|
| `lock` | 写者排他目录 `flock` 文件；如果写者进程崩溃，内核会自动释锁 |
| `meta` | 4 KiB 原子代际头，仅存 `magic`（`"SHC3META"`）与 `current_gen`（上一代固定为 `current_gen - 1`） |
| `{gen}.table` | 64 B `TableHeader`（单调 `data_tail`、`count`、`slot_mask`）加上 524,288 个 32 B 开放寻址槽（含 `key_lo` Release/Acquire 发布锚点、`key_hi`、`fast_key`、`loc`） |
| `{gen}.data` | 8 B 对齐的 24 B `SHC3` 包头（单包上限 1 MiB）加上 `CachedPackage` 信封（16 B `xxh3_128` + 1 B `codec`）。`codec = 1` 采用 4 B `raw_len` 加无魔数 Zstd L3 静态 64 KiB 字典帧；载荷小于 128 B 或压缩后未缩小时退回 `codec = 0` 原样存储 |

**`SHC3` 运行、轮换与豁免契约**：

| 环节 | 做法与不变量 |
|---|---|
| 预扫描快路径 | `Cache::start` 同步 `MAP_SHARED` 映射活跃两代文件，不阻塞 `attach`。冷入口会先跳过可折叠前缀（A64 `ADRP x16`、x64 `INT3`/`JMP/CALL [m64]`/`ENDBR64`、x86 `JMP/CALL [m32]`/`ENDBR32`），在栈上读 16 B 前缀算出 `fast_key` 并无锁探测 `.table`；仅短持 `reader` `RwLock` 拷出匹配块便释锁，避免与 `AddressSpace` 锁反序。核对 128 位精确键命中后，直接跳过整页取码与反汇编，经 5 项校验并原地重定位直通 L1；未命中或含 `deferred` 边则退回完整 `Block::scan` |
| 后台写盘与短块阈值 | 至少包含 3 条 guest 指令（`MIN_INSTRUCTIONS = 3`）的产物才会通过容量 256 的有界非阻塞队列交给后台线程；后台线程每次批量拉取最多 32 条在锁外压缩，再拿一次目录 `flock` 追加 `.data`，按顺序 Release 发布 `data_tail` 与槽位 `key_lo` |
| 预算、轮换与崩溃恢复 | 总预算 256 MiB / 524,288 包，两代各占一半（每代 128 MiB / 262,144 包，装载率 ≤ 50%）。单桶 64 次线性探测满（`BucketFull`）只跳过本次写入；只有本代字节数或包数达上限（`GenerationFull`）时才开新一代并推进 `meta.current_gen`。读者看到 `current_gen != mapped_gen` 时惰性重映射，连续 64 次冷未命中后会 `stat` `meta` 的 inode 以感知目录被外部清空；上一代命中的包会零解压直接前移到当前代。每代独立核对 `data_tail <= file_len`，杜绝轮换 ABA 与 `SIGBUS`；写者持锁检查 `lock`/`meta` 的 `(st_dev, st_ino)` 且 `nlink > 0`，目录若被平台清理会自动重建 |
| 多 `Target` 缓存池（`CachePool`） | `runtime/executor/rust/src/runtime/cache/pool.rs` 通过进程内共享的 `Arc<CachePool>` 按完整 `Target` 隔离 `SHC3` 实例：命中 attach 时的 `base_target` 零锁直达 `base_cache`，其余 `Target` 在锁外按需懒打开（单进程保活上限 `MAX_ACTIVE_TARGETS = 4`，含 `base_target`；绝不在持锁期间析构或 join 后台线程）。Linux 与 Wine 各自的配置（包括不同浮点、TSO 档位与 CPU 特性门控）均可独立命中 L2 `SHC3` |
| 兼容身份与重定位 | 编译器指纹（含离线训练字典 `//runtime/executor/rust:shim_cache_dict`）与完整 `Target`（含 `A64Features`、`x64_fast_nan`、`x64_fast_round`、`x64_tso` 与 `x64_cpu_features`）共同决定 `{group}` 目录。流式 `Cache::key` 覆盖 `isa`、`entry & 0xfff`、各段相对偏移与字节以及 `deferred` 相对偏移；4 KiB 对齐跨页重定位会平移入口、原子续点、常数出口槽与指令相对数据，位置无关恢复表无需重定位，但普通绝对数据地址仍要求精确 PC。`CachedPackage` 会保留 `has_a64_exclusive` 标志 |
| 缓存豁免 | JIT 改写页、执行映像入口、含 `Source.reads()` 折叠数据的产物、短于 `MIN_INSTRUCTIONS = 3` 的块、含局部 Soft-MMU（`deopt_pcs`）或非对齐 TSO 去优化（`tso_unaligned_pcs`）的产物，以及超出 `MAX_ACTIVE_TARGETS = 4` 上限的配置，均既不查也不写持久缓存；含 `deopt_pcs` 或 `tso_unaligned_pcs` 的 4 KiB 页同时绕过预扫描快速探测。缓存目录不可用时只记一条日志，继续本地编译 |

冷启收益见[桌面与长稳实测](../../results/desktop.md)与[普通程序指令执行成本](../../results/shim.md)。

---

## 原生分派、跳转表与发布同步

单个编译产物跑完后需要跳到下一个产物。如果每次跳转都退回 Rust 查表，性能会急剧下降。因此 `shim` 按「原地常数 `B` 槽 → 每线程快速查找缓存 → 每 ISA 独立两级跳转表」三级路径完成原生衔接：

```mermaid
flowchart TB
    E["产物出口：恢复规范寄存器 · 目标在寄存器或为常数"] --> C{"是编译期常数目标？"}
    C -->|"是"| S{"出口 B 槽已改写为目标入口？"}
    C -->|"否"| L{"命中每线程查找缓存？"}
    L -->|"是"| A["B / BR 直跳目标产物入口"]
    L -->|"否"| T{"Frame.tables 根与叶存在？"}
    T -->|"否"| R["写 Frame.pc 与出口类型并离场回 Rust"]
    T -->|"是"| H{"叶表项入口非 0？"}
    H -->|"否"| R
    S -->|"否（指向离场桩）"| R
    S -->|"是"| A
    H -->|"是"| W["写回本线程查找缓存"]
    W --> A
```

三种 ISA（A64、x64、x86）各维护一张独立的两级**跳转表**，保证相同 guest 地址在不同模式下绝不会串跳：根表按 guest PC 的 bit 20–38 索引叶表，最多覆盖 512 GiB 地址窗口（超出时 `attach` 返回 `ENOMEM`）；A64 叶表按 bit 2–19 索引（每叶 2 MiB），x64 与 x86 叶表按 bit 0–19 索引（每叶 8 MiB）。根表和叶表都是匿名私有映射，只有实际写入过的页占物理内存，`Code.entries` 是产物的唯一强所有者。

| 环节 | 做法与成本 |
|---|---|
| 常数出口槽 | 编译期已知的常数目标在原地发射一条 4 B `B` 指令（x86/x64 参与硬件 RSB 的直接 `CALL` 发射 4 B `BL` 指令），未准入前指向产物末尾的共用离场桩（Arena 上限 128 MiB 完整落在 `B`/`BL` 的 ±128 MiB 跳程内）。准入与撤下按 ARMv8 B2.2.5 规则用 `AtomicU32(Release)` 原地改写并合并缓存屏障；跨 ISA 折叠 A64 入口则保留 8 B 数据槽。非 DIT 模式下 `EXECUTION_RETURN` 直接准入为 `shim_interwork_bridge_return` |
| x86/x64 硬件 RSB 返回栈 | 每线程在 `LookupCache` 内维护 64 B 对齐的 32 项环槽（512 B，空槽标签 `1 << 63`）。x86/x64 直接 `CALL`（`BL`）与间接 `CALL`（`BLR x17`，含冷查表命中跳回内联 `BLR`）在压栈后写入 `(next_pc, &ret_pad)`；`RET` 先比对栈顶（x64 同步校验 `< 2^GUEST_BITS` 防止非规范地址误配），命中则弹栈并执行 ARM64 `RET` 利用硬件 RSB 零失误预测落入 `.Lret_pad`（受跟踪的 `B` 出口槽），失配落回 `LookupCache`。`call $+5` 跳过压栈；原生退回 Rust 或任意 x86/x64 `LookupCache::forget`/`invalidate`/`clear` 时清空全部活跃线程环槽 |
| 动态查找缓存 | 动态间接目标先查每线程每 ISA 的 16,384 项直接映射 `LookupCache`（每项 16 B：取反 guest PC + 原生入口，256 KiB 对齐；A64 仅 7 条指令，x64/x86 仅 6 条且含单条 `BFI`）；未命中再查两级跳转表并通过 `DMB` 写回（只有所属线程会写，其他线程只负责清 PC） |
| bridge 返回缓存 | [bridge 直接调用](x64-compat.md#bridge-直接调用)的返回路径另配每线程 64 B 对齐的 16 项 L1D 返回缓存（256 B，以 `0` 为空哨兵），在 `LookupCache::forget(Isa::X64, pc)`、`invalidate` 与 `clear` 时同步失效 |
| 准入与重入快路 | 扫描、L2 查询、编译与恢复表编码全部在 `Code` 锁外完成；`Code` 锁内只重新校验 `Code.revision` 并写入代码区与跳转表，新建叶表清零后 Release 发布。跳转表项非空时，Rust 入场直接通过代码区登记表复用产物，免拿 AS 锁和 Code 锁 |
| 撤销与回收 | 先 CAS 清零跳转表项，再批量把指向它的 `B`/`BL` 槽改回离场桩（数据槽写 0）并合并缓存屏障；全屏障之后清除各线程查找缓存、x64 返回缓存与 x86/x64 硬件 RSB 返回栈，将产物移入 `retired` 列表，等执行线程排空后再释放。满额回收用 `MADV_DONTNEED` 清叶表，整窗 `munmap` 清根表并解除全部叶映射 |
| 宿主 PC 定位 | 代码区登记表按起始地址升序存放产物，配每 4 KiB 逻辑页 16 B 的 rank 目录（前序起点计数 + 64 槽位图），可在常数时间内由宿主 PC 反查到所属产物，供信号恢复与 x86/x64 原子续点使用 |

每次发布机器码（`asm::publish`）都会按序执行 `DC CVAU(write_va) → DSB ISH → IC IVAU(execute_va) → DSB ISH + ISB` 并推进 `Mapping.code_epoch`。回收复用代码区前同样先等执行线程安全退出并推进 `code_epoch`；执行线程只有在 `shim_enter` 看到 `code_epoch != seen_code_epoch` 时才执行 `ISB`，稳态复用期间零流水线冲刷。

---

## 源码一致性

为了不在每次执行前重读客体内存，源码一致性完全由**失效事件**驱动——热路径全速直跑，只有在代码或关联数据发生变化时，才遍历 `Code.admitted` 已准入清单撤下受影响的产物，不会扫描全目录。

| 失效事件 | 处理 |
|---|---|
| guest `IC IVAU` + `DSB` | `IC IVAU` 执行真实指令并把行地址暂存到 `Frame`（满 16 项时先回 Rust 交付重试）；`DSB` 发现暂存非空时回 Rust 合并交付，按行地址与映射的 dev/ino/偏移查找本地址空间内的别名，推进 `revision` 并撤下字节确实发生变化的产物（不暂停其他线程）。`ISB` 原样执行，`CTR_EL0` 读取清除 `DIC` 位 |
| x86 / x64 写监视页与折叠数据页 | 见下方[x86 与 x64 自修改代码](#x86-与-x64-自修改代码)与[折叠的 guest 数据](#折叠的-guest-数据) |
| 改变已有代码的 `mmap`/`mprotect`/`munmap` | 按[映射编辑顺序](hosted.md#暂停入场与关闭)暂停并等执行线程安全退出，撤下相交产物的准入；仅授予 `EXEC` 或仅修改数据页（且未触发预暂停）不暂停线程 |
| Sentry 代写 guest 缓冲 | 对 `read`/`pread64`/`getdents64`/`getrandom`/`recvfrom` 及向量读系统调用，按 Context ID 在无锁槽 `[AtomicU64; 2]` 里记录写入区间。Context 回到执行线程时，只撤下相交监视页的准入，对折叠读取者则只在字节确有变化时才撤下，常规栈/堆读零误扫 |
| `native_code_bitmap` 查验与更新 | `State::entry`、`Code::runnable`、`single_step` 与 `fold_x64_jump` 均拒绝把位图对应位为 1 的页内 x64 PC 编译、校验或穿透折叠为 x64 产物（`State::entry` 返回 `ExecutionNativeTarget`，`single_step` 在页界截断）；更新 `native_code_bitmap` 时 `Code::select_x64` 会撤下全部旧 x86/x64 产物 |
| 外部共享映射直接写入 | 其他进程绕过上述事件直接改写代码页或截短越过 EOF 时，仍会执行旧翻译结果，与 Box64 及 A64 无硬件指令缓存一致性的语义一致 |

### x86 与 x64 自修改代码

ARM64 程序修改自身指令后必须显式执行 `IC IVAU`，而 x86/x64 架构允许程序直接往代码页里写新字节就能立即生效（自修改代码，SMC）。为此，`shim` 通过 `Isa::watches_code_writes` 对 32 位 `Isa::X86` 与 64 位 `Isa::X64` 同步启用页写保护来捕获代码写入：

- **监视与写故障截获**：包含 x86/x64 产物来源的可写可执行页会被去掉宿主写权限（准入前先去掉写权限再核对字节，映射编辑后再重新去写）。一旦执行线程的数据中止（写权限故障 `DFSC 0b0011xx` 且 `ESR.CM == 0`）落在这类监视页上，`shim` 会直接截获而不交给 Sentry：先恢复写权限、撤下该页的所有产物准入、推进 `revision`，再重试刚才那条 store 指令。16 KiB 宿主上的 4 KiB 粒度 M1 监视融合、`ESR.CM` 区分及混合页去优化（`DEOPT_THRESHOLD = 24`）统一见[双宿主页虚拟化](subpage-virtualization.md#layer-2-executor-子页内存与别名池)。
- **单指令重试**：如果当前入口正好落在刚被写过的页上，或者目录产物依赖该页，引擎就只按最新字节翻译这一条指令并执行一次（不进目录、不入持久缓存）；执行下一条时查表未命中再退回 Rust 按新字节重编，让同一个代码块内的自修改立即可见。由于 `shim` 不带解释器，如果程序高频反复改写当前正在执行的页，每轮会付出一次写故障、两次 `mprotect` 和一次编译的代价。

### 折叠的 guest 数据

动态库调用常常经过固定的 PLT/GOT 跳转桩，每次都去内存读同一个极少变化的函数指针既浪费周期又阻断直跳。对于入口形态固定的短产物，编译器会在编译期把目标数据直接读出来折叠成常数（记录在 `Source.Reads` 中）：

| 折叠入口 | 读取内容与穿透规则 |
|---|---|
| x64 PLT / GOT（8 B） | 单指令 `JMP/CALL [m64]` 与 CET `.plt.sec` 两指令 `ENDBR64 + JMP/CALL [m64]`。若 `JMP [got]` 的目标落在可执行页、未落在 `native_code_bitmap` 置位页且首字节为 `0xcc`，编译器会继续监视该字节并探测 `bridge_cache`；命中时穿透发射 `INTERWORK_BRIDGE_DIRECT` 与跨 ISA A64 出口槽；`CALL [got]` 需要保留压栈语义，不做穿透 |
| x86 PLT / GOT（4 B） | 单指令 `JMP/CALL [m32]` 与 CET 两指令 `ENDBR32 + JMP/CALL [m32]` |
| x64 单字节 `INT3` | 按 bridge 探测顺序读取直接调用缓存槽（即使未命中也记录探测过的槽位），命中时附带跨 ISA A64 出口槽 |
| A64 四指令 PLT 桩 | `ADRP x16; LDR x17, [x16, #o]; ADD x16, x16, #o; BR x17` 读取的 8 B GOT 项 |

**一致性与预算**：折叠非协议可写页时，先去掉它的宿主写权限（顺便借 `mprotect` 的 TLB 同步保证旧写入全部可见）再读取数据；对于非协议只读页（如 Full-RELRO `.got.plt`），则直接登记进 `AddressSpace.folded_readonly` 而不调 `mprotect`，保留客体写入时触发 `SIGSEGV` 的原始语义，仅在映射编辑时暂停撤下读取者。可写数据页一旦被写入，就通过 `Code.readers` 撤下对应读取者并重试 store；单页写故障累计达到 64 次后停止折叠（该映射被移除后计数重置）。所有包含折叠数据的产物都不进入 L2 持久缓存；实测收益见[普通程序指令执行成本](../../results/shim.md)。
