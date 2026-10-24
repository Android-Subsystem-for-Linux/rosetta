# shim 的代码生成

[shim 概览](overview.md) · [Hosted 执行](hosted.md)

生成码保持 guest 的寄存器、内存、异常和信号语义，只在三处偏离原指令：guest 地址经窗口基址平移，TPIDR_EL0 读写线程私有的 guest TLS，SVC 交回 Sentry。本页说明后端的寄存器契约、各类指令的发射方式与精确恢复。

## 寄存器契约

| 寄存器 | 内容 |
|---|---|
| x0–x15、x19–x26、x29、x30 | 同号 guest GPR，常驻硬件 |
| x16、x17 | 后端临时寄存器；guest x16/x17 的值在 Frame |
| x18 | Android 平台寄存器（ShadowCallStack），保持宿主值；guest x18 在 Frame |
| x27 | 地址窗口基址 B：guest 地址 G 的宿主地址为 B + G。B 按 32 字节对齐 |
| x28 | 当前 Frame |
| SP | A64：B + guest SP，整个原生调用期间有效；x64：宿主栈 |
| Q0–Q31、NZCV、FPCR/FPSR | guest 值常驻硬件 |

guest 的 x16/x17/x18/x27/x28 称为保留寄存器：用到时从 Frame 装入或借用一个本指令不触及的普通寄存器，结束前恢复。A64 SP 驻留硬件 SP，因此以 SP 为基址的访存保留原编码、原生写回和硬件对齐检查（Linux 设置 SCTLR_EL1.SA0，错位访问产生真实 SIGBUS/BUS_ADRALN，故障地址减 B 即 guest SP）；`ADD/SUB SP, SP, #imm` 原样执行；SP 作为普通数值读写时才各加一条 `SUB Xd, SP, X27` 或 `ADD SP, Xn, X27`。

硬件 SP 指向 guest 栈，由此带来三条约束：

- 执行线程登记独立的信号栈（至少 128 KiB，两端保护页），进程级的六个托管信号（SEGV、BUS、ILL、FPE、TRAP、CHLD）总是带 `SA_ONSTACK` 安装。
- 分派器与入退场代码不使用 SP 下方的内存：分派器暂存到 `NativeControl.scratch`，生成码经 `Frame.control` 找到本次调用的控制块。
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
| x64 访存 | 保守 DMB 排序，尚无屏障分析 |

DBT 不做逐访存检查（对标 Box64）；窗口两端的保护页只把越界访问报告为 SIGSEGV。

## 系统指令

| 指令 | 处理 |
|---|---|
| HINT 空间（NOP、YIELD、WFE/WFI、SEV、PAuth 的 `*SP`/`1716` 形式、BTI、CSDB 等） | 按 guest NOP 处理。Sentry 不向 guest 提供 PAuth、BTI、GCS（gVisor `cpuid.AllowedHWCap1/2`），按架构这些编码都是 NOP；不能原样执行，因为宿主启用 PAuth 时 PACIASP 会用 Android 的密钥改写 LR |
| DC CVAU/CVAC/CIVAC/ZVA | 以 B + guest 地址执行真实指令 |
| IC IVAU、ISB | 执行真实指令后返回 Rust，见[源码一致性](hosted.md#源码一致性) |
| IC IALLU/IALLUIS | EL0 不可用，交付 SIGILL |
| DMB、DSB | 原样执行 |
| CNTFRQ_EL0、CNTVCT_EL0 读取 | 原样执行，与 Sentry 的 vDSO 使用同一宿主计数域 |
| MRS/MSR NZCV、FPCR、FPSR | 原样执行，只重命名 Rt；这些寄存器在整个原生调用期间就是 guest 值 |
| BRK | 真实陷阱，经精确恢复交付 |
| DIT 的三种访问 | 目标声明 DIT 时支持 |

其他系统寄存器访问不放开。CTR_EL0/DCZID_EL0 原样暴露宿主值；冷构造时核对宿主 cache 行与清零块不超过页大小，页对齐的平移因此保留其边界。

## 控制流与代码区域

**区域。** A64 入口沿本次取得的来源收集直接跳转、条件分支与调用可达的指令，组成一个 Artifact；区域内部边直接是原生分支，循环不回 Rust。`BL` 的目标已在区域内时，调用写入完整 LR 后直接跳转，返回点并入区域；区域内的 `RET` 先完整比较 64 位目标与已知返回点（多个返回点共用一棵按 PC 位划分的比较树），不中则沿原 Return 出口离开。没有私有返回栈，guest 改写 LR 或栈上返回地址时按真实值执行。区域跨度上限 16 KiB；SVC、IC、ISB 和未实现指令结束执行路径。

**跨产物。** 区外的 Jump、Call、Return 和顺序接续经固定分派器（`runtime/asm/dispatch.S`）衔接另一份已准入的 Artifact，不回 Rust。命中路径只用 x0、x1、x16、x17，不保存 Q 寄存器或 NZCV。独占区域、带待补缺边的产物和 x64 产物冷退出到 Rust。分派步骤与同步状态见[原生分派](hosted.md#原生分派与发布同步)。

### 独占访问

含 LDXR 的区域按整区寄存器使用分析，把保留寄存器与实际用到的 TLS 放进区域内不用的普通 GPR 或 Q lane，使 LDXR 与 STXR 之间不访问 Frame、不回 Rust，成败由真实硬件监视器决定。跨 BR/BL/RET 等冷边界保持监视器进展、LDXP/STXP 尚未实现。

## 精确异常与恢复

每个原生 PC 区间指向一份恢复记录：逻辑 PC 与只记录偏离入口契约的寄存器位置（借用寄存器、临时结果、未提交的写回）。恢复器从信号现场与入口 Frame 重建完整架构状态：

- 访存成功后立即进入下一条 guest PC 的恢复阶段，不为补齐结果重读 guest 内存；同步 Data Abort 恢复基址与索引别名，其余 load 目的按架构为 UNKNOWN。
- 纯整数操作的前导指令中被打断时，从未覆盖的输入完成该操作；不适用于访存、原子或可故障操作。
- A64 未覆盖的 SP 恒为硬件 SP 减 B。
- 真实故障保留内核的完整 siginfo 与 ESR，只把故障地址换算成 guest 地址；软件构造的异常（未实现特性的 SIGILL 等）不伪造 ESR 或原生 PC。

执行线程首次登记时安装进程级处置：只处理落在本线程当前 Artifact 内的同步故障和控制通知，其余信号（含 `kill`、排队信号）原样转交原处置链。线程身份由常驻 pthread key 查找，信号处理不分配、不取锁。

## Target 与 CPU 特性

`A64Features` 显式记录 DIT 与 LSE。guest 获得某特性而原生目标不满足时构造失败；发布时用 `getauxval(AT_HWCAP)` 核对实际宿主，不满足返回 Unsupported，不消耗代码区。未向 guest 提供的特性指令交付精确的 SIGILL。
