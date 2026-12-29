# 故障与中断恢复

[文档目录](../../README.md) · [shim 概览](overview.md) · [代码生成](codegen.md) · [Hosted 执行](hosted.md) · [双宿主页虚拟化](subpage-virtualization.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/src/recovery/` · `runtime/executor/rust/src/helpers/` · `runtime/executor/rust/src/runtime/signal/`

一条 guest 指令可能展开为多条 A64 指令。发生同步硬件故障或异步控制通知时，`shim` 按实际原生 PC 与紧凑恢复记录重建精确 guest 寄存器、逻辑 PC 与已提交副作用：普通指令恢复到执行前或完成后，`REP`、状态保存与掩码写入按明确规则保留部分进度。16 KiB Soft-MMU 专用 `BRK` 陷阱、单步暂存页与 `AliasPool` 无反表恢复见[Layer 3: DBT Soft-MMU 与故障恢复](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复)。

## 精确异常与恢复

恢复记录把每段原生 PC 映射到逻辑 PC 及偏离入口契约的值所在位置（借用寄存器、临时结果、未提交写回）。`Frame` 仅是进入产物时的快照，恢复时绝不用它覆盖片段内已更新的 guest 值。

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
| 整数访存读取成功 | 整数二元 ALU 与 `CMOV` 使用已捕获读出值完成结果，不重读 guest 内存 |
| 纯整数计算中断 | 可从尚未覆盖的输入补完计算；该规则不用于会故障的访存或原子操作 |
| SIMD / 向量与多状态提交 | `SIMD`、`DIV`、`x87`、`FXRSTOR` 与 256 位 VEX 在提交架构状态前（含读访存之后）遇异步通知一律按原指令 PC 重启；多状态提交（向量/GPR/RFLAGS + `MXCSR`）在全部结果于临时寄存器算完后才登记零数学纯提交记录（`FpResult`、`ToInteger`、`FlagsAndStatus`），杜绝半提交 |
| 常数直写目的 | 立即数 `MOV`、`ADR`/`ADRP` 与区域内 `BL` 的 `LR` 以多条 `MOVZ`/`MOVK` 直写目的；序列开头登记“已完成且目的为该常数”（guest PC 常数随产物重定位），中途打断直接提交完整常数并推进 PC |
| A64 `SP` | 未另行覆盖时等于硬件 `SP` 减窗口基址 `B`（Soft-MMU 写回使用 `Location::DisplacedSp(delta)`，绝不引用 `Location::GuestAddress(16)`） |
| 真实同步故障 | 保留宿主 `siginfo` 与 `ESR`（A64 异常原因寄存器），仅换算故障地址；A64 load 的 `UNKNOWN` 目的按架构规则处理，x86/x64 load 目的保护见[访存](codegen.md#访存) |
| 软件异常 | 按已实现的 guest 规则生成，不伪造 `ESR` 或宿主 PC（不等同完整 x86/x64 Linux 信号 ABI） |

### 冷路径 Rust Helper 跳板与信号中止

复杂冷路径指令统一由无 `unsafe`、无分配、不访问客体内存的纯 Rust `extern "C"` Helper 承接，覆盖：**80 位 x87 与超越函数、BCD、`PCMP*STR*` 字符串比较、标量 SHA、128÷64 长除法、`PDEP`/`PEXT` 位排列与 `CPUID`**。

```mermaid
flowchart LR
    A["Arena 生成码（客体访存全部在此完成）"] -->|"ADR x16, ret · MOV w26, #id · LDR x17, [x28, #HELPERS] · BR x17"| T["shim_helper_trampoline（保寄存器 · 切宿主 x18 / FPCR）"]
    T --> H["纯 Rust Helper（异步信号仅置粘滞 pending）"]
    H --> W["shim_helper_window（桥接中止检查窗）"]
    W -->|"无待处理通知"| A
    W -->|"pending 非零或信号落入窗内"| AB["shim_helper_abort（写回精确 Arena 续点并按恢复表离场）"]
```

| 契约 | 做法与不变量 |
|---|---|
| 访存留在 Arena | 所有客体读写均在 Arena 生成码内完成（如 `FSTP`/`FISTP`/`FISTTP` 先写 guest 内存确认不故障再提交弹栈与状态字），纯 Rust Helper 永不直接触碰客体内存 |
| 位置无关跳板 | 调用点仅编码 Helper 编号并经 `Frame.helpers` 间接寻址，不改写 `x18`/`x29`/`x30`，保持 L2 `SHC3` 位置无关。跳板保存 `x0–x15`、`x19–x26`、`x29`/`x30`（`x27`/`x28` 由 AAPCS64 callee-save 保持）、`q0–q16`、`NZCV` 与 `FPCR`/`FPSR` |
| 异步信号中止窗口 | 异步通知落入 Helper 内部时仅置粘滞 `slot.pending`，不中断纯 Rust 计算；Helper 返回至登记在 `asm::bridge_abort` 的 `shim_helper_window` 检查该标记（通知恰落入窗口时由信号处理器直接重定向至 `shim_helper_abort`） |

## x64 的延迟标志

以下延迟标志、写回与死标志省略契约同时适用于 32 位 `Isa::X86` 与 64 位 `Isa::X64`。多数算术指令先将左右输入、结果及运算类型/位宽共 4 个 64 位字驻留在 `x19–x22`，直到条件消费或出口时再物化 `RFLAGS`。`Frame.deferred` 仅在需要旧记录的指令前及离场回 Rust 时写回，产物间衔接不要求内存副本同步。生产/消费对的原生标志融合与死标志精简发射见 [x86 / x64 前端](x64-frontend.md#延迟标志与原生标志融合)。

| 阶段 | 状态与恢复约定 |
|---|---|
| 结果尚未提交 | 保留原 guest 目的；若指令提前覆盖延迟记录，先用两条 `STP` 将旧记录写回 4 个 64 位字 |
| 只读源的内存 ALU 尚未读成功 | 先读入临时寄存器，不修改延迟记录 |
| 结果写入期间 | 按完成记录补齐未写目的再推进 PC；8/16 位保留其余位，32 位写入清零高 32 位 |
| 原子重试或完成 | 按捕获旧值与提交阶段恢复，不重复执行已提交内存修改 |
| 跨产物跳转 | 出口不写回，记录随 `x19–x22` 进入目标；目标产物从入口起视记录为已变化，首次需要旧记录前先写回，不依赖前驱留在 `Frame` 的旧副本 |

同一产物内仅在记录变化后写回，入口与分支合流处保守视为已变化；[跨产物恢复测试](../../../runtime/executor/rust/src/runtime/tests/native/flags.rs)覆盖出口与目标的每个可达原生指令点及真实内存写故障。

### 死标志省略（`SAFEFLAGS=1`）

编译器在区域内做标志活跃度分析：若一次标志写入在任意读取前必然被后续完整写入覆盖，则省略本次延迟记录更新。活跃度边界与原版 Box64 默认 `BOX64_DYNAREC_SAFEFLAGS=1` 一致：

| 位置 | 活跃度判定 |
|---|---|
| 普通访存（内存操作数 ALU、`PUSH`/`POP`、向量访存） | 不视为读取标志；访存故障时整条重做 |
| `RET`、间接 `JMP` 与离开区域的边 | 视为读取全部标志 |
| `CALL` | 仅当前一条直线指令写标志时视为读取全部标志，否则按调用约定视为标志已死 |
| 仅出口需要标志的 64 位 `ADD`/`SUB RSP, imm` | 不提交标志；区域内存在真实读取者时照常提交 |
| 计数可能为零的移位、`INC`/`DEC` 等部分写标志指令 | 不覆盖前一次完整写入 |

**信号边界**：在被省略的标志写入与下一次写入之间交付信号（含访存故障转成的 `SIGSEGV`/`SIGBUS`）时，信号帧里的 `RFLAGS` 可能保留更早的值；从故障点续跑时被省略标志在读取前必然被覆盖，计算结果不变。

## 允许部分进度的指令

| 指令或事件 | PC 与状态 |
|---|---|
| `REP` 两次迭代间的控制通知 | PC 仍指向 `REP`，计数与指针保留已完成迭代，恢复后继续剩余迭代 |
| `REPE`/`REPNE` 比较满足终止条件 | 提交最后一次比较后前进 PC，不重做比较 |
| `REPE`/`REPNE` `CMPS`/`SCAS` 访存故障 | 保留已推进的指针与计数，但 `RFLAGS` 恢复到本次 `REP` 入口（依据 Intel SDM，实现仅在实际访存点记录入口标志快照） |
| `FXSAVE`/`FXRSTOR` | 逐段提交内存或已读寄存器，后续故障保留本指令 PC，全部成功后推进 |
| 掩码向量存储 | 可保留已写入的活动元素，未启用元素不访存 |

状态保存与向量语义分别见[系统与 x87/FP 状态指令](x64-frontend.md#系统与-x87fp-状态指令)和[SIMD 向量数据路径](x64-frontend.md#simd-向量数据路径)。

## 信号处理的范围

- **独立信号栈与过滤**：执行线程登记独立信号栈，处理器仅拦截属于当前执行会话的同步故障与控制通知，其余信号沿原处置链转交。
- **零分配无锁移交**：线程身份由常驻 pthread key 查询；信号处理器内仅把定长 `NativeState` 写入当前会话栈槽并重定向回普通 Rust 栈，不分配内存、不取锁、不解码恢复表。
- **普通栈 LRU 解码**：回到普通 Rust 栈后，每线程经 64 项 LRU 缓存按需解码 L1 产物中的紧凑恢复表并重建现场；L1 Arena 整体回收时清空该 LRU。暂停与关闭流程见 [Hosted 执行](hosted.md#暂停入场与关闭)。
