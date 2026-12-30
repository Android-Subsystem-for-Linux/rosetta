# x86 / x64 前端：指令语义、内存序、浮点与向量

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [代码生成](codegen.md) · [精确恢复](recovery.md) · [x86 / x86_64 兼容层](x64-compat.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/src/frontend/` · `runtime/executor/rust/src/ir/` · `runtime/executor/rust/src/backend/`

在 ARM64 手机上直接运行 Linux 或 Windows 的 x86 / x64 程序时，最核心的指令翻译工作由 `shim` 的 x86 / x64 前端完成。它使用 `yaxpeax-x86` 统一解码 32 位 `i386`（`Isa::X86`）与 64 位 `x86_64`（`Isa::X64`）指令，经共享 IR 直接生成 A64 原生机器码，并与 A64 前端共用同一套后端、运行时、每 ISA 独立两级跳转表与精确恢复机制。遇到尚未实现的合法指令时，前端明确返回 `Unsupported`，不回退到软件解释器。

```mermaid
flowchart TB
    G["x86 / x64 字节流（Linux ELF 或 Wine PE）"] --> D["yaxpeax-x86 译码与可达区域扫描"]
    D --> IR["共享 IR：标志活跃度分析 · 有效地址 · 访存次序"]
    IR --> F1["算术与分支：延迟标志 + 非相邻原生标志融合"]
    IR --> F2["整数 · 字符串 · SSE / VEX：直接发射 A64 与 NEON"]
    IR --> F3["内存序与原子：STRONGMEM=0 · LSE / LL-SC · 跨 16 B 排他"]
    IR --> F4["冷路径复杂指令：经跳板调用纯 Rust 编写的 Helper"]
```

## 能力与限制总览

x86 / x64 和 ARM64 在内存序、标志位、浮点 NaN 与向量宽度上差异很大。下表汇总了前端在性能与精确度之间取舍后的现行行为，便于快速核对边界：

| 关注点 | 当前行为 |
|---|---|
| 普通访存 | 不为普通 load/store 插入内存屏障，不提供完整 x86 TSO（强内存序）保证（对应 `BOX64_DYNAREC_STRONGMEM=0`） |
| 原子操作 | 对齐以及落在单一 16 B 块内的未对齐原子操作使用原生 LSE / LL-SC；跨越 16 B 边界的原子操作依赖同进程排他执行；16 KiB 宿主上的跨 4 KiB 原子见[双宿主页虚拟化](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复) |
| 浮点 | 默认启用与 Box64 一致的快速路径（`FASTNAN=1`/`FASTROUND=1`），可按需切换为精确路径 |
| 整数与字符串 | 按操作数位宽精确提交，`RFLAGS` 使用延迟计算加局部原生标志融合，`REP` 串操作按迭代精确恢复 |
| 向量（SIMD） | 已映射的 SSE/VEX 指令直接生成 NEON（256 位拆成两半计算）；**完整 AVX/AVX2 未实现** |
| 控制流与栈 | 直接使用 guest 真实栈，不维护影子返回栈；64 位支持 48/57 位 canonical 地址检查，32 位按 32 位地址回绕 |
| 处理器特性 | `CPUID` 按 `Isa::X64` 与 `Isa::X86` 区分回报特性，两者均不广告 AVX、XSAVE、RDTSCP、CET 或 MPX；用户态 `HLT` 或无权 `IN` 在原 PC 报 `#GP(0)` |
| 32 位 `Isa::X86` 模式 | 共用同一后端与恢复表，默认 32 位操作数/地址与 `ESP` 栈指针，覆盖 `PUSHAD`/`POPAD`/`ENTER`/`LOOP`/`XLAT`/`LAHF`/`SAHF`/BCD/`ARPL`、`SegmentLoad`、14/28/94/108 B x87 环境与超越函数；不暴露 `R8–R15` 与 `XMM8–XMM15` |
| 故障 ABI | 能精确重建 guest 架构现场，但部分信号元数据仍反映 A64 宿主，不等同于完整的 x86/x64 Linux 异常 ABI |

---

## 控制流、调用与标志

### 区域扫描、真实栈与地址检查

x86/x64 指令是不定长的（1 到 15 字节），还支持跨页读改写内存指令（比如对跨页地址执行 `ADD [mem], rax`）。前端在扫描控制流和发射访存时遵循以下规则，确保中途缺页不会留下半截写入：

| 环节 | 语义与生成规则 |
|---|---|
| 区域扫描 | `Block::scan` 从任意字节入口出发，按 1–15 B（Intel 长度上限）真实指令长度收集直接 `JMP`/`Jcc` 与顺序后继，支持重叠指令流和 16 KiB 跨度预算。缺失、截断或尚未实现的后继先留给冷取码，真正执行到达时才报错；遇到 `CALL`/`RET` 与间接 `JMP` 结束扫描；跳出区域外的 `Jcc` 统一下沉到尾部冷区 |
| near `CALL` / `RET` / `JMP` | **64 位 `Isa::X64`**：`CALL` 先捕获目标地址再压入 `[RSP-8]`，`RET` 读真实 `[RSP]` 并按 `C2 imm16` 零扩展弹栈（压栈失败保持原 PC/RSP，成功后恢复目标 PC 与新 RSP）。**32 位 `Isa::X86`**：使用 4 B 栈槽 `[ESP-4]`/`[ESP]`，栈指针与目标按 32 位截断回绕，不做 64 位 canonical 检查 |
| 普通 store 与跨页读改写 | `PUSH`/`CALL`/`MOV` 与 SIMD 普通 store 用单条 `STR` 提交（跨 4 KiB 写不保证原子，与 Box64 一致）。宽度大于 1 B 的读改写内存目的指令（如 `ADD [mem]`、`INC`/`NEG`/移位/`ADC`/`BTS`）、字符串与原子操作可能跨页时，先用 3 条指令检测是否跨页，再对首尾两端做同值字节原子写探测（LSE `CASB WZR, WZR` 或 `LDXRB`/`STXRB`），确认两端都可写后再真正修改 |
| Canonical 与编码边界 | 64 位目标显式选择 48 位或 57 位线性地址模型，非 canonical 的动态控制目标在栈副作用提交前交付 `#GP`（Linux 对应 `SIGSEGV`/`SI_KERNEL`）。`66` 前缀的 near `CALL`/`RET`/间接 `JMP` 与 `F3 C2` 报 `Unsupported`；`F2 BND` 与 `F3 NOTRACK` 当作 NOP；TF 单步、AC 对齐检查与 CET/MPX 未验收 |

### 延迟标志与原生标志融合

4 字延迟记录（驻留 `x19–x22`）、写回时机、恢复约束与 `SAFEFLAGS=1` 活跃度边界见[x64 的延迟标志](recovery.md#x64-的延迟标志)（逻辑运算未定义的 AF 在物化时取 0）。在延迟标志的基础上，前端进一步做了四类代码生成优化，尽量不写延迟记录、直接复用 A64 硬件 `NZCV`：

| 优化类别 | 发射策略 |
|---|---|
| 死标志精简发射 | 标志位后续没人读时：寄存器目的的 `ADD`/`SUB`/`AND`/`OR`/`XOR`（含 32/64 位立即数）、`INC`/`DEC`/`NEG`、移位与旋转只发射运算本身；双/三操作数 `IMUL` 只发射 `MUL`；`CMP`/`TEST` 整条省掉；内存读改写跳过延迟记录写回，但保留跨页写探测 |
| `NZCV` 快路与立即数直编 | 在直线代码段内，跨过不改 `NZCV` 的指令时直接沿用硬件 `NZCV` 快路；32/64 位 `CMP`/`TEST` 立即数直接编成 24 位正负 `SUBS`/`ADDS`（含移位 12 位）与逻辑立即数 `TST` |
| 非相邻原生标志融合 | 覆盖 `CMP`/`TEST`、32/64 位 `ADD`/`SUB`/`AND`/`OR`/`XOR`/`INC`/`DEC`（`INC`/`DEC` 要求消费者不读 CF 且链后 CF 已死）以及 `FASTNAN` 标量 `UCOMIS`/`COMIS`，支持单读者与多消费者链（中间允许出现 `live_in == 0` 的 `Jcc`，或 `CMOVcc`/`SETcc`），跨距最多 8 条不改标志的指令；如果后续标志全死，就只设 `NZCV` 而不写延迟记录（对应 `BOX64_DYNAREC_NATIVEFLAGS`） |
| `TEST + Jcc` 融合 | 32/64 位单消费的 `TEST r, r + JE/JNE` 直接融合为单条 `CBZ`/`CBNZ`，省掉 `TST` |

在分支合流与任意入口处，前端按 `Jcc`/`SETcc`/`CMOVcc` 实际需要的条件位只算必需的标志（用 `x16`/`x17` 临时计算，不物化完整 `RFLAGS`）；旋转、带进位与双移位的求值逻辑放在产物尾部。移位/旋转计数截断为 5/6 位，有效计数为 0 时不改标志（32 位目的仍清高 32 位）；连续的普通 `ROL`/`ROR` 以及移位后旋转会复用打包标志。

---

## 整数、部分寄存器与字符串

x86/x64 允许只改写 64 位寄存器的低 8 位、次低 8 位（`AH` 等）或低 16 位而不动其余位，而 ARM64 只支持 32 位或 64 位整寄存器写入。前端按以下规则精确模拟这些细节，并用 NEON 加速热点操作：

| 写入 / 操作 | 语义与发射 |
|---|---|
| 部分寄存器 | `AL–R15B`/`AX–R15W` 只替换低 8/16 位；`AH`/`CH`/`DH`/`BH` 替换位 8–15，带 REX 前缀时改为对应 `SPL`/`BPL`/`SIL`/`DIL`；32 位写入自动清零高 32 位。`MOVZX`/`MOVSX`/`MOVSXD` 用 `UBFX`/`SBFX`（16 位加 `BFI`）；`66+MOVSXD` 内存形式因 Intel/AMD 行为不一直接报 `Unsupported` |
| 整数算术与内存 ALU | 8/16 位运算先把操作数移到 W 寄存器高端执行，让硬件 `NZCV` 直接反映符号、零、进位与溢出，算完再右移归位；内存 ALU 先算地址并捕获另一个输入再读内存，非 `LOCK` 内存目的用普通 `LDR`/`STR` |
| 位计数 | `POPCNT` 用 4 条 NEON 指令完成（`FMOV` + `CNT` + `ADDV` + `UMOV`）。`POPCNT`/`BSF`/`BSR` 的 ZF 取决于源操作数是否为 0（源为 0 时保留原目的值）；`LZCNT`/`TZCNT` 的 ZF 则取决于计数结果是否为 0 |
| `CMOV` 与 `SETcc` | `CMOV` 的内存源无论条件真假都必须读取，32 位操作数在条件为假时同样清零高 32 位；寄存器形式用 `CSEL`，内存形式先 `CSET` 捕获条件再读内存。`SETcc` 用 `CSET` 配位合并或存储无分支提交 |
| 字符串与 `REP` | `MOVS`/`LODS`/`CMPS` 源地址保留 FS/GS 段前缀，`STOS`/`SCAS` 与目的地址使用 ES 零基址；32 位地址先截断偏移再加段基址；`RCX == 0` 在读取源地址前直接结束。64 位正向（`DF=0`）`REP STOSB` 在页内走 16 B NEON 批量写循环（`DUP V16.16B` + `STR Q16`），遇到 4 KiB 页界自动退回逐字节 |

---

## 内存序与原子操作

x86/x64 硬件默认提供较强的 TSO 内存序，而 ARM64 是弱内存序。如果在每一条普通读写前后都插内存屏障，性能会大幅下降。因此 `shim` 默认采用与 Box64 相同的 `STRONGMEM=0` 策略——普通读写直跑，带 `LOCK` 或显式屏障的指令严格插入 ARM64 屏障：

```mermaid
flowchart TB
    A["x86 / x64 访存与屏障指令"] --> B{"操作类型"}
    B -->|"普通读写"| C["地址平移后直接访存（A64 弱内存序 STRONGMEM=0）"]
    B -->|"LFENCE / MFENCE / SFENCE"| G["发射 DMB LD / DMB SY / DMB ST"]
    B -->|"LOCK 前缀或 XCHG"| D{"操作数地址边界"}
    D -->|"对齐或 16 B 内未对齐"| E["DMB ISH + LSE / LL-SC + DMB ISH"]
    D -->|"跨越 16 字节边界"| F["排空同进程执行会话后进程内排他执行"]
```

### x64 内存序（`STRONGMEM=0`）

- **普通访存**：普通 load/store、内存 ALU、`PUSH`/`POP`、`CALL`/`RET`、字符串与 SIMD/FP 访存都不插 `DMB`，不保证 x86 TSO 的 Load→Load、Load→Store 与 Store→Store 顺序。如果无锁算法依赖 TSO 而没有使用 `LOCK`/`XCHG` 或显式屏障，在多核 ARM64 上可能观察到指令重排；但由 `xta64` 包装的 pthread 库走的是 A64 原生同步，不受影响。
- **屏障与原子**：`LOCK` 读改写、内存 `XCHG`（隐含 `LOCK`）与 `LOCK CMPXCHG*` 前后各插一条 `DMB ISH`；`LFENCE`/`MFENCE`/`SFENCE` 分别映射为 `DMB LD`/`DMB SY`/`DMB ST`。[`x64_ordering.rs`](../../../runtime/executor/rust/src/runtime/tests/x64_ordering.rs) 在多核真机/宿主上验证 `LOCK` 与屏障能禁止 MP/LB/SB 重排。

### x64 原子访存与跨 16 字节排他路径

x86 允许对未对齐甚至跨 16 字节边界的地址加 `LOCK` 做原子修改，但 ARM64 原生原子指令无法跨越 16 字节边界。后端按地址对齐情况分三档处理：

| 地址范围 | 提交与恢复 |
|---|---|
| 按操作数宽度对齐 | 直接使用原生 LSE 或独占读写循环；`CMPXCHG` 即使比较失败也按规范产生写周期，`CMPXCHG16B` 要求 16 B 对齐 |
| 未对齐，但完整落在单个 16 B 对齐块内 | 先在原地址做同值字节写探测以保留真实故障地址，再用 `CASPAL` 或 `LDAXP`/`STLXP` 原子更新整 16 B，期间借用 `x0–x3` 并记录精确恢复点 |
| 跨越 16 B 边界 | 完整退场，通过执行线程私有 socketpair 的 `FASYNC` 通知排空同进程全部已登记原生执行会话（按需启用规则见 [Hosted 执行](hosted.md#暂停入场与关闭)），拿到 `atomic_sync` 排他许可后单步提交，再从原产物续点重入 |

需要注意，跨 16 B 排他路径的原子性**只覆盖同进程内通过 `shim` 登记的执行会话**，无法保证跨进程共享内存上的跨 16 B 未对齐原子操作。

---

## 浮点运算与处理器状态

### SSE 浮点快速与精确双路径

ARM64 与 x86 在 NaN 默认符号位、舍入细节和异常标志位（`MXCSR`）上有细微差异；逐条软件补齐这些边角语义开销很高，而绝大多数程序并不依赖它们。x86/x64 运行期间，A64 的 `FPCR`（RMode 与 FZ）始终与 `MXCSR` 保持同步（在 `LDMXCSR`/`FXRSTOR`/`XRSTOR` 与入场时同步）。默认浮点选项与 Box64 一致：`BOX64_DYNAREC_FASTNAN=1`、`BOX64_DYNAREC_FASTROUND=1`。用户可在 `process.env` 或 Box64 rcfile 中把它们设为 `0`/`1`/`2`，经 `/dev/xta64` 固定到整个地址空间；非默认浮点配置编译出的产物不会进入 L2 持久缓存。

| x86 / x64 指令 | 快速路径发射 | 与精确语义差异 | 控制选项 |
|---|---|---|---|
| `ADD/SUB/MUL/DIV/SQRT SS/SD/PS/PD` | 单条 `FADD`/`FSUB`/`FMUL`/`FDIV`/`FSQRT`（标量加 `INS`） | 无效运算产出 A64 正号默认 NaN；不更新 MXCSR 异常位，也不交付 `#XM` | `FASTNAN=1` |
| `UCOMIS`/`COMIS` | `FCMP` + `NZCV`；紧随 `ADC`/`SBB` 用单条 `CSET`，还可与后续分支融合 | IE 不并入 MXCSR，不交付 `#XM` | `FASTNAN=1` |
| 打包 `MIN/MAX PS/PD`、`HADD`/`HSUB`/`ADDSUB`、`CMPSS/SD/PS/PD` | NEON `FCMGT` + `BSL`（保持 ±0.0/NaN 次序）、水平加减与全 16 谓词 `FCMEQ`/`FCMGT`/`FCMGE` | 不更新 MXCSR 异常位，不交付 `#XM` | `FASTNAN=1` |
| `CVTSI2SS`/`SD`、打包 `CVTDQ2PS`/`CVTDQ2PD` | `SCVTF`（标量加 `INS`） | 数值结果一致；PE 不并入 MXCSR | `FASTROUND=1\|2` |
| `CVT(T)SS2SI`/`SD2SI`、打包 `CVT(T)PS2DQ`/`PD2DQ` | `FRINTI`（截断版本省去）+ `FCVTZS` + 无分支 NaN/超范围修正（`0x80000000` / `1 << 63`） | 数值结果一致；IE/PE 不并入 MXCSR | `FASTROUND=1` |
| `CVTSS2SD`/`CVTPS2PD`、`CVTSD2SS`/`CVTPD2PS` | `FCVT`/`FCVTL`/`FCVTN` | NaN 与异常位简化，不交付 `#XM` | `FASTNAN=1`（降精度另需 `FASTROUND=1`） |
| `ROUNDSS/SD/PS/PD` | `FRINTN`/`M`/`P`/`Z`/`I`（标量加 `INS`） | 数值结果一致；IE/PE 不并入 MXCSR | `FASTROUND=1` |

关闭快速选项后的上述指令，以及 `DPPS`/`DPPD`/`RCPPS`，都会走精确路径：入口先清空 `FPSR` 累计位，按 x86 规则修正 NaN 并逐条把 IE/DE/ZE/OE/UE/PE 并入 `MXCSR`，遇到未屏蔽异常在提交前交付 `#XM`。标量 `MINSS/SD`/`MAXSS/SD` 始终走 4 指令有序热路径（`FCMP`/`B.VS`/`FCSEL`/清 IE），只有真遇到 NaN 时才跳去尾部冷路径。

### 系统与 x87/FP 状态指令

- **`CPUID` 特性分工**：通过[冷路径跳板](recovery.md#冷路径-rust-helper-跳板与信号中止)调用纯 Rust Helper 执行，未知叶一律返回 0。`Isa::X64` 报告 `SSE..SSE4.2`、`MOVBE`、`POPCNT`、`CMPXCHG16B`、`SEP`、`SYSCALL`、`NX`、`LM` 与 48 位地址宽度；`Isa::X86` 清除 `SEP`、`SYSCALL` 与 `LM`，并将叶 `0x8000_0008` 设为 32 位地址宽度（无 REX.W `CMPXCHG16B`）。两者均不广告 `AVX`、`XSAVE`、`RDTSCP`、`CET` 或 `MPX`。
- **`RDTSC`、`PAUSE` 与 CET 占位**：`RDTSC` 读取与 Sentry vDSO 同源的 `CNTVCT_EL0` 写入 `EDX:EAX`；`PAUSE`（`F3 90`）发射 A64 `YIELD`；`ENDBR32`/`ENDBR64` 以及关闭 CET 时的 `RDSSPD`/`RDSSPQ` 均当作 NOP 处理。
- **`FXSAVE` / `FXRSTOR` 与 x87**：支持 512 B 16 B 对齐状态映像、全部 `XMM0–15`、32/64 位 FIP/FDP 以及完整的 80 位 x87 环境。恢复前会按掩码 `0x0000ffbf` 检查 `MXCSR` 保留位（非法报 `#GP`）；`WAIT`/`FWAIT` 按 x87 控制字和 Linux x86 优先级交付挂起的浮点异常。x87 与其他低频复杂指令统一走[纯 Rust Helper 跳板](recovery.md#冷路径-rust-helper-跳板与信号中止)。

---

## SIMD 向量数据路径

ARM64 的 NEON 寄存器只有 128 位宽，因此 128 位的 `XMM0–15` 直接常驻原生 `V0–15`（32 位 `Isa::X86` 只用 `XMM0–7`），而 256 位 `YMM0–15` 的高 128 位存在 `Frame.q16–31` 里，宽向量运算由 NEON 拆成高低两半完成：

```mermaid
flowchart TB
    Y["256 位 YMM 向量输入"] --> L["低 128 位：常驻原生 V0–15"]
    Y --> H["高 128 位：保存于 Frame.q16–31"]
    L --> N["NEON 分两半计算（借用 V16–31 临时寄存器）"]
    H --> N
    N --> R["按指令语义提交结果（VEX.128 自动清零高 128 位）"]
```

宽向量操作用 `Q28–31` 保存原值、`Q24–27` 暂存待提交的高半部。传统 128 位整数 SSE 内存源强制检查 16 B 对齐（未对齐报 `#GP`），`MOVDQU` 等指令允许未对齐。向量访存读进 `V16` 之后的异步重启与多状态原子提交规则见[精确异常与恢复](recovery.md#精确异常与恢复)。

| 类别 | 已映射代表指令与 NEON 发射要点 |
|---|---|
| 数据搬运与广播 | `MOVDQA`/`U`、`MOVAPS`/`U`、`MOVAPD`/`U`、`MOVD`/`Q`（按编码清高位）、`MOVDDUP`/`MOVSHDUP`/`MOVSLDUP`、`VBROADCASTSS`/`SD`/`F128`/`I128`、`VPBROADCASTB`/`W`/`D`/`Q`、`MOVNT*`（普通对齐 `LDR`/`STR`，非 TSO）、`VMASKMOV*`/`VPMASKMOV*`（关闭的 lane 不算地址也不查权限） |
| 整数逻辑/加减/乘/比较 | `PAND`/`N`、`POR`/`PXOR`、`AND`/`OR`/`XOR PS/PD`、`PADD`/`SUB B/W/D/Q`、`PMULLW`/`D`、`PMULHW`/`HUW`、`PMULDQ`/`UDQ`、`PMADDWD`（32 位回绕不饱和）、`PCMPEQ`/`GT B/W/D/Q`（`CMEQ`/`CMGT`） |
| 移位、掩码与测试 | `PSLL`/`RL`/`RA W/D/Q`（内存计数读 128 位只取低 64 位，限幅后 `USHL`/`SSHL`，不改 `NZCV`/`FPSR`）、`PSLL`/`RLDQ`（`EXT`）、`VPSLL`/`RL`/`RAV D/Q`、`PMOVMSKB`/`MOVMSKPS`/`PD`（7/5/4 指令无常量池）、`VPTEST`/`VTESTPS`/`PD`（256 位合并两半部写 ZF/CF） |
| 重排与混合 | `PUNPCKL`/`H`（`ZIP1`/`ZIP2`）、`PSHUFD`/`PSHUFLW`/`HW`（编译期选最优序列）、`VPERM2F`/`I128`、`VINSERT`/`EXTRACT F/I128`、`VPERMQ`/`PD`、`VPERMD`/`PS`（双寄存器 `TBL`）、变量 `VPERMILPS`/`PD`（单寄存器 `TBL`）、`PBLENDW`/`VBLENDPS`/`PD`/`VPBLENDD` |
| 精度与整数转换 | `CVTSS2SD`/`CVTSD2SS`、`CVTDQ2PS`/`CVTPS2PD`/`CVTDQ2PD`/`CVTPD2PS`（`SCVTF`/`FCVTL`/`FCVTN`）、`CVT(T)PS2DQ`/`CVT(T)PD2DQ`（默认 `FASTROUND=1` 走无分支饱和修正快路径；精确模式跨两半部累计状态，在最终 PC 一次性提交 `MXCSR`） |

未映射的 SSE/AVX/AVX2、MMX 与 x87 形式明确报 `Unsupported`，无解释器回退。完整程序运行能力与实测开销见[验收结果](../../results/acceptance.md)与[普通程序指令执行成本](../../results/shim.md)。
