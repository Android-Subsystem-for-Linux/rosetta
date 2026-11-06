# xta64 与跨 ISA 调用

[shim 概览](overview.md) · [代码生成](codegen.md) · [x64 前端](x64.md) · [精确恢复](recovery.md) · [运行时](hosted.md) · [xta64](xta64.md) · [分层成本](../results/shim.md)

x64 程序经 xta64 运行：Box64 的装载器、动态链接、wrapping、ABI、回调、信号与线程实现保持原样，所有 x64 与 A64 指令都由 shim 执行。本页说明两种 ISA 如何在同一原生调用内切换，以及 Box64 判为简单的 wrapper 如何被直接调用。构成与能力边界见 [shim 概览](overview.md#xta64-与-isa-切换)。

## 事件与切换

xta64 由 Box64 兼容层和 `src/gate.c` 组成。Box64 的 `mainobj` 保留 ELF、wrapping、ABI、回调、信号和线程职责；`Run` 只在 gate 中实现，Box64 的解释器/dynarec 不参与构建。它动态链接 A64 glibc，wrapped A64 库由 shim 的 A64 前端执行。

| 阶段 | 当前实现 |
|---|---|
| 进入 x64 | A64 `HLT #0x724` 是切换出口，`x0` 是 guest `x64emu_t*`，`x1` 是 bridge 登记，`x2` 是 Box64 的 x64 代码生成选项（见 [SSE 浮点](x64.md#x64-sse-浮点)）；按 bindgen 布局读取状态，Frame 保存当前 A64 gate 的 PC、SP、TLS、PSTATE 后切换 ISA |
| x64 syscall | 以 `Xta64Event::Syscall` 写回 `x64emu_t`，恢复 A64 gate，C 调用 Box64 的 `EmuX64Syscall`；不经过 shim 的 Rust syscall 表 |
| INT3/bridge | 已登记的简单 wrapper 由 shim 直接调用 A64 目标，见下文 [bridge 直接调用](#bridge-直接调用)；其余以 `Breakpoint` 返回，C 调用 Box64 `EmuInt3`。wrapped A64 函数和回调都在同一 executor 内经 A64 前端执行 |
| 软件异常 | `#GP/#DE/FP` 和未实现指令作为事件返回给 Box64 的 `EmitSignal`/`UnimpOpcode`；当前 Context 不完成，保留 token 继续执行 A64。运行期数据地址不检查，见[代码生成](x64.md#x64-部分寄存器与整数)，因此没有 `#SS` 事件 |
| 真实故障 | 原生取指/访存故障先 `Context.complete(Stop::Fault)` 交 Sentry，随后以 `Retry` 返回 gate；合法映射重试与 Box64 原生信号 handler 分开处理 |
| 返回 | 写回 `x64emu_t` 的架构状态，恢复 A64 gate 现场，以 `x0/x1` 返回事件；A64 的被调用方保存寄存器由 gate 的汇编 prologue/epilogue 保存 |

`x64emu_t` 的布局和 gate 类型分别由 bindgen/cbindgen 生成。`Frame` 只保存当前 gate 的 A64 恢复点，不建立第二个 x64 控制块；`Code.entries` 仍以 `(入口 PC, ISA)` 区分两种产物。

### 原生调用内的切换

A64 `HLT #0x724`、x64 SYSCALL 与 x64 INT3 这三类切换出口不回 Rust 运行循环。生成码把出口类型写入 Frame 后跳到 `Frame.gate`（`shim_gate_leave`），它与普通离场一样把全部寄存器存入 Frame，再在宿主栈上调用 `Gate::native`：

```mermaid
sequenceDiagram
    participant G as 生成码（旧 ISA）
    participant L as shim_gate_leave
    participant N as Gate::native
    participant T as 生成码（新 ISA）
    G->>L: 写 Frame.exit，br Frame.gate
    L->>L: 保存全部寄存器，恢复宿主 SP/x18/FPCR
    L->>N: (Frame, PSTATE, DIT 掩码)
    N->>N: 读写 x64emu_t，切换 Frame 的 ISA 与现场
    N-->>L: 新 ISA 跳转表中的目标入口
    L->>T: 按新 Frame 原路入场（含待处理检查）
```

| 条件 | 处理 |
|---|---|
| 切换成功且目标已在新 ISA 的跳转表中 | 在同一原生调用内入场目标，`Frame.tables` 按 ISA 保存两张表的根 |
| 切换成功但目标未准入 | Frame 已是新 ISA，出口改为 Fallthrough 回 Rust，按普通入场编译 |
| 有暂存 IC 行、`x64emu_t` 越出窗口或读写故障、出口不是切换类型 | 不切换，与普通离场相同；Hosted 在 Rust 中以同一 `Gate::enter/leave` 完成或报告错误 |
| 本段执行中到达控制通知 | 信号处理只置 pending，重新入场的待处理检查离场 |

`x64emu_t` 只在 `[0, 窗口大小)` 内经窗口直接复制，读用源码读取叶、写用 guest 写叶，真实 SEGV/BUS 由信号修正返回失败，不经过系统调用，也不取 AS 锁。入场方式只由 A64 目标的 DIT 决定：x64 入场时 DIT 取 RFLAGS 第 24 位（恒为 0），切回 A64 时按 Frame.flags 恢复 guest DIT，离场后的 PSTATE 按最终 ISA 合并。

对照 Box64：dynarec 在 SYSCALL 与 bridge 处把寄存器存入 `x64emu_t` 后直接 `call` 宿主函数，函数返回后重新装载，不离开生成码。shim 的 bridge 目标是 guest A64 代码，必须换成 A64 现场再经 A64 前端执行；通用 gate 每次往返两次整块转换 `x64emu_t` 并经过 xta64 的 `xta64_dispatch → EmuInt3 → x64Int3 → wrapper`，简单 wrapper 因此改走下面的直接调用。

### bridge 直接调用

Box64 ARM64 dynarec 对 `isSimpleWrapper(w) == 1` 的 bridge 不调用 wrapper，而是按 AAPCS64 直接调用目标函数（`call_n`）。shim 在 x64 INT3 出口做同样的事，目标是 guest A64 函数，所以调用期间切到 A64：

```mermaid
sequenceDiagram
    participant X as x64 生成码
    participant C as shim_bridge（调用）
    participant F as A64 目标（生成码）
    participant R as shim_bridge（返回）
    X->>C: CALL bridge，INT3 出口经 Frame.bridge
    C->>C: 核对签名与 wrapper 登记，x64 现场存入 A64 栈上的记录
    C->>F: x0..x5 = RDI..R9，LR = 返回点，查 A64 跳转表
    F->>R: RET 到 HLT #0x725，经 Frame.bridge
    R->>R: 从记录恢复 x64，RAX/RDX = x0/x1
    R->>X: 从 bridge 的 RET（C3）继续
```

| 环节 | 做法 |
|---|---|
| 分类 | xta64 每次走 INT3 慢路径时按 Box64 ARM64 的 `isSimpleWrapper` 清单分类该 wrapper 并写入 `Xta64Bridges`（gate 进入时由 x1 交给 shim），可直接调用的以原值登记、其余低位置 1，每种 wrapper 只分类一次。xta64 不构建 dynarec，Box64 CMake 不定义 `ARM64`，其 `isSimpleWrapper` 恒为 0，清单因此由 `xta64-bindings wrappers` 按 wrapper.c 的实际编译命令加 `-DARM64` 预处理得到。调用日志打开时不直接调用，与 Box64 相同 |
| 调用 | 运行时读取 bridge 字节（`CC 'S' 'C' w f C3`）与登记表；记录（384 字节，`X64BridgeRecord`）放在 A64 gate SP 之下，保存 SysV 被调用方保存的 GPR（RBX、RSP、RBP、R12–R15）、RFLAGS、FPCR/FPSR 与 FS/GS。SysV 的 XMM/YMM 全部由调用方保存，记录不保存向量寄存器（Box64 的 `call_n` 因寄存器缓存顺带保留了它们，正确的 x64 调用方不依赖这一点）。与 `call_n` 相同把 RSP/RBP 写回 `x64emu_t`，回调经 `RunFunctionWithEmu` 使用它们 |
| A64 期间 | A64 x19–x22 按 AAPCS64 由被调用方保持，正是 x64 的延迟标志记录。Frame 的 x64 会话状态（bridge 登记与 Box64 选项、`x64emu_t` 地址、gate 恢复点、x87/MMX、MXCSR，272 字节）留在 Frame，A64 Frame 的 `xta64` 非零即表示它仍在；只有它即将丢失时才存入记录：Context 交回 Sentry（Sentry 只保留 A64 架构现场）之前，或嵌套回调的 gate 进入之前（`Gate::park`） |
| 返回 | 返回点在 xta64 中执行 `HLT #0x725`；从记录恢复 x64，RAX/RDX 取 x0/x1，RCX、RSI、RDI、R8–R11 与 `call_n` 相同保持 A64 返回时的值，向量寄存器同样保持；会话已离开 Frame 时才从记录搬回。从 bridge 的 RET 继续，由它按 x64 语义弹出返回地址 |
| 回退 | 提交前任何条件不满足（未登记、签名不符、DIT 入场）或 guarded 段内的 SEGV/BUS，都按原 INT3 出口交给 gate；返回点有暂存 IC 行或记录不可读时回 Rust，由 `Gate::bridge_return` 以同一记录完成 |
| 控制通知 | 提交到跳入目标之间只置 pending；跳转前的检查窗口内到达时以 Fallthrough 离场，现场已在新 ISA 的寄存器中 |

longjmp 越过直接调用时，记录随 A64 栈帧一起被丢弃；guest 改写自己栈上的记录只影响自身。

成本（真机 951bc1ce0622、c0、release，LuaJIT x64 binary-trees 16）：通用 gate 下切换路径约占 35%（`x64emu_t` 整块读 7.7%、写 3.6%、转换与入退场其余部分），29M 次 bridge 中 memset 一项占 99.99%。直接调用后同一程序 30.5 s → 16.9 s，两段 bridge 汇编合计约 9%（约 55 ns/次），其余为生成码。
