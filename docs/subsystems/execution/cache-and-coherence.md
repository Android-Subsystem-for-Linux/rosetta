# 取码、持久缓存、跳转表与代码一致性

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [Hosted 执行](hosted.md) · [代码生成](codegen.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/` · `bindings/zstd/`

持久缓存命中可以省掉编译，但不能省掉本进程的代码发布和来源核对。已准入的进程内产物通过跳转表直接衔接，直到[失效事件](#源码一致性)撤销其入口。`Artifact` 是编译期产物；落盘时裁剪为不含源码与展开恢复表的 `CachedPackage`（直接复用位置无关且差分打包的紧凑恢复表，经 Zstd L3 + 静态 64 KiB 统一字典压缩）；命中时校验、解压并按需原地重定位后跳过恢复表解码，直接发布为精简的 L1 `Executable`（机器码只存一份在 Arena，主源码段与紧凑恢复表拼在同一块缓冲区，仅在冷故障或中断时才在普通栈上解码恢复），不保存活线程或映射。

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

冷取码先核对逻辑 EXEC，再用同 PID `process_vm_readv` 读取当前 guest 投影的有界字节，保留私有 COW 与 EOF 尾页。首个字真实不可读时，用同一执行线程执行一条本引擎编译的 `LDR W0,[X0]`，以真实 `SIGSEGV`/`SIGBUS` 作为取指故障证据；无映射或无 EXEC 产生软件取指异常（虚拟 IABT）。热比较与取指探针是汇编叶函数（`runtime/executor/rust/src/runtime/asm/source.S`），只有其五个来源 load 点允许把 SEGV/BUS 修正为“不可读”返回。

| 策略 | 内容 |
|---|---|
| 区域来源 | 冷入口读取入口所在的完整页（入口之前的同页循环也能纳入）；独占区域按可达 PC 扩取所需的页。跨度上限见[代码区域](codegen.md#控制流与代码区域)；发布的 `Source` 只含实际译码的指令段 |
| 复用键与准入 | `Code.entries` 以 `(入口 PC, ISA)` 为键，A64/x64 产物各有 owner；未准入产物逐段核对 READ/EXEC 与精确字节后再写入原生索引 |
| 缺边 | 独占活动路径可发布已知子图并记录缺边（这里的 deferred 是尚未补齐的区域边，不同于 x64 延迟标志）；缺边可读时撤销并重建。普通区域不登记缺边 |
| L1 Arena 与回收 | 每实例 24 MiB 双映射代码区追加发布。满额或空闲归还（整窗 `munmap`）时取得写许可、排空执行者，清空索引、entries 与已撤销产物，退回分配点至取码探针之后，对未用代码页执行 `fallocate(FALLOC_FL_PUNCH_HOLE \| FALLOC_FL_KEEP_SIZE)`、对未用 owner 与 4 KiB 页 rank 目录页执行 `MADV_DONTNEED`，并唤醒执行线程清空冷恢复 LRU 与执行 `mi_collect(true)` 归还堆页（对应 QEMU `tb_flush`）。满额回收按 `arena_epoch` 合并，整窗 `munmap` 时另解除全部历史跳转表叶映射并清除改写页历史 |

### 持久缓存的文件

持久缓存位于 `<dataDir>/code_cache/shim/<group>/`，由 Rust 直接读写，同一 App 的 executor 共享，不经 Kotlin。每个 group 一个目录，采用 `SHC3` 共享 `MAP_SHARED` 开放寻址索引表加追加数据文件结构，以两代分段淘汰（跨进程读者无锁直查，消除每 executor 20–30 MiB 私有键表堆占用）。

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

| 环节 | 做法 |
|---|---|
| `meta` 与 `.table` 布局 | `meta`（4 KiB）仅保存两个原子字段：`magic`（`"SHC3META"`）与 `current_gen`（上一代恒为 `current_gen - 1`）。`<代>.table` 由 64 B `TableHeader`（每代单调 `data_tail`/`count`/`slot_mask`）与 524,288 项固定开放寻址槽数组（每槽 32 B：`key_lo` Release/Acquire 锚点、`key_hi`、64 位前缀 `fast_key`、偏移与长度 `loc`）组成 |
| `.data` 与 `CachedPackage` | `<代>.data` 为 24 B 包头（`SHC3` 魔数、负载长度、128 位精确键，8 字节对齐，单包上限 1 MiB）加 `CachedPackage` 信封（`[xxh3_128(16B) \| codec(1B) \| ...]`：`codec = 0` 原样、`codec = 1` 为 4 B `raw_len` + 无魔数 Zstd L3 静态 64 KiB A64+x64 统一字典帧；`< 128 B` 或未严格缩小时回退 `codec = 0`）。载荷携带 `isa`、相对段规格 `source_segments`、`deferred_deltas`、位置无关差分恢复表与相对重定位表 |
| 预扫描快路径 | `Cache::start` 同步 `MAP_SHARED` 映射 `meta` 与活跃两代文件（`< 0.1 ms`，不阻塞 `attach`）。冷入口跳过可折叠前缀（A64 `ADRP x16` PLT、x64 `INT3`/`JMP/CALL [m64]`/`CET ENDBR64`）后零分配读 16 B 前缀算 `fast_key`：跨进程无锁探测 `.table`（进程内短持 `reader` `RwLock` 拷出匹配压缩块后即释锁，防与 `AddressSpace` 锁反序），解码 `CachedPackage` 后读 guest 代码段流式核对 128 位精确键 `Cache::key`，命中即跳过整页取码与反汇编，经 5 项结构校验并原地重定位直通 L1；未命中或含 `deferred` 块回退完整 `Block::scan` + 精确查表 |
| 后台写盘与短块阈值 | ≥ 3 条 guest 指令（`MIN_INSTRUCTIONS = 3`：滤掉 1–2 指令超短块以控制缓存容量，同时避免阈值升高至 4 拖慢冷启稳态）的产物经容量 256 的有界非阻塞队列交付后台线程，每次批量拉取最多 32 条在锁外压缩，再单次目录 `flock` 追加 `.data`、Release 发布 `data_tail` 与槽位 `key_lo` |
| 淘汰、重映射与恢复 | 预算 256 MiB / 524,288 包，每代一半（128 MiB / 262,144 包，装载率 ≤ 50%）；超额或探测满时开新一代并推进 `meta.current_gen`。读者按 `current_gen != mapped_gen` 惰性重映射，并在连续 64 次冷未命中后 `stat` `meta` inode 感知外部清空；上一代命中的包按原始磁盘压缩字节零解压透传到当前代。每代独立 `TableHeader.data_tail`（打开校验 `data_tail <= file_len`）杜绝轮换 ABA 与 `SIGBUS`；写者死亡自动释 `flock`，拿锁后核对 `lock`/`meta` 的 `(st_dev, st_ino)` 与 `nlink > 0` 以重建被平台清理的目录 |
| 兼容身份与重定位 | 编译器指纹（含离线训练的 `dict.zstd`，`//runtime/executor/rust:shim_cache_dict`）与完整 `Target` 决定 group，字典或格式变动自动切目录。流式 `Cache::key` 覆盖 `isa`、`entry & 0xfff`、各段相对 `entry` 的偏移与字节及 `deferred` 相对偏移；4096 B 对齐跨页重定位平移入口、原子续点、常数出口槽与指令相对数据（MOVZ/MOVK），位置无关恢复表无需重定位；普通绝对数据地址仍要求精确 PC |
| 豁免与容错 | 曾因来源失效撤销产物的页（JIT 改写页，满额回收保留、整窗 `munmap` 清除）、执行映像入口、含 `Source.reads()`（折叠数据段或 bridge 槽）的产物以及非默认 x64 浮点选项（`FASTNAN`/`FASTROUND`）不查也不写入持久缓存。目录不可用时仅记一条警告并继续本地编译；多块组合缓存未实现 |

持久缓存对端到端桌面与普通程序冷启的现行实测数据见[图形与桌面性能](../../results/graphics-and-desktop.md)与[执行端实测](../../results/shim.md)。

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

每种 ISA 一张两级**跳转表**（对应 Box64 jump table）：根以 guest PC bit 20–38 索引叶，覆盖整个地址窗口（上限 512 GiB，超出时 attach 返回 `ENOMEM`）；A64 叶按 bit 2–19 索引（2 MiB），x64 叶按 bit 0–19 索引（8 MiB）。根和叶均为匿名私有映射，仅写入过的页占内存，`Code.entries` 仍是唯一强所有者。

| 环节 | 做法与成本 |
|---|---|
| 常数出口槽 | 编译期常数目标在出口原地发射单条 4 字节 `B` 指令（未准入时跳向产物末尾共用离场桩，零末尾数据槽；Arena 预算上限 128 MiB 覆盖 ARM64 `B` ±128 MiB 范围）。准入与撤下按 ARMv8 B2.2.5 以 `AtomicU32(Release)` 原地改写 `B` 并合并缓存维护屏障；折叠单字节 `INT3` 的跨 ISA A64 入口保留末尾 8 字节数据槽（未准入写 0）。非 DIT 下 `EXECUTION_RETURN` 直接准入为 `shim_interwork_bridge_return`；A64/x64 区域外条件跳转（`far_exits`）统一下沉至冷区 |
| 动态查表与每线程缓存 | 动态目标先比对每线程每 ISA 16384 项直接映射查找缓存（每项 16 B：取反 guest PC + 入口，256 KiB 对齐；A64 7 条指令、x64 6 条含单条 `BFI`），不中再查两级跳转表并经 `DMB` 写回（仅所属线程写，其他线程只清 PC）。[bridge 直接调用](x64-compat.md#bridge-直接调用)返回路径另配每线程 64 B 对齐的 16 项 L1D 返回缓存（256 B，以 `0` 为空哨兵），在 `LookupCache::forget(Isa::X64, pc)`/`invalidate`/`clear` 时同步失效 |
| 准入与重入快路 | `Code` 锁内经代码区写入表项与出口槽；新叶清零后 Release 发布。表项非空时 Rust 入场直接通过代码区登记表复用该产物，不重验字节也不取 AS / Code 锁（syscall 与故障返回大多走此路径）。冷入口区域扫描、L2 查询、编译与恢复表编码均在 `Code` 锁外完成，`Code` 锁内仅重验 `Code.revision` 与写入代码区 |
| 撤销与回收 | CAS 将表项清 0 并批量将指向它的 `B` 出口槽改回离场桩（数据槽写 0）与合并缓存维护屏障，全屏障后清空各线程查找缓存与 x64 返回缓存对应项，产物移入已撤销列表。已撤销产物只在写许可排空全部执行者时释放；满额回收用 `MADV_DONTNEED` 清叶与查找缓存；整窗 `munmap` 清零根表并解除全部历史叶映射 |
| 信号恢复与原子续点 | 代码区登记表按起点升序记录产物并附每 4 KiB 逻辑页 16 B 的 rank 目录（前序起点数 + 64 槽位图），按宿主 PC 常数时间定位产物（对应 Box64 `FindDynablockFromNativeAddress`）；x64 原子排他出口据此找回续点产物 |

每次发布机器码（`asm::publish`）执行完整屏障序列 `DC CVAU(write_va) → DSB ISH → IC IVAU(execute_va) → DSB ISH + ISB`，并推进 `Mapping.code_epoch`；代码区回收复用前排空全部执行者并推进 `code_epoch`，执行线程仅在 `shim_enter` 观测到 `code_epoch != seen_code_epoch` 时才执行 `ISB`（稳态复用零流水线冲刷）。

---

## 源码一致性

源码一致性由**失效事件**驱动，执行热路径不再核对来源字节。撤下准入只遍历 `Code.admitted` 登记的已准入产物，不逐一扫描旧地址产物。

| 事件 | 处理 |
|---|---|
| guest `IC IVAU` + `DSB` | `IC IVAU` 执行真实指令并将行地址记入 `Frame` 16 项暂存（满则先回 Rust 交付再重试）；`DSB` 执行真实指令且暂存非空时回 Rust 合并交付，按行地址与映射 dev/ino/偏移查找本 AS 别名，推进 `revision` 并撤销字节确已改变的产物（不暂停其他线程）。`ISB` 原样执行不离场；guest 读 `CTR_EL0` 清除 `DIC` 位 |
| x64 写入受监视页 / 折叠数据页 | 见下方 [x64 自修改代码](#x64-自修改代码)与[折叠的 guest 数据](#折叠的-guest-数据) |
| 改变已有 guest 代码的 `mmap`/`mprotect`/`munmap` | 按[映射编辑顺序](hosted.md#暂停入场与关闭)暂停并排空执行线程，撤下范围内原生准入；仅授予 EXEC 或仅改数据页不暂停 |
| Sentry 代写 guest 缓冲的 syscall（`read`/`pread64`/`getdents64`/`getrandom`/`recvfrom` 及 `readv`/`preadv*`/`recvmsg`/`recvmmsg`/`process_vm_readv`） | Sentry 经自有映射写入不触碰执行端写保护；执行端按 Context ID 在无锁定长槽位 `[AtomicU64; 2]` 记录目标缓冲区间（多缓冲调用记全范围），待该 Context 回到执行线程时若存在监视页则仅对相交监视页撤下准入（折叠数据读取者仅在实际字节变化时撤下）；常规栈/堆 `read` 零误扫 |
| 未经上述事件的外部写入 | 其他进程经共享映射/文件改写代码页或截短越过 EOF 时继续执行旧翻译（与 Box64 及 A64 无缓存维护硬件一致） |

### x64 自修改代码

shim 通过 `Isa::watches_code_writes` 对 x64 启用页写保护发现代码修改：

- **监视与故障处理**：x64 产物来源所在、guest 可写可执行页去掉宿主写权限（准入前先去写再核对字节；映射编辑后重新去写）。执行线程数据中止（WnR 权限故障 `DFSC 0b0011xx`）落在监视页上时由 shim 直接截获（不交 Sentry）：恢复写权限、撤下该页产物准入、推进 `revision` 并在原 store 重试。
- **单指令重试**：若入口在被写页或目录产物依赖该页，只译当前这一条执行（不进目录与持久缓存），下一条查表未命中回 Rust 按新字节重编，同产物自修改立即可见。与 Box64 `hotpage` 解释器不同，shim 无解释器，频繁写入同时执行的页每轮付出一次写故障、两次 `mprotect` 与一次编译。

### 折叠的 guest 数据

入口形态确定的短产物在编译时读取其访问的 guest 数据并折叠为产物常数（`Source.Reads`），覆盖三类入口：x64 单指令 `JMP/CALL [m64]` 与 CET `.plt.sec` 两指令 `ENDBR64 + JMP/CALL [m64]`（PLT 常数地址）、x64 单字节 `INT3`（直接调用缓存槽）以及 A64 四指令 PLT 桩（`ADRP x16; LDR x17, [x16, #o]; ADD x16, x16, #o; BR x17` 的 GOT 项）：

- **可写页与只读页**：非协议可写页先去写（`mprotect` TLB 同步保证旧写入可见）再读取；非协议只读页（如 Full-RELRO `.got.plt`）登记入 `AddressSpace.folded_readonly`，无需 `mprotect`（保留客体写 `SIGSEGV` 语义），在 `mmap`/`mprotect`/`munmap` 映射编辑时按正常代码编辑流程暂停并撤下读取者。
- **折叠结果**：x64 `JMP/CALL [m64]` 与 A64 PLT 直接将 8 字节目标折叠为常数出口槽；其中 x64 `JMP [got]`（含 CET `ENDBR64 + JMP [got]`）若目标位于可执行页且首字节为 `0xcc`，进一步监视该字节并探测直接调用缓存槽，命中时直接穿透发射 `INTERWORK_BRIDGE_DIRECT` 与跨 ISA A64 数据出口槽（`CALL [got]` 保留压栈语义不穿透）；单字节 `INT3` 按 bridge 探测顺序读取直接调用缓存槽（未命中亦记录探测过的槽），命中时同样附带跨 ISA A64 常数出口槽。
- **写故障与预算**：可写数据页写入由 `Code.readers` 撤下对应读取者并重试 store；单页写故障达 64 次后停止折叠，映射移除后重置计数。折叠数据的产物不进入持久缓存。实测收益见[执行端实测](../../results/shim.md)。
