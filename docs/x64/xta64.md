# xta64 与跨 ISA 调用

[Box64 兼容层](box64.md) · [/dev/shim 执行接口](execution-device.md) · [shim 概览](../shim/overview.md) · [x64 前端](../shim/x64/overview.md) · [精确恢复](../shim/recovery.md) · [分层成本](../results/shim.md) · [术语表](../guide/glossary.md)

**x64 程序经 xta64 运行：Box64 的装载器、动态链接、wrapping、ABI、回调、信号与线程实现保持原样，所有 x64 与 A64 指令都由 shim 执行。** xta64 是一个普通的 A64 程序，通过 [/dev/shim 执行接口](execution-device.md)进入 x64。本页说明 xta64 怎样使用这个接口，以及 shim 怎样在同一原生调用内完成切换和直接调用。兼容层的资源与装载见 [Box64 兼容层](box64.md)。

## xta64 的执行循环

xta64 是顶层 Rust crate，与 shim 同属根 Cargo workspace。Box64 兼容层（`mainobj`）仍由 Box64 的 CMakeLists 构建，Box64 的解释器与 dynarec 不参与；xta64 自己的执行入口、浮点转换、bridge 登记与信号同步在 `xta64/src` 中用 Rust 实现，并编译为静态库与 Box64 的 `mainobj` 链接；进程入口仍是 Box64 的 C `main`，`Run` 等导出由 Box64 调用。与 Box64 的类型和函数由 bindgen 从其真实头文件与翻译单元生成，Rust 导出的 C 符号由 cbindgen 生成签名头，并在 Box64 的编译单元里编译核对；信号包装的签名同时由 `xta64/interop` 的声明和 bindgen 从 Box64 定义生成的声明约束。Box64 唯一的执行入口 `Run` 在 `run.rs` 中实现：

```mermaid
flowchart LR
    A["Run(emu)"] --> B["首次：open /dev/shim<br/>ioctl + mmap"]
    B --> C["导入 x87/MMX/MXCSR"]
    C --> D["enter(state)"]
    D --> E["导出 x87/MMX/MXCSR"]
    E --> F{"事件"}
    F -->|Syscall| G["EmuX64Syscall"]
    F -->|Breakpoint| H["EmuInt3：wrapper 或信号"]
    F -->|异常/未实现| I["EmitSignal / UnimpOpcode"]
    G --> C
    H --> C
    I --> C
```

| 环节 | 做法 |
|---|---|
| 准备 | 进程首次调用 `Run` 时打开 `/dev/shim`，以 Box64 已解析的 `BOX64_DYNAREC_FASTNAN`/`FASTROUND` 作为 `nan_mode`/`round_mode`，并登记直接调用缓存；映射在地址空间存续期间有效，fork 的子进程继承 |
| 状态 | 公开寄存器视图直接指向 `x64emu_t` 的 `regs` 起始处（GPR、RFLAGS、RIP、XMM、YMM 的布局与公开结构一致，由 Rust 的 `offset_of!` 编译期断言保证），段基址视图指向 `segs_offs[_FS]`；x87/MMX/MXCSR 的表示不同，每次进入前导入、返回后导出 |
| 事件 | 按 Box64 解释器 `Run` 对同一事件的处理交回兼容层；进入前 `CHECK_FLAGS` 物化 RFLAGS |
| 嵌套 | 回调与 x64 信号处理器再次调用 `Run`，各自有一份执行状态，按线程连成栈 |

### 浮点状态与信号

Box64 按物理槽把 x87 寄存器存成 double，`fpu_ld` 缓存最近一次的 80 位原值；公开状态按 ST(i) 保存 80 位值。转换只用整数运算并按就近偶数舍入：xta64 运行在 guest 的 A64 FPCR 下，转换不能受其舍入模式影响，也不能改写 FPSR 的累积标志。Box64 不保存的 FOP、FIP/FDP 与选择子在公开状态中跨事件保留。

shim 交付信号时 A64 PC 位于 enter 的返回点，此时公开状态已写回，但 Box64 的 x87 字段可能还没导出。xta64 因此包装 Box64 的两个信号处理器（`signals.rs`）：本线程最内层的执行状态处于“导入完成到导出完成”之间时，先导出再调用 Box64 的处理器。导出只读公开状态、只写 `x64emu_t`，打断导出本身的信号重做得到同样结果；Box64 处理器返回时恢复它保存的 `x64emu_t`。

包装不改动只读的 Box64 源码：构建时对 `signals.c` 和 `tools/bridge.c` 强制包含 `xta64/interop` 下的改名头文件，用函数式宏改名处理器与 `FreeBridge` 的定义；取地址的用法和其他翻译单元的调用于是指向 xta64 的同名包装。

## 原生调用内的切换

enter 的入口、x64 SYSCALL 与 x64 INT3 这三类切换出口不回 Rust 运行循环。生成码把出口类型写入 Frame 后跳到 `Frame.gate`（`shim_gate_leave`），它与普通离场一样把全部寄存器存入 Frame，再在宿主栈上调用 `Gate::native`：

