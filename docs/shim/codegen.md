# 代码生成：寄存器、访存与控制流

[shim 概览](overview.md) · [代码生成](codegen.md) · [x64 前端](x64.md) · [精确恢复](recovery.md) · [运行时](hosted.md) · [xta64](xta64.md) · [分层成本](../results/shim.md)

shim 的 A64 与 x64 前端共用一个 A64 后端。本页回答后端生成的代码长什么样：guest 寄存器放在哪里、guest 地址如何平移、TPIDR 与 SVC 如何虚拟化、跨产物的控制流如何衔接。x64 指令的具体展开见 [x64 前端](x64.md)，故障与通知时的现场重建见[精确恢复](recovery.md)。

| 虚拟化 | 做法 |
|---|---|
| guest 地址 | 加窗口基址 x27 后直接访存，不做逐访存检查；窗口两端保护页报告越界 |
| TPIDR_EL0 / guest TLS | 读写 Frame 中的线程私有槽，热产物中驻留在空闲 GPR |
| A64 SVC | 离开生成码，由 Sentry 处理 Linux 系统调用 |
| x64 SYSCALL | 先经 xta64 转换 x64 调用约定，再走 A64 系统调用路径 |

```mermaid
flowchart LR
    I["guest 指令"] --> D["译码与区域分析"]
    D --> V["地址、寄存器与系统指令适配"]
    V --> A["A64 机器码与恢复记录"]
    A --> E["原生执行"]
    E -->|故障或通知| R["按恢复记录重建 guest 现场"]
```

Frame 是保存 guest 现场的结构；GPR 是通用寄存器，PC 是指令地址，TLS 是线程局部存储。NZCV 保存 A64 的负数、零、进位和溢出标志；Q 寄存器保存向量。更多缩写见[术语表](../guide/glossary.md)。

## 寄存器契约

