# 取码、持久缓存、跳转表与代码一致性

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [Hosted 执行](hosted.md) · [代码生成](codegen.md) · [双宿主页虚拟化](subpage-virtualization.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/src/runtime/cache/` · `runtime/executor/rust/src/runtime/arena/` · `runtime/executor/rust/src/runtime/native/` · `runtime/executor/rust/src/source.rs` · `bindings/zstd/`

`shim` 采用三层代码复用与一致性架构：进程内 64 MiB L1 Arena 承载正在执行的机器码，跨进程共享的 L2 `SHC3` 持久缓存免去冷启重复编译，每 ISA 独立两级跳转表则在产物间完成原生衔接。已准入产物通过跳转表直接分派，直到[失效事件](#源码一致性)撤销其入口；L2 落盘时裁剪为不含源码与展开恢复表的紧凑 `CachedPackage`，命中时校验、解压并原地重定位后直通发布为精简 L1 `Executable`，冷故障或中断时才在普通栈按需解码恢复表。

```mermaid
flowchart TB
    PC["guest PC 与 ISA"] --> J{"已有准入入口？"}
    J -->|"是"| Run["执行产物"]
    J -->|"否"| Pre["栈上读 16 B 前缀并无锁探测共享 mmap"]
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

冷取码先核对逻辑 `EXEC` 权限，再以同 PID `process_vm_readv` 读取当前 guest 投影的有界字节，保留私有 CoW 与 EOF 尾页（16 KiB 宿主的 4 KiB 切块、EOF 截断与已驱逐只读/共享别名槽 `pread` 回退见[Layer 2: Executor 子页内存与别名池](subpage-virtualization.md#layer-2-executor-子页内存与别名池)）。首个字真实不可读时，由同一执行线程运行引擎预编译的 `LDR W0, [X0]` 探针（16 KiB 宿主以 `SoftMmuMode::SingleStep` 编译），以真实 `SIGSEGV`/`SIGBUS` 作为取指故障证据；无映射或无 `EXEC` 权限产生软件取指异常（虚拟 IABT）。

汇编叶函数 `runtime/executor/rust/src/runtime/asm/source.S` 登记两类同步故障修正点：
- **不可读返回修正（5 处）**：`shim_source_load{16,8,4,1}` 与 `shim_source_probe4` 遇 `SEGV`/`BUS` 时重定向至 `shim_source_unreadable` 返回 `-1`。
- **精确故障地址修正（`CopyFault`）**：`shim_source_copy`、`shim_guest_write` 与单拷贝原子加载 `shim_source_load_u32_acquire` 在故障时返回 `siginfo` 中的精确故障地址。

| 策略 | 内容 |
|---|---|
| 区域来源 | 冷入口读取所在完整页，使入口前的同页循环也可纳入；独占区域按可达 PC 扩取所需页。跨度上限 16 KiB 见[代码区域](codegen.md#控制流与代码区域)，发布的 `Source` 仅含实际译码字节段 |
| 复用键与准入 | `Code.entries` 以 `(入口 PC, ISA)` 为键，A64、x64 与 x86 产物各自独立索引并持有所有权；未准入产物逐段核对 `READ`/`EXEC` 与精确字节后再写入跳转表 |
| 缺边 | 独占活动路径可先发布已知子图并登记待补缺边（`deferred` 边，异于 x86/x64 延迟标志），缺边可读时撤销重建；普通区域不登记缺边 |
| L1 Arena 满额回收 | 每实例分配 64 MiB 稀疏双映射代码区（位于 ARM64 ±128 MiB `B` 跳程内，未触碰页不占物理内存）追加发布。满额时取得写许可、排空执行线程并按 `arena_epoch` 合并同代请求，清空索引与目录后退回分配点至取码探针之后 |
| 物理页归还与闲置回收 | 满额或整窗 `munmap` 回收时对未用代码页执行 `fallocate(FALLOC_FL_PUNCH_HOLE \| FALLOC_FL_KEEP_SIZE)`，对未用 owner 与 4 KiB 页 rank 目录执行 `MADV_DONTNEED`，并唤醒执行线程清空冷恢复 LRU 与执行 `mi_collect(true)`；整窗 `munmap` 另解除全部跳转表叶并清理改写页与 `deopt_pcs`（16 KiB 平坦 PTE 归还与 `AliasPool` 重置见[双宿主页虚拟化](subpage-virtualization.md#layer-2-executor-子页内存与别名池)） |

### 持久缓存的文件

持久缓存位于 `{dataDir}/code_cache/shim/{group}/`（存储归属见[应用数据目录与存储布局](../../architecture/storage-layout.md)），由 Rust 直接读写，同一 App 内所有 executor 共享。每个 group 目录采用 `SHC3` 两代共享 `MAP_SHARED` 开放寻址索引加只追加数据文件，跨进程读者无锁直查，避免每进程维护独立私有键表。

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
| `lock` | 写者排他目录 `flock` 文件；进程崩溃由内核自动释锁 |
| `meta` | 4 KiB 原子代际头，仅存 `magic`（`"SHC3META"`）与 `current_gen`（上一代固定为 `current_gen - 1`） |
| `{gen}.table` | 64 B `TableHeader`（单调 `data_tail`、`count`、`slot_mask`）加 524,288 项 32 B 开放寻址槽（`key_lo` Release/Acquire 锚点、`key_hi`、`fast_key`、`loc`） |
| `{gen}.data` | 8 B 对齐的 24 B `SHC3` 包头（上限 1 MiB）加 `CachedPackage` 信封（16 B `xxh3_128` + 1 B `codec`）；`codec = 1` 使用 4 B `raw_len` 加无魔数 Zstd L3 静态 64 KiB 字典帧，小于 128 B 或未缩小时回退 `codec = 0` 原样存储 |

**`SHC3` 运行、轮换与豁免契约**：

| 环节 | 做法与不变量 |
|---|---|
| 预扫描快路径 | `Cache::start` 同步 `MAP_SHARED` 映射活跃两代文件，不阻塞 `attach`。冷入口跳过可折叠前缀（A64 `ADRP x16`、x64 `INT3`/`JMP/CALL [m64]`/`ENDBR64`、x86 `JMP/CALL [m32]`/`ENDBR32`）后在栈上读 16 B 前缀计算 `fast_key` 并无锁探测 `.table`；仅短持 `reader` `RwLock` 拷出匹配块便释锁，避免与 `AddressSpace` 锁反序。核对 128 位精确键命中即跳过整页取码与反汇编，经 5 项校验并原地重定位直通 L1；未命中或含 `deferred` 边回退完整 `Block::scan` |
| 后台写盘与短块阈值 | 至少 3 条 guest 指令（`MIN_INSTRUCTIONS = 3`）的产物经容量 256 的有界非阻塞队列交由后台线程，每次批量拉取至多 32 条在锁外压缩，再单次目录 `flock` 追加 `.data` 并按序 Release 发布 `data_tail` 与槽位 `key_lo` |
| 预算、轮换与崩溃恢复 | 总预算 256 MiB / 524,288 包，每代占一半（128 MiB / 262,144 包，装载率 ≤ 50%）。单桶 64 次线性探测满（`BucketFull`）跳过本次写入；仅本代字节数或包数达上限（`GenerationFull`）时开新一代并推进 `meta.current_gen`。读者按 `current_gen != mapped_gen` 惰性重映射，连续 64 次冷未命中后 `stat` `meta` inode 感知外部清空；上一代命中包零解压前移至当前代。每代独立校验 `data_tail <= file_len` 杜绝轮换 ABA 与 `SIGBUS`；写者持锁核对 `lock`/`meta` 的 `(st_dev, st_ino)` 与 `nlink > 0`，目录被平台清理时自动重建 |
| 兼容身份与重定位 | 编译器指纹（含离线训练字典 `//runtime/executor/rust:shim_cache_dict`）与完整 `Target` 共同决定 group。流式 `Cache::key` 覆盖 `isa`、`entry & 0xfff`、各段相对偏移与字节及 `deferred` 相对偏移；4 KiB 对齐跨页重定位平移入口、原子续点、常数出口槽与指令相对数据，位置无关恢复表无需重定位，普通绝对数据地址仍要求精确 PC。`CachedPackage` 保留 `has_a64_exclusive` 标志 |
| 缓存豁免 | JIT 改写页、执行映像入口、含 `Source.reads()` 折叠数据的产物、非默认浮点选项（`FASTNAN`/`FASTROUND`）及含 Soft-MMU 的去优化产物均不查也不写持久缓存；目录不可用时记一条告警并继续本地编译 |

冷启收益见[图形与桌面性能](../../results/graphics-and-desktop.md)与[普通程序指令执行成本](../../results/shim.md)。

---

## 原生分派、跳转表与发布同步

```mermaid
flowchart TB
    E["产物出口：恢复规范 bank · 目标在寄存器或为常数"] --> C{"编译期常数目标？"}
    C -->|"是"| S{"出口 B 槽已改写目标入口？"}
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

三种 ISA（A64、x64、x86）各有一张独立两级**跳转表**，同址不会互跳：根按 guest PC bit 20–38 索引叶，覆盖至多 512 GiB 地址窗口（超出时 `attach` 返回 `ENOMEM`）；A64 叶按 bit 2–19 索引（2 MiB），x64 与 x86 叶按 bit 0–19 索引（8 MiB）。根和叶均为匿名私有映射，仅写入页占物理内存，`Code.entries` 是产物唯一强所有者。

| 环节 | 做法与成本 |
|---|---|
| 常数出口槽 | 常数目标原地发射 4 B `B` 指令，未准入时指向末尾共用离场桩（Arena 上限 128 MiB 覆盖 `B` ±128 MiB）。准入与撤下按 ARMv8 B2.2.5 用 `AtomicU32(Release)` 原地改写并合并缓存屏障；跨 ISA 折叠 A64 入口保留 8 B 数据槽。非 DIT 下 `EXECUTION_RETURN` 直准入为 `shim_interwork_bridge_return` |
| 动态查找缓存 | 动态目标先查每线程每 ISA 16,384 项直接映射 `LookupCache`（每项 16 B：取反 guest PC + 入口，256 KiB 对齐；A64 7 条指令、x64/x86 6 条含单条 `BFI`），未中查两级跳转表并经 `DMB` 写回（仅所属线程写入，其余线程只清 PC） |
| bridge 返回缓存 | [bridge 直接调用](x64-compat.md#bridge-直接调用)返回路径另配每线程 64 B 对齐的 16 项 L1D 返回缓存（256 B，以 `0` 为空哨兵），在 `LookupCache::forget(Isa::X64, pc)`、`invalidate` 与 `clear` 时同步失效 |
| 准入与重入快路 | 扫描、L2 查询、编译与恢复表编码均在 `Code` 锁外执行，`Code` 锁内仅重验 `Code.revision` 并写入代码区与跳转表；新叶清零后 Release 发布。跳转表项非空时 Rust 入场直接经代码区登记表复用，免取 AS/Code 锁 |
| 撤销与回收 | CAS 清零跳转表项并批量将指向它的 `B` 槽改回离场桩（数据槽写 0）与合并缓存屏障，全屏障后清各线程查找缓存与 x64 返回缓存对应项，产物移入 `retired` 列表并在排空执行者后释放；满额回收用 `MADV_DONTNEED` 清叶，整窗 `munmap` 清根并解除全部叶映射 |
| 宿主 PC 定位 | 代码区登记表按起点升序保存产物，附每 4 KiB 逻辑页 16 B rank 目录（前序起点数 + 64 槽位图），常数时间由宿主 PC 定位产物供信号恢复与 x86/x64 原子续点使用 |

每次发布机器码（`asm::publish`）执行 `DC CVAU(write_va) → DSB ISH → IC IVAU(execute_va) → DSB ISH + ISB` 并推进 `Mapping.code_epoch`。回收复用前先排空执行者并推进 `code_epoch`，执行线程仅在 `shim_enter` 观测到 `code_epoch != seen_code_epoch` 时执行 `ISB`，稳态复用零流水线冲刷。

---

## 源码一致性

源码一致性由**失效事件**驱动，执行热路径直接分派，不重读源码字节。撤下准入只遍历 `Code.admitted` 登记的已准入产物，不扫描全目录。

| 失效事件 | 处理 |
|---|---|
| guest `IC IVAU` + `DSB` | `IC IVAU` 执行真实指令并将行地址暂存至 `Frame`（16 项满时先回 Rust 交付重试）；`DSB` 在暂存非空时回 Rust 合并交付，按行地址与映射 dev/ino/偏移查找本 AS 别名，推进 `revision` 并撤销字节确已变化的产物（不暂停其他线程）。`ISB` 原样执行，`CTR_EL0` 读取清除 `DIC` 位 |
| x86 / x64 写监视页与折叠数据页 | 见下方[x86 与 x64 自修改代码](#x86-与-x64-自修改代码)与[折叠的 guest 数据](#折叠的-guest-数据) |
| 改变已有代码的 `mmap`/`mprotect`/`munmap` | 按[映射编辑顺序](hosted.md#暂停入场与关闭)暂停并排空执行线程，撤下相交产物准入；仅授予 `EXEC` 或仅改数据页（非预暂停）不暂停 |
| Sentry 代写 guest 缓冲 | 对 `read`/`pread64`/`getdents64`/`getrandom`/`recvfrom` 及向量读调用，按 Context ID 在无锁槽 `[AtomicU64; 2]` 记下写入区间。Context 回到执行线程时仅撤下相交监视页准入，折叠读取者仅在字节确有变化时撤下，常规栈/堆读零误扫 |
| `native_code_bitmap` 查验与更新 | `State::entry`、`Code::runnable`、`single_step` 与 `fold_x64_jump` 均拒绝将置位页内 x64 PC 编译、校验或穿透折叠为 x64 产物（`State::entry` 返回 `ExecutionNativeTarget`，`single_step` 在页界截断）；更新 `native_code_bitmap` 时 `Code::select_x64` 撤销全部旧 x86/x64 产物 |
| 外部共享映射直接写入 | 其他进程绕过上述事件改写代码页或截短越过 EOF 时仍执行旧翻译，与 Box64 及 A64 无硬件一致性语义一致 |

### x86 与 x64 自修改代码

`shim` 通过 `Isa::watches_code_writes` 对 32 位 `Isa::X86` 与 64 位 `Isa::X64` 同步启用页写保护检测自修改代码：

- **监视与写故障截获**：x86/x64 产物来源所在的可写可执行页去掉宿主写权限（准入前先去写再核对字节，映射编辑后重新去写）。执行线程数据中止（WnR 权限故障 `DFSC 0b0011xx` 且 `ESR.CM == 0`）落在监视页上时由 `shim` 直接截获而不交 Sentry：恢复写权限、撤下该页准入、推进 `revision` 并重试原 store。16 KiB 宿主上的 4 KiB 粒度 M1 监视融合、`ESR.CM` 区分及混合页去优化（`DEOPT_THRESHOLD = 24`）统一见[双宿主页虚拟化](subpage-virtualization.md#layer-2-executor-子页内存与别名池)。
- **单指令重试**：若入口在被写页或目录产物依赖该页，只按当前字节译这一条执行一次（不进目录、不入持久缓存），下一条查表未命中回 Rust 按新字节重编，同产物自修改立即可见。`shim` 无解释器，频繁写入当前执行页每轮付出一次写故障、两次 `mprotect` 与一次编译。

### 折叠的 guest 数据

入口形态确定的短产物在编译期读取客体数据并折叠为常数（`Source.Reads`）：

| 折叠入口 | 读取内容与穿透规则 |
|---|---|
| x64 PLT / GOT（8 B） | 单指令 `JMP/CALL [m64]` 与 CET `.plt.sec` 两指令 `ENDBR64 + JMP/CALL [m64]`。`JMP [got]` 目标若在可执行页、未落在 `native_code_bitmap` 置位页且首字节为 `0xcc`，继续监视该字节并探测 `bridge_cache`，命中时穿透发射 `INTERWORK_BRIDGE_DIRECT` 与跨 ISA A64 出口槽；`CALL [got]` 保留压栈语义不穿透 |
| x86 PLT / GOT（4 B） | 单指令 `JMP/CALL [m32]` 与 CET 两指令 `ENDBR32 + JMP/CALL [m32]` |
| x64 单字节 `INT3` | 按 bridge 探测顺序读取直接调用缓存槽（未命中亦记录探测槽），命中时附带跨 ISA A64 出口槽 |
| A64 四指令 PLT 桩 | `ADRP x16; LDR x17, [x16, #o]; ADD x16, x16, #o; BR x17` 的 8 B GOT 项 |

**一致性与预算**：非协议可写页先去写（借 `mprotect` TLB 同步保证旧写入可见）再读取；非协议只读页（如 Full-RELRO `.got.plt`）登记入 `AddressSpace.folded_readonly` 而不调 `mprotect`，保留客体写 `SIGSEGV` 语义，映射编辑时暂停撤下读取者。可写数据页写入由 `Code.readers` 撤下对应读取者并重试 store；单页写故障达 64 次后停止折叠（映射移除后重置计数）。所有含折叠数据的产物均不进入持久缓存；实测收益见[普通程序指令执行成本](../../results/shim.md)。