```mermaid
sequenceDiagram
    participant G as 生成码（旧 ISA）
    participant L as shim_gate_leave
    participant N as Gate::native
    participant T as 生成码（新 ISA）
    G->>L: 写 Frame.exit，br Frame.gate
    L->>L: 保存全部寄存器，恢复宿主 SP/x18/FPCR
    L->>N: (Frame, PSTATE, DIT 掩码)
    N->>N: 读写公开状态，切换 Frame 的 ISA 与现场
    N-->>L: 新 ISA 跳转表中的目标入口
    L->>T: 按新 Frame 原路入场（含待处理检查）
```

| 阶段 | 做法 |
|---|---|
| 进入 | 入口产物把映像的返回点与直接调用缓存地址写入 Frame，按 `x0` 读入三段公开状态；`Frame.execution` 保存调用方的 LR、SP、TLS、PSTATE、FPCR/FPSR、x18–x29 与 D8–D15，再切换为 x64 现场 |
| 返回 | 物化 RFLAGS，写回三段公开状态，按 AAPCS64 恢复调用方，以 `x0/x1` 返回事件 |
| 目标未准入 | Frame 已是新 ISA，出口改为 Fallthrough 回 Rust，按普通入场编译 |
| 有暂存 IC 行、状态越出窗口或读写故障 | 不切换，与普通离场相同；Hosted 在 Rust 中以同一 `Gate` 完成或报告错误 |
| 控制通知 | 信号处理只置 pending，重新入场的待处理检查离场 |
| 中断恢复 | 入口在提交前被打断时从入口本身重试；不能按 Frame 中已写入的 LR 恢复，否则会跳过这次调用 |

公开状态只在 `[0, 窗口大小)` 内经窗口直接复制：读用源码读取叶、写用 guest 写叶，真实 SEGV/BUS 由信号修正返回失败，不经过系统调用，也不取地址空间锁。入场方式只由 A64 目标的 DIT 决定：x64 入场时 DIT 取 RFLAGS 第 24 位（恒为 0），切回 A64 时按 Frame.flags 恢复 guest DIT。

x64 只能经 enter 进入，所以 Hosted 在编译入口时按映像配置选定 x64 编译条件；executor 复用给配置不同的地址空间时撤销全部 x64 产物。入口产物不进入持久缓存：它的身份来自映射，而不是源码字节。

对照 Box64：dynarec 在 SYSCALL 与 bridge 处把寄存器存入 `x64emu_t` 后直接 `call` 宿主函数，函数返回后重新装载，不离开生成码。shim 的 bridge 目标是 guest A64 代码，必须换成 A64 现场再经 A64 前端执行；通用路径每次往返两次复制公开状态并经过 `EmuInt3 → x64Int3 → wrapper`，简单 wrapper 因此改走下面的直接调用。

## bridge 直接调用