下表为 A64 契约。x64 的 16 个 GPR 常驻 x0–x15，RSP 为 x4；x16/x17 为临时寄存器，x27/x28 仍为窗口基址和 Frame，硬件 SP 保留宿主栈。x19–x22 只保存一份延迟标志记录：左右操作数、结果与运算类型/宽度；标志在被下一次完整写入覆盖前没有读取者时，这次写入不进入记录（见[精确恢复](recovery.md#精确异常与恢复)）。它们不是 x64 的 guest 寄存器。

| 寄存器 | 内容 |
|---|---|
| x0–x15、x19–x26、x29、x30 | 同号 guest GPR，常驻硬件 |
| x16、x17 | 后端临时寄存器；guest x16/x17 的值在 Frame |
| x18 | Android 平台寄存器（ShadowCallStack），保持宿主值；guest x18 在 Frame |
| x27 | 地址窗口基址 B：guest 地址 G 的宿主地址为 B + G。B 按 32 字节对齐 |
| x28 | 当前 Frame |
| SP | A64：B + guest SP，整个原生调用期间有效；x64：宿主栈 |
| Q0–Q31、NZCV、FPCR/FPSR | guest 值常驻硬件 |

### 保留寄存器与栈

guest 的 x16/x17/x18/x27/x28 与运行时用途冲突，称为保留寄存器。编译器按整份产物的使用情况安排它们：

| 使用情况 | 保存位置与成本 |
|---|---|
| 至少使用三次，且存在未使用的普通 GPR | 用空闲 GPR 承载；入口保存该 GPR 的 guest 值，出口写回保留值并恢复原值 |
| 使用较少或没有空闲 GPR | 按需从 Frame 读取，或临时借用本指令未触及的寄存器，结束前恢复 |
| 中断或故障 | 恢复记录说明每个原生指令处的实际位置，避免把临时值当作 guest 值 |

A64 的硬件 SP 保存“窗口基址 + guest SP”。以 SP 为基址的访存保留原编码、写回和硬件对齐检查；真实对齐故障换算回 guest 地址。`ADD/SUB SP, SP, #imm` 原样执行；把 SP 当普通数值读写时才加减窗口基址。

硬件 SP 指向 guest 栈，由此带来三条约束：

- 执行线程登记独立的信号栈（至少 128 KiB，两端保护页），进程级的六个托管信号（SEGV、BUS、ILL、FPE、TRAP、CHLD）总是带 `SA_ONSTACK` 安装。
- 出口查表与入退场代码不使用 SP 下方的内存：查表只用 x16/x17，生成码经 `Frame.table` 找到当前 ISA 的跳转表，经 `Frame.control` 找到本次调用的控制块。
- 受控执行线程在出生时屏蔽未托管的异步信号。

## 访存

| 形态 | 生成代码 |
|---|---|
| 普通 GPR 基址 + 立即数/寄存器偏移 | `ADD X16, X27, Xn` 后保留原寻址编码，共两条 |
| 前/后索引写回（普通 GPR 基址） | 先 `ADD/SUB Xn, Xn, #imm` 推进基址，再经 X16 中的原映射地址访存；访存完成前的故障或通知从 X16 恢复原基址 |
| SP 基址 | 原编码直接以硬件 SP 为基址，写回即提交 |
| LDP/STP、LDPSW、SIMD 单/成对与 structure/lane | 保留一条原生指令及其部分写入、原子性条件；LD1–LD4/ST1–ST4 和 LDnR 只替换映射基址与实际索引寄存器 |
| LSE CAS、SWP、LDADD 等九族 | 地址映射加一条原生原子指令；要求宿主 LSE，无软件展开 |
| LDXR/STXR、LDAR/STLR | 原生指令；含独占 load 的区域整体留在一个 Artifact，见[独占访问](#独占访问) |
| x64 访存 | 普通访存只发射访存本身，内存序见 [x64 内存序](x64/memory.md#x64-内存序)；load 的目标若不是实际原生地址寄存器，先读 scratch，再提交 guest 目标 |

DBT 不做逐访存检查（对标 Box64）；窗口两端的保护页只把越界访问报告为 SIGSEGV。

x64 数据访存（包括 PUSH/POP、CALL/RET 的栈槽）在运行期不检查地址范围，与普通 MOV 和 Box64 相同：有效地址加窗口基址后直接访存，越出窗口的访问由保护带或宿主映射报告 SIGSEGV。因此非 canonical 的运行期数据地址得到带故障地址的 SIGSEGV，而不是 Linux 对 `#GP`/`#SS` 报告的 `SI_KERNEL` 信号（`#SS` 在 Linux 上是 SIGBUS）。

编译期已知的常数地址仍在编译时判断，非 canonical 时发射本指令的 `#GP`。有效地址的第一条运算直接读取基址寄存器，24 位以内的位移最多两条 `ADD/SUB` 立即数；只作源操作数的内存 ALU 与普通 load 共用最短寻址形式（`[X27, Xn]`、缩放立即数或寄存器偏移）。控制目标（CALL/RET/JMP 的地址）要求符号扩展形式，内核半区也属于 canonical，仍用 `SBFX`/`EOR` 单地址检查。

x64 load 必须在故障时保留旧目标值。[Armv8-A 手册 DDI0487A.k，D1-1551](https://www.bitsavers.org/components/arm/ARM_Architecture_Reference_Manual_ARMv8_Rev_A.k_201609.pdf) 允许同步 Data Abort 把非实际基址/索引的 load 目的置为 UNKNOWN，因此这些 load 经 x17 暂存，成功后才写 guest；`LDR x0,[x27,x0]` 这类目标恰是实际地址索引的形式仍直接执行。

该选择在编译时完成，没有逐次检查或额外 Frame 保存。8/16 位与高字节 load 的恢复布局同时保留目标的未写位。

## 系统指令

| 指令 | 处理 |
|---|---|
| HINT 空间（NOP、YIELD、WFE/WFI、SEV、PAuth 的 `*SP`/`1716` 形式、BTI、CSDB 等） | 按 guest NOP 处理。Sentry 不向 guest 提供 PAuth、BTI、GCS（gVisor `cpuid.AllowedHWCap1/2`），按架构这些编码都是 NOP；不能原样执行，因为宿主启用 PAuth 时 PACIASP 会用 Android 的密钥改写 LR |
| DC CVAU/CVAC/CIVAC/ZVA | 以 B + guest 地址执行真实指令 |
| IC IVAU | 执行真实指令，把行地址暂存到 Frame 后继续；暂存满时返回 Rust 交付并重试，见[源码一致性](coherence.md#源码一致性) |
| ISB | 原样执行 |
| IC IALLU/IALLUIS | EL0 不可用，交付 SIGILL |
| DMB | 原样执行 |
| DSB | 原样执行；有暂存的 IC 行时随后返回 Rust 交付 |
| CNTFRQ_EL0、CNTVCT_EL0 读取 | 原样执行，与 Sentry 的 vDSO 使用同一宿主计数域 |
| CTR_EL0 读取 | 原样执行后清除 DIC，代码修改须经 IC 声明，见[源码一致性](coherence.md#源码一致性) |
| MRS/MSR NZCV、FPCR、FPSR | 原样执行，只重命名 Rt；这些寄存器在整个原生调用期间就是 guest 值 |
| xta64 的 `HLT #0x724` | ISA 切换出口：写出口类型后跳到 `Frame.gate`，在原生调用内按 `x64emu_t` 布局切换现场（见 [xta64](xta64.md#原生调用内的切换)）；不作为原生陷阱或 Sentry syscall。x64 SYSCALL 使用同一出口 |
| xta64 的 `HLT #0x725` 与 x64 INT3 | bridge 直接调用的返回点与调用点：写出口类型后跳到 `Frame.bridge`，条件不满足时分别回 Rust 或转入 gate（见 [xta64](xta64.md#bridge-直接调用)） |
| BRK | 真实陷阱，经精确恢复交付 |
| DIT 的三种访问 | 目标声明 DIT 时支持 |

其他系统寄存器访问不放开。CTR_EL0/DCZID_EL0 原样暴露宿主值；冷构造时核对宿主 cache 行与清零块不超过页大小，页对齐的平移因此保留其边界。

## 控制流与代码区域

**区域。** A64 入口沿已取得的来源收集直接跳转、条件分支与顺序后继，组成一个 Artifact；区域内部边直接是原生分支，循环不回 Rust。`BL` 的目标已在区域内时，调用写入完整 LR 后直接跳转，返回点并入区域；区域内的 `RET` 先完整比较 64 位目标与已知返回点（多个返回点共用一棵按 PC 位划分的比较树），不中则沿原 Return 出口离开。

没有私有返回栈，guest 改写 LR 或栈上返回地址时按真实值执行。区域跨度上限 16 KiB。不会递归扫描任意调用目标；只有目标已在区域内的调用才能并入返回点。SVC 形成执行出口，未支持的指令在实际到达时报告；IC 暂存失效行，DSB 在有待交付行时退出，ISB 原样执行且不结束扫描。

**跨产物。** 区外的 Jump、Call、Return 和顺序接续在出口处内联查当前 ISA 的跳转表，命中直接跳到另一份已准入 Artifact 的入口，不回 Rust。两种 ISA 各有一张表，同址 A64/x64 不会互跳。无 deferred 边且非独占的 A64/x64 产物均可准入；独占区域和带待补缺边的产物仍冷退出到 Rust。查表步骤、撤销与回收见[原生分派](coherence.md#原生分派与发布同步)。

### 独占访问

含 LDXR 的区域按整区寄存器使用分析，把保留寄存器与实际用到的 TLS 放进区域内不用的普通 GPR 或 Q lane，使 LDXR 与 STXR 之间不访问 Frame、不回 Rust，成败由真实硬件监视器决定。跨 BR/BL/RET 等冷边界保持监视器进展、LDXP/STXP 尚未实现。

## Target 与 CPU 特性

`A64Features` 显式记录 DIT、LSE、AES、PMULL 与 CRC。DIT 控制数据无关时序，LSE 提供原子指令，其余用于加密、无进位乘法与校验。guest 获得某特性而原生目标不满足时构造失败；发布时用 `getauxval(AT_HWCAP)` 核对实际宿主，不满足返回 Unsupported，不消耗代码区。未向 guest 提供的特性指令交付精确的 SIGILL。
