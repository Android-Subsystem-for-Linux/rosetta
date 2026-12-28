# 故障与中断恢复

[文档目录](../../README.md) · [shim 概览](overview.md) · [代码生成](codegen.md) · [Hosted 执行](hosted.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/`

一条 guest 指令可能展开为多条 A64 指令。发生硬件故障或控制通知时，shim 按实际原生 PC 重建 guest 寄存器、逻辑 PC 与已提交副作用。普通指令恢复到执行前或完成后，REP、状态保存和掩码写入按明确规则保留部分进度。

## 精确异常与恢复

恢复记录把每段原生 PC 映射到逻辑 PC，以及偏离入口契约的值所在位置（借用寄存器、临时结果、尚未提交的写回）。`Frame` 仅是进入产物时的快照，恢复时不得用它覆盖片段内已更新的 guest 值。

```mermaid
flowchart TB
    F["同步硬件故障或异步控制通知"] --> P["按原生宿主 PC 定位产物与紧凑恢复记录"]
    P --> S["从信号 ucontext、Frame 与临时寄存器取值"]
    S --> C{"当前指令副作用提交阶段"}
    C -->|"尚未提交"| I["回退至本指令 PC<br/>恢复旧状态"]
    C -->|"已经提交"| N["推进至下一指令 PC<br/>保留新状态"]
    C -->|"允许部分进度"| R["按 REP / 掩码规则<br/>保留已完成进度"]
```

| 情况 | 恢复依据 |
|---|---|
| 整数访存读取成功 | 整数二元 ALU 与 `CMOV` 使用已捕获的读出值完成结果，不重读 guest 内存 |
| 纯整数计算中断 | 可从尚未覆盖的输入补完计算；该规则不用于会故障的访存或原子操作 |
| SIMD / 向量与多状态提交 | `SIMD`、`DIV`、`x87`、`FXRSTOR` 与 256 位 VEX 在提交架构状态前（含读访存之后）遇异步通知一律按原指令 PC 重启；涉及多状态提交（向量/GPR/RFLAGS + `MXCSR`）时，仅在全部结果于临时寄存器算完后登记零数学纯提交记录（`FpResult`、`ToInteger`、`FlagsAndStatus`），避免留下半提交状态 |
| 冷路径 Rust Helper | x87、`PCMP*STR*`、标量 SHA、128÷64 长除法、`PDEP`/`PEXT` 与 `CPUID` 经专用跳板执行，guest 访存全部留在 Arena，异步通知受窗口保护，详见[冷路径 Rust Helper 跳板与信号中止](#冷路径-rust-helper-跳板与信号中止) |
| 常数直接写目的 | 立即数 `MOV`、`ADR`/`ADRP` 与区域内 `BL` 的 `LR` 以多条 `MOVZ`/`MOVK` 直写目的；序列开头登记“已完成且目的为该常数”（guest PC 常数随产物重定位），中途打断直接提交完整常数并推进 PC |
| A64 `SP` | 未另行覆盖时等于硬件 `SP` 减窗口基址 `B`；Soft-MMU 前/后索引写回使用 `Location::DisplacedSp(delta)` 或位移绑定，绝不引用 `Location::GuestAddress(16)` |
| 真实同步故障 | 保留宿主 `siginfo` 与 `ESR`，仅换算故障地址；A64 load 的 `UNKNOWN` 目的按架构规则处理 |
| 软件异常 | 按已实现的 guest 规则生成，不伪造 `ESR` 或宿主 PC |

`siginfo` 是内核交付的信号信息，`ESR` 是 A64 异常原因寄存器。保留这些真实信息不等同于完整 x86/x64 Linux 信号 ABI；x86/x64 load 的旧目标保护见[访存](codegen.md#访存)。

### 冷路径 Rust Helper 跳板与信号中止

复杂冷路径指令由无 `unsafe`、无分配、不访客体内存的纯 Rust Helper 实现，与 Arena 之间遵守三项契约：

- **访存留在 Arena**：所有客体读写在 Arena 生成码内完成。例如 `FSTP`/`FISTP`/`FISTTP` 先写入 guest 内存并确认不故障，随后才提交弹栈与状态字。
- **位置无关跳板**：调用点发射 `ADR x16, =>ret; MOV w26, #id; LDR x17, [x28, #HELPERS]; BR x17`（不改写 `x18`/`x29`/`x30`），使 L2 持久缓存 `SHC3` 保持位置无关。`shim_helper_trampoline` 保存 `x0–x15`、`x19–x26`、`x29`/`x30`（`x27`/`x28` 由 AAPCS64 callee-save 保持）、`q0–q16`、`NZCV` 与 `FPCR`/`FPSR`，切回宿主 `x18` 与 `FPCR` 后调用纯 Rust Helper。
- **异步信号中止窗口**：异步通知落入 Helper 内部时仅置粘滞 `slot.pending`，不中断纯 Rust 计算。Helper 返回至登记在 `asm::bridge_abort` 的 `shim_helper_window` 检查该标记（通知恰落入窗口时由信号处理器直接重定向），若非零则跳往 `shim_helper_abort`，写回精确 Arena 续点并按续点恢复表离场。

### 16 KiB Soft-MMU 陷阱、单步暂存页与 AliasPool 恢复

在 16 KiB 宿主子页虚拟化模式下，恢复层额外处理四类信号与执行上下文，全程不维护多对一 `alias_va -> guest_va` 反表：

- **专用冷退场 `BRK` 陷阱**：`.Lslow`/`.Lslow_oob` 发射 1 字 `BRK #0x7000..#0x7005`（依次对应 `SlowRead`、`SlowWrite`、`OobRead`、`OobWrite`、`CacheRead`、`CacheWrite`），并附带 `StatePoint { memory: true }` 与 `x16 = guest_ea`。`signal/recovery.rs` 仅在 `signal == SIGTRAP && point.memory == true` 时将其解码为 `NativeOutcome::SoftMmuTrap` 回 Rust 懒建槽、补齐权限或合成精确数据中止，不与 guest 自身 `BRK` 混淆。
- **跨 4 KiB 跳板异步中止**：`shim_soft_mmu_trampoline` 在还原全部 guest 寄存器与 `NZCV` 后进入 `shim_soft_mmu_window` 检查待处理通知；命中时跳往 `shim_soft_mmu_abort` 将最终续点（`.Lret + 0` 未提交故障点或 `.Lret + 4` 已提交续点）置入 `x16` 并执行 `BRK #0x7007`，信号处理器按 `active.owner(native.gpr[16])` 精确恢复对应点。
- **每线程 16 KiB 单步暂存页（`SingleStepScratch`）**：冷混合页故障与截断文件精确地址重演使用每线程独立双映射 16 KiB 可执行页（`ActiveOwner::Single`，支持 `atomic_resume` 与完整闭合 A64 独占区），不消耗 24 MiB L1 Arena。单步产物以 `SoftMmuMode::SingleStep` 编译，无条件保存 `Frame.soft_mmu_ea`。
- **`AliasPool` 故障无反表恢复与 `ESR.CM` 区分**：因 `AliasKey` 按物理底层去重，多个客体 VA 可共享同一别名槽，反表无解。当硬件故障地址落入 `AliasPool` 区间时：
  - `SIGSEGV`（仅来自并发淘汰/隔离队列竞态）：不交付 Sentry，返回 `NativeOutcome::AliasRetry` 回恢复后的 `Frame.pc` 重查平坦 PTE；
  - `SIGBUS`（极冷截断文件 EOF）：返回 `NativeOutcome::AliasBusRetry`，通过 `SingleStepScratch` 重演该指令并以 `Frame.soft_mmu_ea` 交付比特精确的 `si_addr`。
  - ARMv8 对全部缓存维护中止（含只读 `IC IVAU`/`DC CVAU`）均同时置位 `ESR.CM`（bit 8）与 `ESR.WnR`（bit 6）：`code_write()` 强制校验 `ESR.CM == 0` 防止误解代码写监视；落在可写监视页上的 `DC CIVAC` 经可写别名执行 `shim_dc_civac` 而不解除监视。

## x64 的延迟标志

以下延迟标志、写回与死标志省略契约同时适用于 32 位 `Isa::X86` 与 64 位 `Isa::X64`。多数算术指令先将左右输入、结果及运算类型/位宽共 4 个 64 位字保存在 `x19–x22`，直到条件消费或出口时再物化 `RFLAGS`。`Frame.deferred` 仅在需要旧记录的指令前以及离场回 Rust 时写回，产物之间衔接不要求与内存副本一致。生产/消费对的原生标志融合与死标志代码生成见 [x86 / x64 前端](x64-frontend.md#延迟标志与原生标志融合)。

| 阶段 | 使用哪份状态 |
|---|---|
| 结果尚未提交 | 保留原 guest 目的；若指令提前覆盖延迟记录，先用两条 `STP` 将旧记录写回 4 个 64 位字 |
| 只读源的内存 ALU 尚未读成功 | 先读取到临时寄存器，不修改延迟记录 |
| 结果写入期间 | 按完成记录补齐未写目的再推进 PC；8/16 位保留其余位，32 位写入清零高 32 位 |
| 原子重试或完成 | 按捕获的旧值与提交阶段恢复，不重复执行已提交的内存修改 |
| 跨产物跳转 | 出口不写回，记录随 `x19–x22` 进入目标；目标产物从入口起视记录为已变化，首次需要旧记录前先写回，不依赖前驱留在 `Frame` 的旧副本 |

同一产物内仅在记录变化后写回，入口与分支合流处保守视为已变化。[跨产物恢复测试](../../../runtime/executor/rust/src/runtime/tests/native/flags.rs)覆盖出口与目标的每个可达原生指令点及真实内存写故障。

### 死标志省略（SAFEFLAGS=1）

编译器在区域内做标志活跃度分析：若一次标志写入在任意读取前必然被后续完整写入覆盖，则省略本次延迟记录更新。活跃度边界与原版 Box64 默认 `BOX64_DYNAREC_SAFEFLAGS=1` 一致：

| 位置 | 活跃度判定 |
|---|---|
| 普通访存（含内存操作数 ALU、`PUSH`/`POP`、向量访存） | 不视为读取标志；访存故障时整条重做 |
| `RET`、间接 `JMP` 与离开区域的边 | 视为读取全部标志 |
| `CALL` | 仅当前一条直线指令写标志时视为读取全部标志，否则按调用约定视为标志已死 |
| 仅出口需要标志的 64 位 `ADD`/`SUB RSP, imm` | 不提交标志；区域内存在真实读取者时照常提交 |
| 计数可能为零的移位、`INC`/`DEC` 等部分写标志指令 | 不覆盖前一次完整写入 |

该规则保持续跑所需的寄存器、内存与标志语义，但存在明确信号边界：在被省略的标志写入与下一次写入之间交付信号（含访存故障转成的 `SIGSEGV`/`SIGBUS`）时，信号帧里的 `RFLAGS` 可能仍保留更早的值；若从故障点续跑，被省略标志在读取前必然被覆盖，计算结果不变。手写汇编跨非相邻指令经 `CALL` 传标志、或读取 `RET` 前栈调整标志的行为与 Box64 默认配置一致。具体死标志指令精简发射见 [x86 / x64 前端](x64-frontend.md#延迟标志与原生标志融合)。

## 允许部分进度的指令

| 指令或事件 | PC 与状态 |
|---|---|
| `REP` 两次迭代之间的控制通知 | PC 仍指向 `REP`，计数与指针保留已完成迭代，恢复后继续剩余迭代 |
| `REPE`/`REPNE` 比较满足终止条件 | 提交最后一次比较后前进 PC，避免重做一次比较 |
| `REPE`/`REPNE` `CMPS`/`SCAS` 访存故障 | 保留已推进的指针与计数，但 `RFLAGS` 恢复到本次 `REP` 入口，规则异于控制通知 |
| `FXSAVE`/`FXRSTOR` | 逐段提交内存或已读寄存器，后续故障保留本指令 PC，全部成功后推进 |
| 掩码向量存储 | 可保留已写入的活动元素，未启用元素不访存 |

`REP` 故障规则依据 [Intel 指令手册](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2b-manual.pdf)，实现仅在实际访存点记录入口标志快照。状态保存与向量语义分别见[系统与 x87/FP 状态指令](x64-frontend.md#系统与-x87fp-状态指令)和[SIMD 向量数据路径](x64-frontend.md#simd-向量数据路径)。

## 信号处理的范围

- **独立信号栈与过滤**：执行线程登记独立信号栈，处理器仅拦截属于当前执行会话的同步故障与控制通知，其余信号沿原处置链转交。
- **零分配无锁移交**：线程身份由常驻 pthread key 查询；信号处理中仅把定长 `NativeState` 写入当前会话栈槽并重定向回普通 Rust 栈，不分配内存、不取锁、不解码恢复表。
- **普通栈 LRU 解码**：回到普通 Rust 栈后，每线程通过 64 项 LRU 缓存按需解码 L1 产物中的紧凑恢复表并重建现场；L1 代码区整体回收时清空该 LRU。暂停与关闭流程见[Hosted 执行](hosted.md#暂停入场与关闭)。