Box64 ARM64 dynarec 对 `isSimpleWrapper(w)` 非 0 的 bridge 不调用 wrapper，而是按 AAPCS64 直接调用目标函数（`call_n`；取值 1 只有整数/指针参数，其余取值另有 XMM 参数或在 XMM0 返回）。xta64 把这类 bridge 登记到[公开的直接调用缓存](execution-device.md#直接调用-a64-函数)，shim 在 x64 INT3 出口命中缓存时做同样的事：

```mermaid
sequenceDiagram
    participant X as x64 生成码
    participant C as shim_bridge（调用）
    participant F as A64 目标（生成码）
    participant R as shim_bridge（返回）
    X->>C: CALL bridge，INT3 出口经 Frame.bridge 进入调用段
    C->>C: 查缓存（编译期已折叠条目时跳过），将 x64 现场记入 A64 栈
    C->>F: 转换参数、LR 指向映像返回点、经查找缓存或 A64 跳转表找到入口
    F->>R: RET 到映像返回点，其出口进入固定偏移处的返回段
    R->>R: 恢复 x64，转换返回值
    R->>X: 直接完成缓存的续点（bridge 的 RET），回到 x64 调用方
```

| 环节 | 做法 |
|---|---|
| 登记 | xta64 在 INT3 慢路径首次遇到 bridge 时，按 Box64 ARM64 的 `isSimpleWrapper` 清单判断 wrapper，可直接调用的登记“INT3 地址 → 目标函数 → bridge 的 RET”。清单两千多项按地址排序后二分查找：不能登记的 bridge 每次调用都经过这里。xta64 不构建 dynarec，Box64 CMake 不定义 `ARM64`，清单由 `xta64/build.rs` 按 wrapper.c 的实际编译命令加 `-DARM64` 预处理得到。调用日志打开时不登记，与 Box64 相同；卸载库的 `FreeBridge` 先清空缓存 |
| 调用 | 记录（544 字节，`ExecutionBridgeRecord`）放在调用方 SP 之下，保存 SysV 被调用方保存的 GPR（RBX、RSP、RBP、R12–R15）、RFLAGS、FPCR 与 FS/GS。SysV 的 XMM/YMM 全部由调用方保存，记录不保存向量寄存器。与 `call_n` 相同把 RSP/RBP/RIP 写回公开寄存器，回调经 `RunFunctionWithEmu` 使用它们。Frame.flags 换回调用方的 PSTATE，硬件 NZCV 不改写：AAPCS64 在函数入口不约定它的值 |
| 浮点环境 | 目标函数在调用方（enter 时）的 FPCR 下运行，返回时恢复 x64 的 FPCR；两者相同时不写寄存器。FPSR 与 `call_n` 相同两侧共用，不保存也不切换：x64 不读取它（STMXCSR 取 MXCSR，[精确路径](../shim/x64/floating-point.md)先清累计位），A64 函数看到的累计位可能来自 x64 的快速路径，返回后的累计位留给 x64。读写 FPSR 都要等在途浮点指令完成，原来每次往返两读写四次，是 SQLite speedtest1 中 bridge 耗时的约一半 |
| A64 期间 | A64 x19–x22 按 AAPCS64 由被调用方保持，正是 x64 的延迟标志记录。外层调用（`Frame.execution` 与 x87/MXCSR）留在 Frame，A64 Frame 的 `execution.state.registers` 非零即表示它仍在；只有它即将丢失时才存入记录：Context 交回 Sentry（Sentry 只保留 A64 架构现场）之前，或嵌套回调的 enter 之前（`Gate::park`） |
| 返回 | 从记录恢复 x64，RAX/RDX 取 x0/x1，RCX、RSI、RDI、R8–R11 与 `call_n` 相同保持 A64 返回时的值。续点是 bridge 的 RET，返回点在提交前读出 x64 栈顶的返回地址，提交时弹出它并直接查找调用方的入口，不再经过续点的产物；返回地址不低于 2^47 时停在续点，由那里的 RET 照常执行（非 canonical 时报告 #GP），读取故障按回退处理；外层调用已离开 Frame 时，先触及三段公开状态的首尾页并写回原字节，确认能写回状态后才从记录搬回 |
| 出口 | 单字节 INT3 只把自己的地址留在 X23，映像返回点只写 Frame.pc，都不写出口类型，经 Frame.bridge 跳到调用段或其后固定偏移（`Frame::BRIDGE_RETURN`）的返回段，不按 Frame.isa 分派；命中时两段也不写 Frame.pc 与出口类型，只有离场的路径按原出口写出。带前缀的 INT3 直接交给 gate |
| 编译期折叠 | 只有一条 INT3 的产物在编译时按汇编的探测顺序读缓存槽，[折叠](../shim/coherence.md#折叠的-guest-数据)为产物常数：已登记时三条 LDR（literal）把 INT3 地址、A64 目标与续点放进 X23/X25/X26，从调用段的固定偏移 `Frame::BRIDGE_DIRECT` 进入，跳过探测（10 条指令）；没有条目时仍从调用段起点查缓存。探测过的槽所在页去写，登记、清除条目的写入使 INT3 按缓存的当前内容重编：首次调用时 bridge 尚未登记，登记后的下一次调用即是折叠的产物。PLT 的 `JMP [RIP+disp]` 同样按 GOT 中的值折叠为常数出口。speedtest1（真机 c0，release，`simpleperf stat` 用户态）每次往返少约 14 条指令，总指令数 −1.8% |
| 回退 | 提交前任何条件不满足（缓存未命中）或 guarded 段内的 SEGV/BUS，都按原 INT3 出口交给 gate；DIT 托管的入场在入场时把 Frame.bridge 换成布局相同（三个入口都在同样的偏移）、只走 gate/Rust 的入口，往返本身不再比较离场入口；返回点有暂存 IC 行、记录不可读或公开状态页不可写时回 Rust。`Gate::bridge_return` 在改变 ISA 前定位缺页，保留 A64 返回点和寄存器，由现有 Sentry 缺页路径建立映射后重试；代码写保护仍由执行端解除 |
| 控制通知 | 提交到跳入目标之间只置 pending；跳转前的检查窗口内到达时以 Fallthrough 离场，现场已在新 ISA 的寄存器中 |
| 入口查找 | A64 目标与 x64 返回地址的入口与生成码的动态出口一样，先查执行线程的[查找缓存](../shim/coherence.md#原生分派与发布同步)，不中再查表并写回。两次查表落在很大的稀疏叶上，缓存把常用目标集中在少数页内 |

longjmp 越过直接调用时，记录随 A64 栈帧一起被丢弃；guest 改写自己栈上的记录只影响自身。

[checkpoint 恢复](../runtime/checkpoint.md)只装回内核与 guest 内存，executor 的映射仍按需建立。A64 库函数可以从保存的栈记录直接返回 x64，而无需先访问公开寄存器所在的页；因此返回时的触页必须先于 ISA 切换，否则随后任何 x64 出口都可能因无法写回公开状态而无法交回 Sentry。只在外层调用已离开 Frame 时触页，连续原生直接调用保持原路径。

构建与设备工具见 [xta64/tools](../../xta64/tools/README.md)。完整程序的当前性能见[执行成本](../results/shim.md)。
