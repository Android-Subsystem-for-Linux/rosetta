# 故障与中断恢复

[文档目录](../../README.md) · [shim 概览](overview.md) · [代码生成](codegen.md) · [Hosted 执行](hosted.md) · [双宿主页虚拟化](subpage-virtualization.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/src/recovery/` · `runtime/executor/rust/src/helpers/` · `runtime/executor/rust/src/runtime/signal/`

动态二进制翻译会把一条 guest 指令展开成多条原生 A64 指令。如果在这些原生指令跑到一半时发生同步硬件故障（比如缺页 `SIGSEGV`）或收到异步控制通知，直接把原生寄存器交出去就会暴露出“半成品”状态。**`shim` 根据触发时的实际原生 PC 和随代码生成的紧凑恢复记录，重建出精确的 guest 寄存器、逻辑 PC 与已提交副作用**：普通指令要么干脆退回执行前，要么完整推进到执行后；而 `REP` 串操作、状态保存与掩码写入这类指令，则按架构规则保留已完成的部分进度。16 KiB Soft-MMU 专用的 `BRK` 陷阱、单步暂存页与 `AliasPool` 无反表恢复见[Layer 3: DBT Soft-MMU 与故障恢复](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复)。

## 精确异常与恢复

紧凑恢复记录把每一段原生 PC 区间映射到对应的 guest 逻辑 PC，同时记下哪些 guest 值当时偏离了入口默认位置（例如被放进了借用寄存器、临时结果槽，或还有尚未写回的基址增量）。`Frame` 只是进入当前产物那一刻的快照，恢复现场时绝不会用它去覆盖片段运行期间已经更新的 guest 值。

```mermaid
flowchart TB
    F["同步硬件故障或异步控制通知"] --> P["按原生宿主 PC 定位产物与紧凑恢复记录"]
    P --> S["从信号 ucontext · Frame · 临时寄存器取值"]
    S --> C{"当前指令副作用提交阶段"}
    C -->|"尚未提交"| I["回退至本指令 PC 并恢复旧状态"]
    C -->|"已经提交"| N["推进至下一指令 PC 并保留新状态"]
    C -->|"允许部分进度"| R["按 REP / 掩码规则保留已完成进度"]
```

| 场景 | 恢复依据 |
|---|---|
| 整数访存读取成功 | 整数二元 ALU 与 `CMOV` 直接拿已经读出的捕获值算出结果，不重读 guest 内存 |
| 纯整数计算中断 | 可以用还没被覆盖的输入把计算补完；该规则只用于纯计算，绝不用于可能故障的访存或原子操作 |
| SIMD / 向量与多状态提交 | `SIMD`、`DIV`、`x87`、`FXRSTOR` 与 256 位 VEX 在真正提交架构状态之前（即使读访存已完成）如果遇到异步通知，一律退回原指令 PC 重启。需要同时提交多项状态（如向量/GPR/RFLAGS 加 `MXCSR`，或 x87 内联快路径同时写 `Frame.x87` 与 `X87_STATUS`、`FXCH` 双槽交换、`FCOMI*` 标志加弹栈）时，先把全部结果在临时寄存器算完，再登记零数学计算的纯提交记录（`VectorCompletion::{FpResult, ToInteger, FlagsAndStatus}` 与 `X87Completion::{WriteSlot, SwapSlots, FlagsAndStatus}`），彻底杜绝半提交；块内 x87 `d20..d27` 缓存段运行与刷回期间登记 `X87CacheState`（`push_delta`/`empty_mask`/`clear_c1`/`dirty_regs`），在段尾单条 `STR X25, [X28, #X87_STATUS]` 之前任一字同步缺页或异步中断均由 `native.q[20..27]` 幂等重建规范 80 位槽、FTW、TOP 与 C1 |
| 常数直写目的 | 立即数 `MOV`、`ADR`/`ADRP` 与区域内 `BL` 写 `LR` 时，会用多条 `MOVZ`/`MOVK` 直接往目的寄存器写；编译器在序列开头就登记“已完成且目的等于该常数”（guest PC 派生常数随产物重定位），中途被打断时直接提交完整常数并推进 PC |
| A64 `SP` | 没有单独覆盖记录时，等于硬件 `SP` 减去窗口基址 `B`（Soft-MMU 下的写回改用 `Location::DisplacedSp(delta)`，绝不引用 `Location::GuestAddress(16)`） |
| 真实同步故障 | 保留宿主 `siginfo` 与 `ESR`（A64 异常原因寄存器），只把故障地址换算回 guest 地址；A64 load 的 `UNKNOWN` 目的按架构规则处理，x86/x64 load 的目的保护见[访存](codegen.md#访存) |
| 软件异常 | 按已实现的 guest 规则生成，不伪造 `ESR` 或宿主 PC（不等同于完整 x86/x64 Linux 信号 ABI）；多指令 x86/x64 块遇 `TranslateError::Unsupported` 退化为入口单指令线性块后，若入口指令未实现则干净返回 `UnsupportedInstruction`（`SIGILL` / `STATUS_ILLEGAL_INSTRUCTION`），不终止 Executor |

### x64 TSO 非对齐自愈

开启 `StoreRelease` / `ScalarTso` / `Full` 内存序时，ARMv8 硬件对 `LDAPR`/`LDAPUR`、`STLR`/`STLUR` 以及 `LRCPC3` 向量有序访存要求自然对齐；当 x86/x64 客体执行未对齐访存时会触发 `SIGBUS`（`BUS_ADRALN`），且硬件对齐故障的优先级高于地址转换/权限故障。

- **零元数据开销识别**：`runtime/executor/rust/src/runtime/signal/recovery.rs` 在 `in_alias_pool` 判定**之前**检查 x86/x64 产物的 `SIGBUS/BUS_ADRALN`，直接读取故障原生 PC 处的 4 字节 A64 指令字（`is_tso_ordered_load_store`），覆盖 `FEAT_LRCPC`、`STLR*`、`FEAT_LRCPC2` 与 `FEAT_LRCPC3` 四族编码，命中即返回 `NativeOutcome::TsoUnaligned`——不修改客体状态、不膨胀恢复表，也避免 16 KiB `AliasPool` 路径误走 `AliasBusRetry` 陷入重复 `SIGBUS`。
- **单点降级与生命周期**：Hosted 将精确恢复出的客体 `saved.pc` 登记入与 Soft-MMU `deopt_pcs` 正交的 `tso_unaligned_pcs`，推进 `Code.revision()` 并撤下当前产物；重编时仅对该客体 PC 改发不受对齐限制的 Half-Barrier（`LDR + DMB ISHLD` / `DMB ISH + STR`）后重试执行。`tso_unaligned_pcs` 在满额 Arena `flush` 期间保留、整窗 `munmap` 归池时清空，所在 4 KiB 页不参与 `SHC3` 持久缓存。

### 冷路径 Rust Helper 跳板与信号中止

像 **80 位 x87 与超越函数、BCD、`PCMP*STR*` 字符串比较、标量 SHA、128÷64 长除法、`PDEP`/`PEXT` 位排列和 `CPUID`** 这类复杂但低频的指令，不需要把庞大的逻辑硬塞进汇编生成器。它们统一交给**用纯 Rust 编写的冷路径 `extern "C"` Helper**（不含 `unsafe`、不做堆分配、也不访问客体内存），再由统一的汇编跳板负责调用与信号兜底：

```mermaid
flowchart LR
    A["Arena 生成码（客体访存全部在此完成）"] -->|"ADR x16, ret · MOV w26, #id · LDR x17, [x28, #HELPERS] · BR x17"| T["shim_helper_trampoline（保寄存器 · 切宿主 x18 / FPCR）"]
    T --> H["纯 Rust 编写的 Helper（异步信号仅置粘滞 pending）"]
    H --> W["shim_helper_window（桥接中止检查窗）"]
    W -->|"无待处理通知"| A
    W -->|"pending 非零或信号落入窗内"| AB["shim_helper_abort（写回精确 Arena 续点并按恢复表离场）"]
```

| 契约 | 做法与不变量 |
|---|---|
| 访存留在 Arena | 所有客体内存读写都在 Arena 生成码里先完成（例如 `FSTP`/`FISTP`/`FISTTP` 会先把值写进 guest 内存、确认不会故障，再提交弹栈和状态字），纯 Rust Helper 永不直接触碰客体内存 |
| 位置无关跳板 | 调用点只编码 Helper 编号并通过 `Frame.helpers` 间接寻址，同时不改写 `x18`/`x29`/`x30`，从而保持 L2 `SHC3` 持久缓存位置无关。跳板会完整保存 `x0–x15`、`x19–x26`、`x29`/`x30`（`x27`/`x28` 由 AAPCS64 callee-save 保持）、`q0–q16`、`NZCV` 以及 `FPCR`/`FPSR` |
| 异步信号中止窗口 | 异步通知落进 Helper 内部时只置位粘滞的 `slot.pending`，不中途打断纯 Rust 计算；等 Helper 返回到登记在 `asm::bridge_abort` 里的 `shim_helper_window` 时再检查该标记（如果通知正好落在检查窗内，信号处理器会直接重定向到 `shim_helper_abort`） |

## x64 的延迟标志

x86/x64 几乎每条算术指令都会改写 `RFLAGS` 标志位，但大多数情况下这些标志很快就会被下一条指令覆盖掉、根本没人读。为了省掉白算标志位的开销，对 32 位 `Isa::X86` 与 64 位 `Isa::X64`，多数算术指令只把左右输入、结果以及运算类型/位宽共 4 个 64 位字暂存在原生寄存器 `x19–x22` 中，直到真有条件消费或离开代码区时才算出真正的 `RFLAGS`（即**物化**）。内存里的 `Frame.deferred` 只有在指令需要用到旧记录之前，以及离场回 Rust 时才会写回；产物之间直接跳转不需要先同步内存副本。关于生产/消费对的原生标志融合与死标志精简发射，见 [x86 / x64 前端](x64-frontend.md#延迟标志与原生标志融合)。

| 阶段 | 状态与恢复约定 |
|---|---|
| 结果尚未提交 | 保留原来的 guest 目的值；如果新指令要提前覆盖 `x19–x22` 里的延迟记录，会先用两条 `STP` 把旧的 4 个 64 位字写回 `Frame.deferred` |
| 只读源的内存 ALU 尚未读成功 | 先把内存值读进临时寄存器，确认不故障之前不修改延迟记录 |
| 结果写入期间 | 按完成记录补齐未写完的目的寄存器再推进 PC；8/16 位写入保留高位，32 位写入清零高 32 位 |
| 原子重试或完成 | 根据捕获的旧值与提交阶段精确恢复，绝不重复执行已经提交的内存修改 |
| 跨产物跳转 | 出口不把延迟记录写回内存，4 个字随 `x19–x22` 直接带进目标产物；目标产物从入口起就把记录视作“已变化”，在第一次需要旧记录之前先写回，绝不依赖前驱留在 `Frame` 里的旧副本 |

在同一个产物内部，只有在延迟记录真的变过之后才写回，入口与分支合流处保守视作“已变化”；[跨产物恢复测试](../../../runtime/executor/rust/src/runtime/tests/native/flags.rs)覆盖了出口与目标产物的每一个可达原生指令点以及真实内存写故障。

### 死标志省略（`SAFEFLAGS=1`）

编译器会在代码区域内做标志活跃度分析：如果一次标志写入在任何读取者用到它之前，都一定会被后面的完整标志写入覆盖，就干脆省掉这次延迟记录更新。具体的活跃度判定边界与原版 Box64 默认的 `BOX64_DYNAREC_SAFEFLAGS=1` 一致：

| 位置 | 活跃度判定 |
|---|---|
| 普通访存（内存操作数 ALU、`PUSH`/`POP`、向量访存） | 不视作读取标志；访存故障时整条指令重做 |
| `RET`、间接 `JMP` 与离开当前区域的边 | 视作读取全部标志 |
| `CALL` | 只有紧邻的前一条直线指令写过标志时才视作读取全部标志，否则按调用约定视作标志已死 |
| 仅出口需要标志的 64 位 `ADD`/`SUB RSP, imm` | 不提交标志；如果区域内存在真实读取者则照常提交 |
| 计数可能为零的移位、`INC`/`DEC` 等部分写标志指令 | 不算完整写入，不会覆盖掉前一次完整写入 |

**信号边界**：在“被省略的标志写入”和“下一次真正写入”之间如果恰好交付了信号（包括访存故障转成的 `SIGSEGV`/`SIGBUS`），信号帧里的 `RFLAGS` 可能保留的是更早一次的值；只要从故障点继续跑下去，被省略的标志在真正被读之前一定会被覆盖，计算结果不受影响。

## 允许部分进度的指令

并非所有指令都是“要么全撤、要么全做”。以下几类指令按硬件架构规范允许在中断或故障时保留已经完成的部分进度：

| 指令或事件 | PC 与状态 |
|---|---|
| `REP` 两次迭代之间的控制通知 | PC 仍指向 `REP`，计数寄存器与指针保留已完成的迭代进度，恢复后继续跑剩下的迭代 |
| `REPE`/`REPNE` 比较满足终止条件 | 提交最后一次比较结果后推进 PC，不重做比较 |
| `REPE`/`REPNE` `CMPS`/`SCAS` 访存故障 | 保留已经推进的指针与计数，但 `RFLAGS` 恢复到本次 `REP` 入口的值（依据 Intel SDM，实现上只在实际访存点记录入口标志快照） |
| `FXSAVE`/`FXRSTOR` | 逐段提交内存或已读出的寄存器，如果后续段故障则保留本指令 PC，全部成功后才推进 |
| 掩码向量存储 | 可保留已经写出的活动元素，未启用的元素不触发访存 |

状态保存与向量指令语义分别见[系统与 x87/FP 状态指令](x64-frontend.md#系统与-x87fp-状态指令)和[SIMD 向量数据路径](x64-frontend.md#simd-向量数据路径)。

## 信号处理的范围

信号处理器必须绝对异步安全，绝不能在里面抢锁、分配内存或跑复杂解码。`shim` 将信号处理收窄到最小职责：

- **独立信号栈与过滤**：每个执行线程都登记独立信号栈；信号处理器只拦截属于当前执行会话的同步故障与控制通知，其余信号一律沿着原有信号处理链转交出去。
- **零分配无锁移交**：线程身份通过常驻的 pthread key 查询；信号处理器里只把定长 `NativeState` 写入当前会话的栈槽，然后修改上下文重定向回普通 Rust 栈，全程不分配内存、不取锁、也不解码恢复表。
- **普通栈 LRU 解码**：回到普通 Rust 栈之后，每个线程通过 64 项 LRU 缓存按需解码 L1 产物里的紧凑恢复表并重建现场；L1 Arena 整体回收时会同步清空该 LRU。暂停与关闭流程见 [Hosted 执行](hosted.md#暂停入场与关闭)。
