# x86 / x64 前端：指令语义、内存序、浮点与向量

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [代码生成](codegen.md) · [精确恢复](recovery.md) · [x86 / x86_64 兼容层](x64-compat.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/src/frontend/` · `runtime/executor/rust/src/ir/` · `runtime/executor/rust/src/backend/`

在 ARM64 手机上直接运行 Linux 或 Windows 的 x86 / x64 程序时，最核心的指令翻译工作由 `shim` 的 x86 / x64 前端完成。它使用 `yaxpeax-x86`（辅以针对 VSIB Gather 与 FMA3 的原始 VEX 字节解码校正）统一解码 32 位 `i386`（`Isa::X86`）与 64 位 `x86_64`（`Isa::X64`）指令，覆盖 **`x86-64-v3`** 指令集，经共享 IR 直接生成 A64 原生机器码，并与 A64 前端共用同一套后端、运行时、每 ISA 独立两级跳转表与精确恢复机制。多指令块若遇到尚未实现的合法指令，宿主侧退化为入口单指令线性块并在入口确为未实现时干净返回 `UnsupportedInstruction` 边界（不回退解释器，也不终止 Executor）。

```mermaid
flowchart TB
    G["x86 / x64 字节流（Linux ELF 或 Wine PE）"] --> D["yaxpeax-x86 + 原始 VEX 校正与可达区域扫描"]
    D --> IR["共享 IR：标志活跃度分析 · 有效地址 · 访存次序"]
    IR --> F1["算术与分支：延迟标志 + 非相邻原生标志融合"]
    IR --> F2["整数 · BMI1/2 · 字符串 · SSE / AVX2 / FMA3 / F16C / Gather"]
    IR --> F3["内存序与原子：4 级 RCpc TSO · LSE / LL-SC · 跨 16 B 排他"]
    IR --> F4["冷路径复杂指令：x87 · 精确 FMA/F16C · CPUID · CRC32 回退"]
```

## 能力与限制总览

x86 / x64 和 ARM64 在内存序、标志位、浮点 NaN 与向量宽度上差异很大。下表汇总了前端在性能与精确度之间取舍后的现行行为，便于快速核对边界：

| 关注点 | 当前行为 |
|---|---|
| 普通访存 | 按 `Target.x64_tso` 支持 4 级 TSO 内存序（`Relaxed` / `StoreRelease` / `ScalarTso` / `Full`），优先使用 ARMv8.3+ `LRCPC1/2/3` 有序访存，遇未对齐地址触发 `SIGBUS/BUS_ADRALN` 时自动单点降级为 Half-Barrier 自愈，见[分级 TSO](codegen.md#x64-分级-tso-内存序)与[精确恢复](recovery.md#x64-tso-非对齐自愈) |
| 原子操作 | 对齐以及落在单一 16 B 块内的未对齐原子操作使用原生 LSE / LL-SC；跨越 16 B 边界的原子操作依赖同进程排他执行；16 KiB 宿主上的跨 4 KiB 原子见[双宿主页虚拟化](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复) |
| 浮点 | 默认启用与 Box64 一致的快速路径（`Native` NaN/Round），可按地址空间切换为精确路径（含 FMA3 单次舍入与 F16C 纯 Rust 精确冷路径）；不同配置经 `CachePool` 各自命中 L2 `SHC3` |
| 整数、BMI 与字符串 | 按操作数位宽精确提交，`RFLAGS` 使用延迟计算加局部原生标志融合，完整覆盖 BMI1/BMI2（`ANDN`/`BLSI`/`BLSMSK`/`BLSR`/`BEXTR`/`BZHI`/`MULX`/`PDEP`/`PEXT`/`RORX`/`SARX`/`SHLX`/`SHRX`）、`CRC32`（含无硬件回退）与 `REP` 串操作按迭代精确恢复 |
| 向量（SIMD） | 覆盖 **`x86-64-v3`** 全系列：SSE..SSE4.2、AVX/AVX2（含 256 位 `VDPPS` 与全部 8 条 VSIB Gather）、FMA3（60 条）、F16C（`VCVTPH2PS`/`VCVTPS2PH`）以及 128 位 `AES-NI`/`PCLMULQDQ`（含 VEX 形式，受宿主原生加密特性门控）；256 位 YMM 拆成高低两半经 NEON 计算；不实现 AVX-512 |
| 控制流与栈 | 直接使用 guest 真实栈，不维护影子返回栈；64 位支持 48/57 位 canonical 地址检查，32 位按 32 位地址回绕 |
| 处理器特性 | `CPUID` 经 `w23` 动态透传 `Target` 能力位图（`CAPS_AVX`/`CAPS_AVX2`/`CAPS_AES`/`CAPS_PMULL`），按 `Isa::X64`/`Isa::X86` 与 `EXECUTION_CPU_DISABLE_AVX`/`EXECUTION_CPU_DISABLE_AVX2` 回报完整 `x86-64-v3` 特性叶（`0`/`1`/`7`/`0x0d`/`0x8000_0001`/`0x8000_0007`/`0x8000_0008`）；不广告 `ADX`、`CET`、`MPX`、`AVX-512`；用户态 `HLT` 或无权 `IN` 在原 PC 报 `#GP(0)` |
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
| 普通 store 与跨页读改写 | `PUSH`/`CALL`/`MOV` 与 SIMD 普通 store 按 `Target.x64_tso` 以单条原生访存提交（跨 4 KiB 写不保证原子，与 Box64 一致）。宽度大于 1 B 的读改写内存目的指令（如 `ADD [mem]`、`INC`/`NEG`/移位/`ADC`/`BTS`）、字符串与原子操作可能跨页时，先用 3 条指令检测是否跨页，再对首尾两端做同值字节原子写探测（LSE `CASB WZR, WZR` 或 `LDXRB`/`STXRB`），确认两端都可写后再真正修改 |
| Canonical、`#UD` 与 `VEX.L` 编码边界 | 64 位目标显式选择 48 位或 57 位线性地址模型，非 canonical 的动态控制目标在栈副作用提交前交付 `#GP`（Linux 对应 `SIGSEGV`/`SI_KERNEL`）。`UD0`/`UD1`/`UD2` 无视前缀一律译为 `#UD`（`DecodeError::Invalid`）；完整执行 `VEX.L` 校验——128-only 与全部 BMI1/BMI2 置 `VEX.L=1` 报 `#UD`、256-only 置 `VEX.L=0` 报 `#UD`、标量 VEX 严格按 `VEX.LIG` 忽略 `L` 位并清零目的高 128 位。针对上游 `yaxpeax-x86 2.2` 的两处译码缺陷，前端对 VSIB Gather 直接解析原始 3 字节 VEX+ModRM+VSIB（修复 `SIB.index=4` 即 `xmm4`/`ymm4` 被吞与非 SIB ModRM 未拒），对 FMA3 按原始 3 字节 VEX 操作码高半字节校正 `0xA9`/`0xAB`（修复 `VFMADD213SS/SD` 与 `VFMSUB213SS/SD` 误标 `*231*`）。不带 `REX.W` 的 `66` 前缀 near `CALL`/`RET`/间接 `JMP` 与 `F3 C2` 报 `Unsupported`（64 位下 `REX.W=1` 在 Intel/AMD 均覆盖 `66`，完整支持 SysV AMD64 General-Dynamic TLS `66 66 48 E8 rel32` 等 `66 ... 48` 序列）；`F2 BND` 与 `F3 NOTRACK` 当作 NOP；TF 单步、AC 对齐检查与 CET/MPX 未验收 |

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
| 整数算术与内存 ALU | 8/16 位运算先把操作数移到 W 寄存器高端执行，让硬件 `NZCV` 直接反映符号、零、进位与溢出，算完再右移归位；内存 ALU 先算地址并捕获另一个输入再读内存，非 `LOCK` 内存目的按 `Target.x64_tso` 访存 |
| 位计数 | `POPCNT` 用 4 条 NEON 指令完成（`FMOV` + `CNT` + `ADDV` + `UMOV`）。`POPCNT`/`BSF`/`BSR` 的 ZF 取决于源操作数是否为 0（源为 0 时保留原目的值）；`LZCNT`/`TZCNT` 的 ZF 则取决于计数结果是否为 0 |
| `CMOV` 与 `SETcc` | `CMOV` 的内存源无论条件真假都必须读取，32 位操作数在条件为假时同样清零高 32 位；寄存器形式用 `CSEL`，内存形式先 `CSET` 捕获条件再读内存。`SETcc` 用 `CSET` 配位合并或存储无分支提交 |
| 字符串与 `REP` | `MOVS`/`LODS`/`CMPS` 源地址保留 FS/GS 段前缀，`STOS`/`SCAS` 与目的地址使用 ES 零基址；32 位地址先截断偏移再加段基址；`RCX == 0` 在读取源地址前直接结束。64 位正向（`DF=0`）`REP STOSB` 在页内走 16 B NEON 批量写循环（`DUP V16.16B` + `STR Q16`），遇到 4 KiB 页界自动退回逐字节；`X64TsoMode::Full` 时为 `REP MOVS`/`STOS` 补齐屏障 |
| `BMI1` / `BMI2` 与 `CRC32` | `ANDN`/`BLSI`/`BLSMSK`/`BLSR`/`BEXTR`/`BZHI` 用纯整数无分支序列实现并经延迟标志提交（不触碰基址影子暂存 `x25`/`x26`），`MULX`/`RORX`/`SARX`/`SHLX`/`SHRX` 原生发射，`PDEP`/`PEXT` 经跳板走纯 Rust Helper。`CRC32` 在支持硬件 `CRC32C` 的宿主上直接发射 `CRC32C{B,H,W,X}`，无硬件扩展时自动回退纯 Rust `HelperId::Crc32` |
| `MOVNTI`、`PREFETCHW` 与 `CLFLUSH*` | `MOVNTI` 按普通 store（遵循 `Target.x64_tso`）发射；`PREFETCHW` 发射 `Operation::Prefetch`（`PSTL1KEEP`，非内存操作数作 NOP）；`CLFLUSH` 与 `CLFLUSHOPT` 发射只需读权限的 `DC CVAU + DSB ISH`（16 KiB Soft-MMU 下走 `SoftMmuAccess::CacheRead`），确保在只读页上不触发写故障 |

---

## 内存序与原子操作

x86/x64 硬件默认提供 TSO 强内存序，而 ARM64 是弱内存序。`shim` 支持通过 `/dev/xta64` 按地址空间选择 4 级 `X64TsoMode` 内存序（在性能与强序之间按负载取舍），同时对带 `LOCK` 前缀或显式屏障的指令始终插入 ARM64 屏障：

```mermaid
flowchart TB
    A["x86 / x64 访存与屏障指令"] --> B{"操作类型"}
    B -->|"普通读写"| C["按 Target.x64_tso 发射 Relaxed / LRCPC1·2·3 / Half-Barrier"]
    B -->|"LFENCE / MFENCE / SFENCE"| G["发射 DMB LD / DMB SY / DMB ST"]
    B -->|"LOCK 前缀或 XCHG"| D{"操作数地址边界"}
    D -->|"对齐或 16 B 内未对齐"| E["DMB ISH + LSE / LL-SC + DMB ISH"]
    D -->|"跨越 16 字节边界"| F["排空同进程执行会话后进程内排他执行"]
```

### x64 分级 TSO 内存序

- **普通访存**：按 `Target.x64_tso`（`Relaxed (0)` / `StoreRelease (1)` / `ScalarTso (2)` / `Full (3)`）分别发射普通访存、ARMv8.3+ `LRCPC1/2/3` 有序访存（`LDAPR`/`LDAPUR`/`STLR`/`STLUR`）或 Half-Barrier（`LDR + DMB ISHLD` / `DMB ISH + STR`），4 档映射细节与默认策略见[x64 分级 TSO 内存序](codegen.md#x64-分级-tso-内存序)。当有序访存在运行期遇到未对齐客体地址触发 `SIGBUS/BUS_ADRALN` 时，信号恢复路径会将其登记进 `tso_unaligned_pcs` 并单点降级为 Half-Barrier 自愈，见[x64 TSO 非对齐自愈](recovery.md#x64-tso-非对齐自愈)。Linux 默认 `Relaxed (0)`（可由 `BOX64_DYNAREC_STRONGMEM=0..3` 调高）；Wine 默认在支持 `FEAT_LRCPC` 的宿主取 `ScalarTso (2)`、否则取 `StoreRelease (1)`（可由 `ASL_XTA64_TSO=0..3` 覆盖）。
- **屏障与原子**：`LOCK` 读改写、内存 `XCHG`（隐含 `LOCK`）与 `LOCK CMPXCHG*` 前后各插一条 `DMB ISH`；`LFENCE`/`MFENCE`/`SFENCE` 分别映射为 `DMB LD`/`DMB SY`/`DMB ST`。[`x64_ordering.rs`](../../../runtime/executor/rust/src/runtime/tests/x64_ordering.rs)（真机入口 `//tests/device -- tso-litmus`）在多核真机与宿主上验证 4 级 TSO 及 `LOCK`/屏障对 MP/LB/SB/IRIW 重排的约束。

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

ARM64 与 x86 在 NaN 默认符号位、舍入细节和异常标志位（`MXCSR`）上有细微差异；逐条软件补齐这些边角语义开销很高，而绝大多数程序并不依赖它们。x86/x64 运行期间，A64 的 `FPCR`（RMode 与 FZ）始终与 `MXCSR` 保持同步（在 `LDMXCSR`/`VLDMXCSR`/`FXRSTOR`/`XRSTOR` 与入场时同步）。默认浮点选项与 Box64 一致：`BOX64_DYNAREC_FASTNAN=1`、`BOX64_DYNAREC_FASTROUND=1`（对应 `/dev/xta64` ABI v2 零值 `Native`）。用户可在 `process.env` 或 Box64 rcfile 中把它们设为 `0`/`1`/`2`，经 `/dev/xta64` 固定到整个地址空间；不同浮点、TSO 与特性配置通过 [`CachePool`](cache-and-coherence.md#持久缓存的文件) 按完整 `Target` 分组隔离，均可独立命中 L2 `SHC3` 持久缓存。

| x86 / x64 指令 | 快速路径发射 | 与精确语义差异 | 控制选项 |
|---|---|---|---|
| `ADD/SUB/MUL/DIV/SQRT SS/SD/PS/PD` | 单条 `FADD`/`FSUB`/`FMUL`/`FDIV`/`FSQRT`（标量加 `INS`） | 无效运算产出 A64 正号默认 NaN；不更新 MXCSR 异常位，也不交付 `#XM` | `FASTNAN=1` |
| `UCOMIS`/`COMIS` | `FCMP` + `NZCV`；紧随 `ADC`/`SBB` 用单条 `CSET`，还可与后续分支融合 | IE 不并入 MXCSR，不交付 `#XM` | `FASTNAN=1` |
| 打包 `MIN/MAX PS/PD`、`HADD`/`HSUB`/`ADDSUB`、`CMPSS/SD/PS/PD` | NEON `FCMGT` + `BSL`（保持 ±0.0/NaN 次序）、水平加减与全 16 谓词 `FCMEQ`/`FCMGT`/`FCMGE` | 不更新 MXCSR 异常位，不交付 `#XM` | `FASTNAN=1` |
| `CVTSI2SS`/`SD`、打包 `CVTDQ2PS`/`CVTDQ2PD` | `SCVTF`（标量加 `INS`） | 数值结果一致；PE 不并入 MXCSR | `FASTROUND=1\|2` |
| `CVT(T)SS2SI`/`SD2SI`、打包 `CVT(T)PS2DQ`/`PD2DQ` | `FRINTI`（截断版本省去）+ `FCVTZS` + 无分支 NaN/超范围修正（`0x80000000` / `1 << 63`） | 数值结果一致；IE/PE 不并入 MXCSR | `FASTROUND=1` |
| `CVTSS2SD`/`CVTPS2PD`、`CVTSD2SS`/`CVTPD2PS` | `FCVT`/`FCVTL`/`FCVTN` | NaN 与异常位简化，不交付 `#XM` | `FASTNAN=1`（降精度另需 `FASTROUND=1`） |
| `ROUNDSS/SD/PS/PD` | `FRINTN`/`M`/`P`/`Z`/`I`（标量加 `INS`） | 数值结果一致；IE/PE 不并入 MXCSR | `FASTROUND=1` |
| FMA3（6 族 × 3 排列 × 4 精度 = 60 条） | 标量按 ARMv8 ARM 精确符号映射为 `FMADD`/`FNMSUB`/`FMSUB`/`FNMADD`，向量用 NEON `FMLA`/`FMLS`（`ADDSUB`/`SUBADD` 配合奇偶符号翻转掩码） | 硬件单次舍入；NaN 优先级遵循 A64，不更新 MXCSR 异常位，不交付 `#XM` | `FASTNAN=1` |
| F16C（`VCVTPH2PS`/`VCVTPS2PH`） | ARMv8.0 原生 `FCVTL`/`FCVTL2` 与 `FCVTN`/`FCVTN2`（`VCVTPS2PH` 按 `imm8[2]` 临时覆写并登记恢复 `FPCR.RMode`；寄存器目的写低 128 位后即经 `VectorState::narrow` 切 `next_pc` + `clear_vectors` 防 `dst==source` 异步信号损坏，内存目的走 `emit_x64_simd_store`） | 不更新 MXCSR 异常位，不交付 `#XM` | `VCVTPH2PS`：`FASTNAN=1`；`VCVTPS2PH`：`FASTNAN=1 && FASTROUND=1` |

关闭快速选项后的上述指令，以及 `DPPS`/`DPPD`/`VDPPS`（含 256 位 `VDPPS`；`VDPPD` 仅 128 位），都会走精确路径：常规 SSE/AVX 算术入口先清空 `FPSR` 累计位，按 x86 规则修正 NaN 并逐条把 IE/DE/ZE/OE/UE/PE 并入 `MXCSR`，遇到未屏蔽异常在提交前交付 `#XM`；精确 FMA3（`!x64_fast_nan`，宽内存先检 32 B canonical 边界）与精确 F16C 分别经单次跳板调用纯 Rust `HelperId::Fma`（`u128` 单次舍入、Intel `op1→op2→op3` NaN 优先级与 QNaN 符号保真、Haswell `0*Inf+QNaN` 无 `IE`、完整 `DAZ`/`FTZ`/`MXCSR`/`#XM`）与 `HelperId::F16Convert`（`VCVTPH2PS` 忽略 `DAZ`/`FTZ`，`VCVTPS2PH` 遵守 `imm8[2]`/`MXCSR.RC`/`DAZ`、忽略 `FTZ`、舍入后下溢判定，内存目的延迟提交 MXCSR 防 store 缺页污染）。`RCPPS`/`RCPSS` 与 `RSQRTPS`/`RSQRTSS`（含 VEX 形式）走独立的零异常路径：保存并恢复 `FPCR`/`FPSR`，不修改 `MXCSR` 也不交付 `#XM`（`RSQRT*` 对负非零输入返回 `-QNaN` `0xffc0_0000`）。标量 `MINSS/SD`/`MAXSS/SD` 始终走 4 指令有序热路径（`FCMP`/`B.VS`/`FCSEL`/清 IE），只有真遇到 NaN 时才跳去尾部冷路径。

### 系统与 x87/FP 状态指令

- **`CPUID` 特性分工与动态门控**：发射点（`backend/control/x64/cpuid.rs`）通过 `w23` 将 `Target` 能力位图（`CAPS_AVX`/`CAPS_AVX2`/`CAPS_AES`/`CAPS_PMULL`）传给[冷路径纯 Rust Helper](recovery.md#冷路径-rust-helper-跳板与信号中止)（`helpers/cpuid.rs`），未知叶一律返回 0：
  - **Leaf `0`**：最大基本叶为 `0x0d`（启用 AVX）或 `7`（`EXECUTION_CPU_DISABLE_AVX`），厂商 `"GenuineIntel"`；
  - **Leaf `1`**：固定回报 `SSE..SSE4.2`、`CMPXCHG16B`、`MOVBE`、`POPCNT`（32 位 `Isa::X86` 清除 `SEP`）；动态按宿主 `native_pmull`/`native_aes` 置位 `PCLMULQDQ`/`AES-NI`，按 `CAPS_AVX` 置位 `XSAVE`/`OSXSAVE`/`AVX`/`F16C`，按 `CAPS_AVX && CAPS_AVX2` 置位 `FMA`；
  - **Leaf `7`（`subleaf == 0`）**：固定回报 `BMI1`、`BMI2`、`CLFLUSHOPT`、`SHA`，按 `CAPS_AVX && CAPS_AVX2` 置位 `AVX2`；
  - **Leaf `0x0d`**（仅 `CAPS_AVX` 启用时有效，否则返回全 0）：`subleaf == 0` 返回 `XCR0 = 0x7`（x87+SSE+AVX）及 832 B 区域大小，`subleaf == 1` 返回 `XSAVEOPT`（`EAX = 1`），`subleaf == 2` 返回 YMM 高半部大小 256 B / 偏移 576 B；
  - **Leaf `0x8000_0000..0x8000_0008`**：回报 `LAHF`/`LZCNT`/`PREFETCHW`、`NX`、`RDTSCP`（`Isa::X86` 仅清除 `SYSCALL` 与 `LM`）、Invariant TSC（`0x8000_0007`）与 48 位（`Isa::X64`）/ 32 位（`Isa::X86`）地址宽度。不广告 `ADX`、`CET`、`MPX`、`AVX-512`。
- **`RDTSC` / `RDTSCP`、`PAUSE` 与 CET 占位**：`RDTSC` 与 `RDTSCP` 读取与 Sentry vDSO 同源的 `CNTVCT_EL0` 写入 `EDX:EAX`；`RDTSCP` 在读取前发射 `DMB ISHLD`（`x64_tso != Relaxed` 时）+ `ISB` 防止乱序推测，并清零 `RCX`（`IA32_TSC_AUX = 0`）。`PAUSE`（`F3 90`）发射 A64 `YIELD`；`ENDBR32`/`ENDBR64` 以及关闭 CET 时的 `RDSSPD`/`RDSSPQ` 均当作 NOP 处理。
- **`FXSAVE`/`FXRSTOR`、`XSAVE`/`XSAVEOPT`/`XRSTOR`、`XGETBV` 与 x87**：支持 512 B 16 B 对齐的 `FXSAVE`/`FXRSTOR`（全部 `XMM0–15`、32/64 位 FIP/FDP、完整 80 位 x87 环境；恢复前按掩码 `0x0000ffff` 检查 `MXCSR` 保留位，接受 DAZ 位 6，保留位 16..31 非法报 `#GP`），以及 832 B 64 B 对齐的标准格式 `XSAVE`/`XSAVEOPT`/`XRSTOR`（`XCR0 = 0x7`，严格遵循 `RFBM = XCR0 & EDX:EAX`、当 `RFBM[1] | RFBM[2] != 0` 时独立保存或先校验并恢复 `MXCSR`（不受 `XSTATE_BV[1..2]` 影响，且 `#GP` 前不污染 x87）、保留不在 RFBM 中的 `XSTATE_BV` 位与头部字节 `520..575`，并校验 `XSTATE_BV` 与保留区非零位报 `#GP`）；`XGETBV` 按 Intel SDM 只校验 32 位 `ECX == 0` 并返回 `EDX:EAX = 0:7`。在 `EXECUTION_CPU_DISABLE_AVX` 下，全部 AVX1/AVX2/FMA/F16C/XSAVE/`XGETBV`/`VZERO*` 指令均在编译期按指令特性档位门控为 `#UD`（不影响独立的 BMI1/BMI2 与 SSE 指令）；在 `EXECUTION_CPU_DISABLE_AVX2` 下，AVX1/F16C/XSAVE 正常执行，全部 AVX2 与 FMA3 指令均在块内交付 `#UD`。`WAIT`/`FWAIT` 按 x87 控制字和 Linux x86 优先级交付挂起的浮点异常。
- **x87 内联 A64 双层快路径、块内寄存器缓存与冷桩回退**：高频 x87 指令直接在 Arena 线性执行，不再逐条跨越 `shim_helper_trampoline`（528 B 栈帧与 Rust 软浮点），异常/罕见边界通过产物末尾的冷桩（`X87Fallback` / `X87SlowRun`）无缝回退到原[纯 Rust Helper 跳板](recovery.md#冷路径-rust-helper-跳板与信号中止)：
  - **Tier 1（纯整数位精确，全 `Target` 生效、零 `FPSR` 副作用）**：覆盖 `FLD`（`m32`/`m64`/`m80`/`ST(i)`/常量）、`FILD`（`m16`/`m32`/`m64`）、`FST`/`FSTP`（`ST(i)`/`m32`/`m64`/`m80`，含 RN-even 精确/非精确窄化舍入）、`FIST`/`FISTP`/`FISTTP`（`m16`/`m32`/`m64`，含 `RC=0` RN-even 与 `RC=3` RZ 截断，覆盖 MSVC `_ftol2` 热点）、`FXCH`、`FCHS`/`FABS`、`FFREE`/`FFREEP`、`FINCSTP`/`FDECSTP` 以及 `FCOM`/`FCOMP`/`FCOMPP`/`FUCOM*`/`FTST`/`FCOMI*`/`FUCOMI*`；使用 `LDP` 整槽读取匹配 `STP` 写宽，避免微架构部分存储转发重放；栈溢出/下溢、非规格化、Inf/NaN、未屏蔽异常、非 RN/RZ 舍入或 `FCOMI*` 存在未物化延迟标志时落冷桩；
  - **Tier 2（单指令硬件双精度算术，仅 `FASTNAN=1 && FASTROUND=Native` 生效）**：覆盖 `FADD`/`FSUB`/`FSUBR`/`FMUL`/`FDIV`/`FDIVR`（`m32`/`m64`/`m16int`/`m32int`/`ST(i)` 及弹栈变体），运行期守卫要求 `(FCW & 0x0f3f) == 0x023f`（53 位精度 `PC=2`、RN-even、6 异常全屏蔽）与 `(MXCSR & 0x6000) == 0`（宿主 `FPCR` 为 RN-even）、双输入为 53 位精确 `f64` 或 `±0.0`、除数非零，且结果位于无次正规双舍入的 `[2, 2046]` 正常域或经输入确认的精确零（排除下溢及 `FPCR.FZ=1` 冲刷）；与 SSE `Native` 策略一致，命中该路径的正常域运算清零 `C1` 且不置 `FSW.PE`（`Precise` 模式、64/24 位精度及其他全部边界一律走精确 80 位冷路径 Helper）。多存储提交（`Frame.x87` + `X87_STATUS` / `FXCH` 双槽交换 / `FCOMI*` 标志 + 弹栈）通过 `X87Completion` 保证逐字异步信号零半提交；
  - **块内 `d20..d27` 静态栈深 `f64` 寄存器缓存（仅 `FASTNAN=1 && FASTROUND=Native`、非 Soft-MMU 且连续直线段含 `≥2` 条可缓存 x87 指令时启用）**：在段入口一次性完成 `(FCW & 0x0d3f) == 0x003f`（支持 53 位 `PC=2` 与 24 位 `PC=0`、RN-even、全屏蔽；64 位 `PC=3` 仍走精确 80 位冷运行体）、`(MXCSR & 0x6000) == 0`、含 `FCOMI*` 时检 `x22 == 0`、全段所需槽位 FTW 批量校验与初读槽 80→64 位装入（未命中直接跳转产物尾部 `X87SlowRun` 按常规路径执行），段内以静态 `push_delta` 与双射寄存器置换表将 8 个 x87 槽驻留原生 `d20..d27`（允许穿插纯整数/标量访存指令）：`FXCH`/`FSTP ST(0)`/`FFREE*` 零指令重命名，`FLD`/`FSTP m32` 直接经硬件 `FCVT` 读写（同步消除 `f32` 次正规回退），二元算术与 `FSQRT` 经硬件单/双精度运算并在 `PC=0` 下通过 `FCVT S` 按 24 位舍入（`FLD m64 -> FSTP m64` 保持完整 53 位不变），`FIST`/`FISTP`/`FISTTP`（16/32 位）用无分支范围检查产出精确 x86 整数不确定值（`0x8000` / `0x8000_0000`），`FCOM*`/`FUCOM*`/`FICOM*`/`FTST` 与 `FCOMI*`/`FUCOMI*` 直接单存储提交 `C0/C2/C3` 或 `ZF/PF/CF`，`FNSTSW AX` 按静态 `push_delta`/`clear_c1` 合成实时状态字；仅在段尾一次性将仍存活的脏槽与状态字刷回规范 80 位 `Frame.x87`（段内净弹清零时零槽写回）；段内计算位于 IEEE `f64` 指数域（`[-1022, +1023]`）并沿用当前宿主 `FPCR.FZ`（与 Box64/FEX `f64` 快速模式一致；`Precise` 模式及 `PC=3` 仍保持完整 80 位精确路径）；全段任意字同步缺页/异步中断均经 `X87CacheState` 幂等重建精确 80 位现场。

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

宽向量操作用 `Q28–31` 保存原值、`Q24–27` 暂存待提交的高半部。传统 128 位整数 SSE 内存源强制检查 16 B 对齐（未对齐报 `#GP`），`MOVDQU`/`LDDQU` 与 VEX 指令允许未对齐。向量访存读进 `V16` 之后的异步重启与多状态原子提交规则见[精确异常与恢复](recovery.md#精确异常与恢复)。

| 类别 | 已映射代表指令与 NEON 发射要点 |
|---|---|
| 数据搬运、广播与 Gather | `MOVDQA`/`U`、`LDDQU`/`VLDDQU`、`MOVAPS`/`U`、`MOVAPD`/`U`、`MOVD`/`Q`（按编码清高位）、`INSERTPS`/`EXTRACTPS`、`MOVDDUP`/`MOVSHDUP`/`MOVSLDUP`、`VBROADCASTSS`/`SD`/`F128`/`I128`、`VPBROADCASTB`/`W`/`D`/`Q`、`MOVNT*`（含 MMX `MOVNTQ`）、`MASKMOVQ`/`MASKMOVDQU`/`VMASKMOVDQU`（逐字节按 bit 7 写 `[rDI + lane]`、屏蔽字节不访存、不修改 YMM 高位；`MASKMOVQ` 完成 MMX 状态转换；`VMASKMOVDQU` 校验 `VEX.L=0` 与 `VEX.vvvv=1111b`）、`VMASKMOV*`/`VPMASKMOV*`（关闭的 lane 不算地址也不查权限）；**8 条 AVX2 VSIB Gather**（`VGATHER{D,Q}{PS,PD}` / `VPGATHER{D,Q}{D,Q}`：校验 `dst`/`mask`/`index` 重叠与 16 位寻址 `#UD`，访存前即清零未用高位 `mask`，逐 lane 经 TSO/Soft-MMU 加载并按序清零已完成及禁用 lane 的 `mask`，满足缺页重启、异步信号逐字幂等恢复与 `BUS_ADRALN` 自愈，`VGATHERQPS`/`VPGATHERQD` 精确清零未使用高位） |
| 浮点算术、FMA3 与 F16C | `ADD`/`SUB`/`MUL`/`DIV`/`SQRT`/`MIN`/`MAX`、`HADD`/`HSUB`/`ADDSUB`（含 `HSUBPS`/`ADDSUBPS`）、`RSQRTPS`/`RSQRTSS`/`RCPPS`/`RCPSS`、`DPPS`/`DPPD`/`VDPPS`（含 256 位）、**FMA3 全部 60 条操作码**（`VFMADD`/`VFMSUB`/`VFNMADD`/`VFNMSUB`/`VFMADDSUB`/`VFMSUBADD` × `132`/`213`/`231`）与 **F16C**（`VCVTPH2PS`/`VCVTPS2PH`） |
| 整数逻辑/加减/乘/比较与 SSE4.1 | `PAND`/`N`、`POR`/`PXOR`、`AND`/`OR`/`XOR PS/PD`、`PADD`/`SUB B/W/D/Q`、`PMULLW`/`D`、`PMULHW`/`HUW`、`PMULDQ`/`UDQ`、`PMADDWD`（32 位回绕不饱和）、`PCMPEQ`/`GT B/W/D/Q`（`CMEQ`/`CMGT`）、`MPSADBW`、`PHMINPOSUW`、`PCMP*STR*` / `VPCMP*STR*` |
| 移位、掩码与测试 | `PSLL`/`RL`/`RA W/D/Q`（内存计数读 128 位只取低 64 位，限幅后 `USHL`/`SSHL`，不改 `NZCV`/`FPSR`）、`PSLL`/`RLDQ`（`EXT`）、`VPSLL`/`RL`/`RAV D/Q`、`PMOVMSKB`/`MOVMSKPS`/`PD`（7/5/4 指令无常量池）、`VPTEST`/`VTESTPS`/`PD`（256 位合并两半部写 ZF/CF） |
| 重排与混合 | `PUNPCKL`/`H`（`ZIP1`/`ZIP2`）、`PSHUFD`/`PSHUFLW`/`HW`（编译期选最优序列）、`VPERM2F`/`I128`、`VINSERT`/`EXTRACT F/I128`、`VPERMQ`/`PD`、`VPERMD`/`PS`（双寄存器 `TBL`）、变量 `VPERMILPS`/`PD`（单寄存器 `TBL`）、`PBLENDW`/`VBLENDPS`/`PD`/`VPBLENDD` |
| 精度、整数转换与加密 | `CVTSS2SD`/`CVTSD2SS`、`CVTDQ2PS`/`CVTPS2PD`/`CVTDQ2PD`/`CVTPD2PS`（`SCVTF`/`FCVTL`/`FCVTN`）、`CVT(T)PS2DQ`/`CVT(T)PD2DQ`（默认 `FASTROUND=1` 走无分支饱和修正快路径；精确模式跨两半部累计状态，在最终 PC 一次性提交 `MXCSR`）；128 位 `AES-NI`/`PCLMULQDQ` 及 VEX `VAES*`/`VPCLMULQDQ`（受宿主原生 `AES`/`PMULL` 特性门控，缺失时在块内返回 `UnsupportedInstruction` 边界）；`VLDMXCSR`/`VSTMXCSR` |

未映射的指令（如 AVX-512 或部分罕见 MMX/x87 形式）明确返回 `UnsupportedInstruction` 边界，无解释器回退且不终止 Executor。完整程序运行能力与实测开销见[验收结果](../../results/acceptance.md)与[普通程序指令执行成本](../../results/shim.md)。
