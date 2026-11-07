# 精确恢复

[shim 概览](overview.md) · [代码生成](codegen.md) · [x64 前端](x64.md) · [精确恢复](recovery.md) · [运行时](hosted.md) · [xta64](xta64.md) · [分层成本](../results/shim.md)

生成码在任何原生指令上被同步故障或控制通知打断时，shim 都能重建出一个合法的 guest 架构现场：要么是本条指令还没开始，要么是它已经完整提交。本页说明恢复记录记什么、各类指令的提交边界在哪里，以及 x64 延迟标志与 REP 字符串的特殊规则。

## 精确异常与恢复

每个原生 PC 区间指向一份恢复记录：逻辑 PC 与只记录偏离入口契约的寄存器位置（借用寄存器、临时结果、未提交的写回）。恢复器从信号现场与入口 Frame 重建完整架构状态：

- 访存成功后立即进入下一条 guest PC 的恢复阶段，不为补齐结果重读 guest 内存；同步 Data Abort 恢复基址与索引别名，其余 load 目的按架构为 UNKNOWN。
- 纯整数操作的前导指令中被打断时，从未覆盖的输入完成该操作；不适用于访存、原子或可故障操作。
- A64 未覆盖的 SP 恒为硬件 SP 减 B。
- 真实故障保留内核的完整 siginfo 与 ESR，只把故障地址换算成 guest 地址；软件构造的异常（未实现特性的 SIGILL 等）不伪造 ESR 或原生 PC。

入口 Frame 只等于片段首条指令开始时的状态。x64 片段中后面的指令被打断时，恢复按下表取值，不从 Frame 读取片段内可能已改变的 guest 值：

| 状态 | 未提交（恢复到本指令 PC） | 结果写入期间 |
|---|---|---|
| GPR | 原生寄存器：结果写入前不改写任何 guest GPR | 前滚到下一条 PC，未写的目的从结果寄存器读取；8/16 位保留其余位，32 位零扩展 |
| 延迟标志记录 | 指令若在提交前改写 x19–x22，其恢复点读 Frame.deferred；片段内记录变化后，这类指令之前用两条 STP 写回。只作源操作数的内存 ALU 先把内存读入 x24，读取成功前不触及 x19–x22，不需要写回 | x19–x22 中已完整的新记录 |
| 原子完成记录 | 输入取自原生寄存器与 Frame.deferred；写回失败的重试点只改回本指令 PC | 同左，按旧值计算目的与新记录 |

写回只在记录确有变化时发生：入场时 x19–x22 与 Frame.deferred 相同，片段内的分支目标保守地视为已变化。

[跨产物恢复测试](../../shim/src/runtime/tests/native/flags.rs)覆盖出口与目标指令的每个可达原生字，以及目标内存 ALU 的真实写故障；前驱先建立与入口 RFLAGS 不同的延迟记录，再由 ADC、INC、ROL 与零/非零计数移位消费，核对完整寄存器和架构标志。

**标志已死的写入不进入记录。** 编译时对整个区域做一次标志活跃性分析：一次算术写入覆盖的标志若在区域内的下一次完整写入之前没有任何读取（含条件、SETcc、CMOVcc、ADC/SBB、PUSHF），该指令只计算目的，不写 x19–x22、也不写回 Frame.deferred；块出口与任何可能故障的访存指令视为读取全部标志，因此它们之前的最后一次写入仍保留记录。只有每次执行都必然写入的位才算覆盖：CL 计数（可能为零）的移位、旋转与 SHLD/SHRD 不覆盖更早的写入，旋转保留的 PF/AF/ZF/SF 原样穿过。省略的形态包括寄存器形式的 ADD/SUB/AND/OR/XOR/CMP/TEST、INC/DEC/NEG、SHL/SHR/SAR 与 ROL/ROR。省略后，恢复点上的寄存器与内存仍然精确；RFLAGS 在“这次写入之后、下一次写入之前”的原生字上可能是更早一次写入的值。该值不会在恢复点之后被读取，续跑行为不变；只有此时投递给 guest 的异步信号帧可能带上更早的 RFLAGS。Box64 对同类序列也不保留中间标志。设备用例与 `tests/x64_flags_liveness.rs` 覆盖省略形态、故障前强制保留、INC 保留 CF 与出口交付。

REP 字符串指令在两次迭代之间收到控制通知时恢复到 REP 本身的 PC，RCX、RSI/RDI 与 CMPS/SCAS 的 RFLAGS 是已完成迭代的结果；重新执行继续剩余迭代，计数为零时直接结束。REPE/REPNE 在提交一次迭代以前先判定是否终止，终止的那次迭代提交后恢复到下一条 PC，不会因重新执行而多比较一次。与 [QEMU 的 REP 循环](https://github.com/qemu/qemu/blob/v10.1.0/target/i386/tcg/translate.c) 相同，恢复 PC 与剩余计数共同决定续跑位置。

REPE/REPNE CMPS/SCAS 的**访存故障**有不同的 flags 规则：[Intel 指令手册的 REP 条目](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2b-manual.pdf) 要求保留已推进的指针与计数，但将 RFLAGS 回退到本次指令入口。生成码在入口用 x19 保存 Frame.flags，Frame.deferred 保留入口算术记录；后续迭代只更新当前 flags，tag 为零时其余延迟记录字不再有架构意义。恢复记录只在 REP 的实际访存点标明该快照：SEGV/BUS 使用入口 flags，BRK 与控制通知使用当前迭代 flags，不通过 ESR 是否存在来猜测恢复原因。没有每迭代的完整现场副本，也不改变 A64 的执行热路径。

执行线程首次登记时安装进程级处置：只处理落在本线程当前 Artifact 内的同步故障和控制通知，其余信号（含 `kill`、排队信号）原样转交原处置链。线程身份由常驻 pthread key 查找，信号处理不分配、不取锁。
