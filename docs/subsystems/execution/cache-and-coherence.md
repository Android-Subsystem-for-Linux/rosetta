# 取码、持久缓存、跳转表与代码一致性

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [Hosted 执行](hosted.md) · [代码生成](codegen.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/` · `bindings/zstd/`

shim 采用三层代码复用与一致性架构：进程内 L1 Arena 承载正在执行的机器码，跨进程共享的 L2 `SHC3` 持久缓存免去冷启重复编译，每 ISA 独立两级跳转表则在产物间完成原生衔接。已准入产物通过跳转表直接分派，直到[失效事件](#源码一致性)撤销其入口；L2 落盘时裁剪为不含源码与展开恢复表的紧凑 `CachedPackage`，命中时校验、解压并原地重定位后直通发布为精简 L1 `Executable`，冷故障或中断时才在普通栈按需解码恢复表。

```mermaid
flowchart TB
    PC["guest PC 与 ISA"] --> J{"已有准入入口？"}
    J -->|是| Run["执行产物"]
    J -->|否| Pre["栈上读 16 B 前缀 · 预扫描无锁查共享 mmap"]
    Pre -->|快速命中| V["核对 128 位精确键 · 解压直通 L1 并准入"]
    Pre -->|未命中| Read["读取完整来源页并扫描 Block"]
    Read --> E{"已有可复用产物？"}
    E -->|进程内命中| V
    E -->|共享 mmap 命中| P["释锁后解压 · 5 项校验 · 零解码直通 L1"]
    E -->|未命中| B["编译 + 编码恢复表并发布"]
    P --> V
    B --> V
    V --> Run
    B -.-> Q["后台线程批量拉取 · 锁外 Zstd+字典压缩"]
    Q -->|"校验 inode 后目录 flock 批量追加并原子发布槽位"| R["code_cache/shim 共享 mmap 当前代"]
```

---

## 取码、L1 Arena 与 L2 持久缓存

冷取码先核对逻辑 `EXEC` 权限，再用同 PID `process_vm_readv`（16 KiB 宿主按 4 KiB 子页切块并遵守 4 KiB EOF 边界，对已驱逐的只读/共享别名槽直接回退 `pread`）读取当前 guest 投影的有界字节，保留私有 COW 与 EOF 尾页。首个字真实不可读时，由同一执行线程运行引擎预编译的 `LDR W0, [X0]` 探针（16 KiB 宿主以 `SoftMmuMode::SingleStep` 编译），以真实 `SIGSEGV`/`SIGBUS` 作为取指故障证据；无映射或无 `EXEC` 权限产生软件取指异常（虚拟 IABT）。

汇编叶函数 `runtime/executor/rust/src/runtime/asm/source.S` 登记两类同步故障修正点：

- **不可读返回修正（5 处）**：`shim_source_load{16,8,4,1}` 与 `shim_source_probe4` 遇 `SEGV`/`BUS` 时重定向至 `shim_source_unreadable` 返回 `-1`。
- **精确故障地址修正（`CopyFault`）**：`shim_source_copy`、`shim_guest_write` 与单拷贝原子加载 `shim_source_load_u32_acquire` 在循环或加载点故障时返回 `siginfo` 中的精确故障地址。

| 策略 | 内容 |
|---|---|
| 区域来源 | 冷入口读取所在完整页，使入口前的同页循环也可纳入；独占区域按可达 PC 扩取所需页。跨度上限见[代码区域](codegen.md#控制流与代码区域)，发布的 `Source` 只包含实际译码字节段 |
| 复用键与准入 | `Code.entries` 以 `(入口 PC, ISA)` 为键，A64、x64 与 x86 产物各自独立索引并持有所有权；未准入产物逐段核对 `READ`/`EXEC` 与精确字节后再写入跳转表 |
| 缺边 | 独占活动路径可先发布已知子图并登记待补缺边（`deferred` 边，异于 x86/x64 延迟标志），缺边可读时撤销重建；普通区域不登记缺边 |
| L1 Arena 满额回收 | 每实例分配 24 MiB 双映射代码区追加发布。满额时取得写许可、排空执行线程并按 `arena_epoch` 合并同代请求，清空索引与目录后退回分配点至取码探针之后 |
| 物理页归还与闲置回收 | 满额或整窗 `munmap` 回收时对未用代码页执行 `fallocate(FALLOC_FL_PUNCH_HOLE \| FALLOC_FL_KEEP_SIZE)`，对未用 owner 与 4 KiB 页 rank 目录执行 `MADV_DONTNEED`，并唤醒执行线程清空冷恢复 LRU 与执行 `mi_collect(true)`；整窗 `munmap` 另解除全部历史跳转表叶、清除改写页与 `deopt_pcs` 历史，并在 16 KiB 宿主对 624 MiB 平坦 PTE 表执行 `MADV_DONTNEED`（纯 Uniform 跳过）并单次重置 `AliasPool` |

### 持久缓存的文件

持久缓存位于 `<dataDir>/code_cache/shim/<group>/`，由 Rust 直接读写，同一 App 内所有 executor 共享。每个 group 目录采用 `SHC3` 两代共享 `MAP_SHARED` 开放寻址索引加只追加数据文件，跨进程读者无锁直查，避免每进程维护数十 MiB 私有键表。

```mermaid
flowchart TB
    X["executor A：只读 MAP_SHARED"] -->|"跨进程无锁开放寻址查表 · 零拷贝切片"| M & I1 & I2
    Y["executor B：后台缓存线程"] -->|"持目录 flock 追加 .data 并原子写 .table/.meta"| M & I2
    subgraph Dir["code_cache/shim/&lt;group&gt;/（两代共享 mmap SHC3）"]
        L["lock：写者排他 flock"]
        M["meta：4 KiB 原子代际头（magic / current_gen）"]
        I1["N-1.table / N-1.data<br/>上一代（命中时前移）"]
        I2["N.table / N.data<br/>当前追加代"]
    end
```

| 文件 | 布局与职责 |
|---|---|
| `lock` | 写者排他目录 `flock` 文件；进程崩溃由内核自动释锁 |
| `meta` | 4 KiB 原子代际头，仅存 `magic`（`"SHC3META"`）与 `current_gen`（上一代固定为 `current_gen - 1`） |
| `<代>.table` | 64 B `TableHeader`（单调 `data_tail`、`count`、`slot_mask`）加 524,288 项 32 B 开放寻址槽（`key_lo` Release/Acquire 锚点、`key_hi`、`fast_key`、`loc`） |
| `<代>.data` | 8 B 对齐的 24 B `SHC3` 包头（上限 1 MiB）加 `CachedPackage` 信封（16 B `xxh3_128` + 1 B `codec`）；`codec = 1` 使用 4 B `raw_len` 加无魔数 Zstd L3 静态 64 KiB 字典帧，小于 128 B 或未缩小时回退 `codec = 0` 原样存储 |

- **预扫描快路径**：`Cache::start` 同步 `MAP_SHARED` 映射活跃两代文件，耗时低于 0.1 ms，不阻塞 `attach`。冷入口跳过可折叠前缀（A64 `ADRP x16`、x64 `INT3`/`JMP/CALL [m64]`/`ENDBR64`、x86 `JMP/CALL [m32]`/`ENDBR32`）后在栈上读 16 B 前缀计算 `fast_key` 并无锁探测 `.table`。进程内仅短持 `reader` `RwLock` 拷出匹配块便释锁，避免与 `AddressSpace` 锁反序。流式核对 128 位精确键 `Cache::key` 命中即跳过整页取码与反汇编，经 5 项校验并原地重定位直通 L1；未命中或含 `deferred` 边回退完整 `Block::scan`。
- **后台写盘与短块阈值**：至少 3 条 guest 指令（`MIN_INSTRUCTIONS = 3`）的产物经容量 256 的有界非阻塞队列交由后台线程，每次批量拉取至多 32 条在锁外压缩，再单次目录 `flock` 追加 `.data` 并按序 Release 发布 `data_tail` 与槽位 `key_lo`。
- **淘汰、轮换与崩溃恢复**：总预算 256 MiB / 524,288 包，每代占一半（128 MiB / 262,144 包，装载率 ≤ 50%）。单桶 64 次线性探测满（`BucketFull`）时跳过本次写入，不触发轮换；仅当本代字节数或包数达到上限（`GenerationFull`）时才开新一代并推进 `meta.current_gen`。读者按 `current_gen != mapped_gen` 惰性重映射，连续 64 次冷未命中后 `stat` `meta` inode 感知外部清空；上一代命中包按原始磁盘压缩字节零解压前移至当前代。每代独立校验 `data_tail <= file_len` 杜绝轮换 ABA 与 `SIGBUS`；写者持锁后核对 `lock`/`meta` 的 `(st_dev, st_ino)` 与 `nlink > 0`，目录被平台清理时自动重建。
- **兼容身份、重定位与豁免**：编译器指纹（含离线训练字典 `//runtime/executor/rust:shim_cache_dict`）与完整 `Target` 共同决定 group。流式 `Cache::key` 覆盖 `isa`、`entry & 0xfff`、各段相对 `entry` 偏移与字节及 `deferred` 相对偏移；4096 B 对齐跨页重定位平移入口、原子续点、常数出口槽与指令相对数据，位置无关恢复表无需重定位，普通绝对数据地址仍要求精确 PC。`CachedPackage` / `MaterializedPackage` 同步保留 `has_a64_exclusive` 标志（零解码物化至 L1 后仍可在 16 KiB 混合页故障时立即触发整区去优化）。JIT 改写页、执行映像入口、含 `Source.reads()` 折叠数据的产物、非默认浮点选项（`FASTNAN`/`FASTROUND`）以及含局部 Soft-MMU 的去优化产物（`Artifact::has_soft_mmu` 或 `deopt_pcs` 命中）均不查也不写持久缓存；目录不可用时记一条告警并继续本地编译。

实测冷启收益见[图形与桌面性能](../../results/graphics-and-desktop.md)与[执行端实测](../../results/shim.md)。

---

## 原生分派、跳转表与发布同步

```mermaid
flowchart TB
    E["产物出口：恢复规范 bank<br/>目标在寄存器或为常数"] --> C{"编译期常数目标？"}
    C -->|"是"| S{"出口 B 槽已改写目标入口？"}
    C -->|"否"| L{"命中每线程查找缓存？"}
    L -->|"是"| A["B / BR 直跳目标产物入口"]
    L -->|"否"| T{"Frame.tables 根与叶存在？"}
    T -->|"否"| R["写 Frame.pc 与出口类型<br/>完整离场回 Rust 冷取码"]
    T -->|"是"| H{"叶表项入口非 0？"}
    H -->|"否"| R
    S -->|"否（指向离场桩）"| R
    S -->|"是"| A
    H -->|"是"| W["写回本线程查找缓存"]
    W --> A
```

三种 ISA（A64、x64、x86）各有一张独立两级**跳转表**，同址不会互跳：根按 guest PC bit 20–38 索引叶，覆盖至多 512 GiB 地址窗口（超出时 `attach` 返回 `ENOMEM`）；A64 叶按 bit 2–19 索引（2 MiB），x64 与 x86 叶均按 bit 0–19 索引（8 MiB）。根和叶均为匿名私有映射，仅写入页占物理内存，`Code.entries` 是产物唯一强所有者。

| 环节 | 做法与成本 |
|---|---|
| 常数出口槽 | 常数目标原地发射 4 B `B` 指令，未准入时指向末尾共用离场桩（Arena 上限 128 MiB 覆盖 `B` ±128 MiB）。准入与撤下按 ARMv8 B2.2.5 用 `AtomicU32(Release)` 原地改写并合并缓存屏障；跨 ISA 折叠 A64 入口保留 8 B 数据槽。非 DIT 下 `EXECUTION_RETURN` 直准入为 `shim_interwork_bridge_return` |
| 动态查找缓存 | 动态目标先查每线程每 ISA 16,384 项直接映射 `LookupCache`（每项 16 B：取反 guest PC + 入口，256 KiB 对齐；A64 7 条指令、x64/x86 6 条含单条 `BFI`），未中则查两级跳转表并经 `DMB` 写回（仅所属线程写入，其余线程只清 PC） |
| bridge 返回缓存 | [bridge 直接调用](x64-compat.md#bridge-直接调用)返回路径另配每线程 64 B 对齐的 16 项 L1D 返回缓存（256 B，以 `0` 为空哨兵），在 `LookupCache::forget(Isa::X64, pc)`、`invalidate` 与 `clear` 时同步失效 |
| 准入与重入快路 | 扫描、L2 查询、编译与恢复表编码均在 `Code` 锁外执行，`Code` 锁内仅重验 `Code.revision` 并写入代码区与跳转表；新叶清零后 Release 发布。跳转表项非空时 Rust 入场直接经代码区登记表复用，免取 AS/Code 锁 |
| 撤销与回收 | CAS 清零跳转表项并批量将指向它的 `B` 槽改回离场桩（数据槽写 0）与合并缓存屏障，全屏障后清各线程查找缓存与 x64 返回缓存对应项，产物移入 `retired` 列表并在排空执行者后释放；满额回收用 `MADV_DONTNEED` 清叶，整窗 `munmap` 清根并解除全部叶映射 |
| 宿主 PC 定位 | 代码区登记表按起点升序保存产物，并附每 4 KiB 逻辑页 16 B rank 目录（前序起点数 + 64 槽位图），支持常数时间由宿主 PC 定位产物供信号恢复与 x86/x64 原子续点使用 |

每次发布机器码（`asm::publish`）执行 `DC CVAU(write_va) → DSB ISH → IC IVAU(execute_va) → DSB ISH + ISB` 并推进 `Mapping.code_epoch`。回收复用前先排空执行者并推进 `code_epoch`，执行线程仅在 `shim_enter` 观测到 `code_epoch != seen_code_epoch` 时执行 `ISB`，稳态复用零流水线冲刷。

---

## 源码一致性

源码一致性由**失效事件**驱动，执行热路径直接分派，不重读源码字节。撤下准入只遍历 `Code.admitted` 登记的已准入产物，不扫描全目录。

| 事件 | 处理 |
|---|---|
| guest `IC IVAU` + `DSB` | `IC IVAU` 执行真实指令并将行地址暂存至 `Frame`（16 项满时先回 Rust 交付重试）；`DSB` 在暂存非空时回 Rust 合并交付，按行地址与映射 dev/ino/偏移查找本 AS 别名，推进 `revision` 并撤销字节确已变化的产物（不暂停其他线程）。`ISB` 原样执行，`CTR_EL0` 读取清除 `DIC` 位 |
| x86 / x64 写监视页与折叠数据页 | 见下方[x86 与 x64 自修改代码](#x86-与-x64-自修改代码)与[折叠的 guest 数据](#折叠的-guest-数据) |
| 改变已有代码的 `mmap`/`mprotect`/`munmap` | 按[映射编辑顺序](hosted.md#暂停入场与关闭)暂停并排空执行线程，撤下相交产物准入；仅授予 `EXEC` 或仅改数据页不暂停 |
| Sentry 代写 guest 缓冲 | 对 `read`/`pread64`/`getdents64`/`getrandom`/`recvfrom` 及向量读调用，按 Context ID 在无锁槽 `[AtomicU64; 2]` 记下写入区间。Context 回到执行线程时仅撤下相交监视页准入，折叠读取者仅在字节确有变化时撤下，常规栈/堆读零误扫 |
| `native_code_bitmap` 查验与切换 | `State::entry`、`Code::runnable`、`single_step` 与 `fold_x64_jump` 均拒绝将置位页内的 x64 PC 编译、校验或穿透折叠为 x64 产物（`State::entry` 返回 `ExecutionNativeTarget`，`single_step` 在页界截断）。更新 `native_code_bitmap` 时，`Code::select_x64` 撤销全部旧 x86/x64 产物 |
| 外部共享映射直接写入 | 其他进程绕过上述事件改写代码页或截短越过 EOF 时仍执行旧翻译，与 Box64 及 A64 无硬件一致性的语义一致 |

### x86 与 x64 自修改代码

shim 通过 `Isa::watches_code_writes` 对 32 位 `Isa::X86` 与 64 位 `Isa::X64` 同步启用页写保护检测自修改代码：

- **监视与写故障截获**：x86/x64 产物来源所在的可写可执行页去掉宿主写权限（准入前先去写再核对字节，映射编辑后重新去写）。在 16 KiB 宿主上，写监视统一通过 4 态 `reconcile_host_page` 在 4 KiB 子页粒度管理：同源 M1 页中监视代码子页保持 `PTE = 0`（主窗 `PROT_READ`），相邻未监视可写数据子页仍由 `AliasPool` 承担写操作，避免 16 KiB 假共享误触发 SMC 写故障风暴；需射杀共享别名 TLB 时经 `Entry::WatchSuspend` 在 `RunControl::suspend()` 内完成监视。执行线程数据中止（WnR 权限故障 `DFSC 0b0011xx` 且 `ESR.CM == 0`）落在监视页上时由 shim 直接截获而不交 Sentry：恢复写权限、撤下该页准入、推进 `revision` 并重试原 store。
- **16 KiB 混合页延迟去优化阈值**：非独占产物遇到混合子页故障时先经线程私有 16 KiB `SingleStepScratch` 单步执行；同一客体 PC 累计命中达到 `DEOPT_THRESHOLD = 24`（A64 独占区为 `1`）后才登记入 `Code.deopt_pcs` 并撤销重编为带块首 Fast/Slow 分流与 A64 块级 `SP` 缓存（同块 `[sp, #off]` 经 `collect_block_sp_access_pcs` 一次批量登记）的局部 Soft-MMU 产物，防止启动期偶发混合页访问污染 `libc`/`ntdll` 共享函数。
- **单指令重试**：若入口在被写页或目录产物依赖该页，只按当前字节译这一条执行一次（不进目录、不入持久缓存），下一条查表未命中回 Rust 按新字节重编，同产物自修改立即可见。shim 无解释器，频繁写入当前执行页每轮付出一次写故障、两次 `mprotect` 与一次编译。

### 折叠的 guest 数据

入口形态确定的短产物在编译期读取客体数据并折叠为常数（`Source.Reads`），覆盖四类入口：

- **x64 PLT / GOT（8 字节）**：单指令 `JMP/CALL [m64]` 与 CET `.plt.sec` 两指令 `ENDBR64 + JMP/CALL [m64]`。
- **x86 PLT / GOT（4 字节）**：单指令 `JMP/CALL [m32]` 与 CET 两指令 `ENDBR32 + JMP/CALL [m32]`。
- **x64 单字节 `INT3`**：按 bridge 探测顺序读取直接调用缓存槽（未命中亦记录探测槽）。
- **A64 四指令 PLT 桩**：`ADRP x16; LDR x17, [x16, #o]; ADD x16, x16, #o; BR x17` 的 8 字节 GOT 项。

折叠与一致性维护规则：

- **可写页与只读页**：非协议可写页先去写（借 `mprotect` TLB 同步保证旧写入可见）再读取。非协议只读页（如 Full-RELRO `.got.plt`）登记入 `AddressSpace.folded_readonly` 而不调 `mprotect`，保留客体写 `SIGSEGV` 语义，映射编辑时暂停并撤下读取者。
- **x64 PLT 穿透折叠**：x64 `JMP [got]`（含 `ENDBR64 + JMP [got]`）的目标若在可执行页、未落在 `native_code_bitmap` 置位页且首字节为 `0xcc`，则继续监视该字节并探测 `bridge_cache`。命中时穿透发射 `INTERWORK_BRIDGE_DIRECT` 与跨 ISA A64 数据出口槽；`CALL [got]` 保留压栈语义不穿透，单字节 `INT3` 命中缓存同样附带跨 ISA 出口槽。
- **写故障预算与缓存豁免**：可写数据页写入由 `Code.readers` 撤下对应读取者并重试 store；单页写故障达 64 次后停止折叠，映射移除后重置计数。所有含折叠数据的产物均不进入持久缓存。实测收益见[执行端实测](../../results/shim.md)。
