# x86 / x64 前端：指令语义、内存序、浮点与向量

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [x86 / x86_64 兼容层](x64-compat.md) · [代码生成](codegen.md) · [精确恢复](recovery.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/`

**shim 用 `yaxpeax-x86` 统一译码 32 位 `i386`（`Isa::X86`）与 64 位 `x86_64`（`Isa::X64`）指令并直接生成 A64 机器码，与 A64 前端共用后端、运行时、三级独立跳转表与精确恢复机制。** Box64 dynarec 不参与这条路径；尚未支持的指令明确返回 `Unsupported`，无解释器回退。

```mermaid
flowchart TB
    E["i386 / x86_64 ELF"] --> X["xta64：ELF32/ELF64 装载与库兼容"]
    X --> D["shim：yaxpeax-x86（X86/X64）译码与区域分析"]
    D --> A["生成 A64 机器码（含 NEON / LSE）"]
    A --> R["原生执行与精确故障恢复"]
    R -->|"SYSCALL / INT 0x80 / 包装库调用"| X
    X --> S["A64 系统调用路径 → Sentry"]
```

## 能力与限制总览

| 关注点 | 当前行为 |
|---|---|
| 普通访存 | 不为每次 load/store 加屏障，不提供完整 x86 TSO 顺序（对应 `BOX64_DYNAREC_STRONGMEM=0`） |
| 原子操作 | 对齐与 16 字节内未对齐用原生 LSE / LL-SC；跨 16 字节边界依赖同进程排他执行 |
| 浮点 | 默认快速路径与 Box64 默认一致（`FASTNAN=1`/`FASTROUND=1`），可切精确路径 |
| 整数与字符串 | 按位宽提交，RFLAGS 延迟计算 + 局部原生标志融合，`REP` 按迭代恢复 |
| 向量（SIMD） | 已映射 SSE/VEX 指令直接生成 NEON（256 位分半）；**完整 AVX/AVX2 未实现** |
| 控制流与栈 | 使用 guest 真实栈，无影子返回栈；支持 48/57 位 canonical 地址检查 |
| 处理器特性 | `CPUID` 不广告 AVX、XSAVE、RDTSCP、CET 或 MPX；用户态 `HLT`/无权 `IN` 在原 RIP 报 `#GP(0)` |
| 32 位 `Isa::X86` 模式 | 共享同一后端与恢复表，默认 32 位操作数与地址（含 32 位截断回绕与 `ESP` 栈指针）、`PUSHAD`/`POPAD`/`ENTER`/`LOOP`/`XLAT`/`LAHF`/`SAHF`/BCD/`ARPL`、段选择子同步（`SegmentLoad`）、14/28/94/108 B x87 环境与超越函数；不暴露 `R8–R15`/`XMM8–XMM15` 且 `CPUID` 不广告 `SEP`/`SYSCALL`/`LM` |
| 故障 ABI | 精确重建 guest 现场，部分信号信息仍反映 A64 宿主，不等同完整 x86/x64 Linux 异常 ABI |

---

## 控制流、调用与标志

### 区域扫描、真实栈与地址检查

- **区域扫描**：`Block::scan` 从任意字节入口沿 1–15 字节（[Intel 长度上限](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2a-manual.pdf#page=54)）真实指令长度收集直接 `JMP`/`Jcc` 与顺序后继，支持重叠指令流与 16 KiB 跨度预算；缺失/截断/未实现后继留给冷取码，实际到达才报错。`CALL`/`RET` 与间接 `JMP` 结束扫描。
- **near `CALL` / `RET` / `JMP`**：`CALL` 先按旧寄存器/有效地址捕获目标，再将下一条 PC 压入 `[RSP-8]`（压栈失败保留原 PC 与原 RSP；压栈成功恢复目标 PC 与新 RSP）。`RET` 读真实 `[RSP]`（`C2 imm16` 零扩展累加弹栈），读取/查表期间恢复原 PC 与原 RSP，弹栈后恢复目标 PC 与新 RSP。区域外 `Jcc` 将出口放产物尾部，不转移路径直落下一条指令。
- **普通 store 与跨页读改写**：`PUSH`/`CALL`/`MOV`/SIMD 普通 store 直接用单条 `STR` 提交（跨 4 KiB 页非原子，仅在最终交付 guest SIGSEGV/SIGBUS 时可能见前页已改，与 Box64 相同）。宽度 > 1 字节的读改写内存目的（`ADD [mem]`、`INC`/`NEG`/移位/`ADC`/`BTS`）、字符串与原子操作若可能跨页，先用 3 条指令检测跨页并对两端做同值字节原子写探测（LSE `CASB WZR,WZR` 或 `LDXRB`/`STXRB` 循环，1 字节写直接跳过），确认两端可写后再改写。
- **Canonical 地址与编码边界**：编译目标显式选 48 位或 57 位线性地址模型；非 canonical 动态控制在栈副作用提交前交付 `#GP`（Linux `SIGSEGV`/`SI_KERNEL`）。`66` 前缀的 near `CALL`/`RET`/间接 `JMP` 与 `F3 C2` 明确报 `Unsupported`；`F2 BND`/`F3 NOTRACK` 视为无操作；TF 单步、AC 对齐检查与 CET/MPX 未验收。

### 延迟标志与原生标志融合

- **延迟标志与死标志省略**：4 字延迟记录（驻留 `x19–x22`）、写回时机与 `SAFEFLAGS=1` 死标志省略规则统一见 [x64 的延迟标志](recovery.md#x64-的延迟标志)（逻辑运算未定义 AF 物化取 0）。32/64 位死标志 `ADD`/`SUB`/`AND`/`OR`/`XOR` 立即数形式直接发射不设标志的 A64 立即数 ALU（`ADD`/`SUB`/`AND`/`ORR`/`EOR`），死标志 `CMP`/`TEST` 直接省略。
- **NZCV 快路、立即数直编与非相邻原生标志融合**：同一直线片段内跨过不改写 NZCV 的指令保留直接 NZCV 快路；32/64 位 `CMP`/`TEST` 立即数直接编码 24 位正负 `SUBS`/`ADDS`（含移位 12 位）与逻辑立即数 `TST`。原生标志融合覆盖生产者 `CMP`/`TEST`、32/64 位 `ADD`/`SUB`/`AND`/`OR`/`XOR`/`INC`/`DEC`（`INC`/`DEC` 要求消费者不读 CF 且链后 CF 已死）及 `FASTNAN` 标量 `UCOMIS`/`COMIS`，支持单读取者与多消费者链（中间 `Jcc` 跳转分支 `live_in == 0`，或中间不破坏标志的 `CMOVcc`/`SETcc`），跨距至多 8 条不改标志指令（`Load`/`Store`/`Move`/`Extend`/`Address`/纯寄存器 `Push`/`Pop`/`Nop`/`Pause`）；后续路径标志均死时只设 NZCV 不写延迟记录（对应 `BOX64_DYNAREC_NATIVEFLAGS`）。此外，32/64 位单消费 `TEST r, r + JE/JNE` 直接融合为单条 `CBZ`/`CBNZ`（省去 `TST`）。
- **按需标志求值与移位旋转**：合流与任意入口只按 `Jcc`/`SETcc`/`CMOVcc` 实际需求计算所需标志（`x16`/`x17` 临时，不物化全部 RFLAGS）；旋转、带进位与双移位求值放产物尾部。移位/旋转计数截为 5/6 位，有效计数为 0 不改标志（32 位目的仍清高 32 位）；连续普通 `ROL`/`ROR` 与移位后旋转复用打包标志。

---

## 整数、部分寄存器与字符串

| 写入 / 操作 | 语义与发射 |
|---|---|
| 部分寄存器 | `AL–R15B`/`AX–R15W` 仅替换低 8/16 位；`AH/CH/DH/BH` 替换位 8–15（REX 下为 `SPL/BPL/SIL/DIL`）；32 位写清高 32 位。`MOVZX`/`MOVSX`/`MOVSXD` 用 `UBFX`/`SBFX`（16 位加 `BFI`）；`66+MOVSXD` 内存形式因 Intel/AMD 差异报 `Unsupported` |
| 整数算术与内存 ALU | 8/16 位移至 W 高端运算使 NZCV 直接表达符号/零/进位/溢出后再右移归位；内存 ALU 先算地址并捕获另一输入再读内存，读成功后恢复用捕获值完成写回不重读内存；非 LOCK 内存目的用普通 `LDR`/`STR` |
| 位计数与 `CMOV` / `SETcc` | `POPCNT` 采用 4 指令 NEON（`FMOV` + `CNT` + `ADDV` + `UMOV`）；`POPCNT`/`BSF`/`BSR` ZF 取决于源是否为 0（零源保留原目的）；`LZCNT`/`TZCNT` ZF 取决于计数是否为 0。`CMOV` 内存源无论条件真假必读，32 位条件假亦清高 32 位；寄存器形式直接 `CSEL`，内存形式先 `CSET` 捕获条件再读内存；`SETcc` 用 `CSET` + 合并/存储无分支提交 |
| 字符串与 `REP` | `MOVS`/`LODS`/`CMPS` 源保留 FS/GS 前缀，`STOS`/`SCAS` 与目的用 ES 零基址；32 位地址先截断偏移再加 64 位段基址；`RCX == 0` 在取源地址前结束；64 位正向（`DF=0`）`REP STOSB` 在页内走 16 B NEON 批量写循环（`DUP V16.16B` + `STR Q16`，跨 4 KiB 页界回退逐字节）；`REP` 按迭代精确恢复 |

---

## 内存序与原子操作

```mermaid
flowchart TB
    A["x64 访存与屏障指令"] --> B{"操作类型"}
    B -->|"普通读写"| C["地址平移后直接访存<br/>（A64 弱内存序 STRONGMEM=0）"]
    B -->|"LFENCE / MFENCE / SFENCE"| G["发射 DMB LD / DMB SY / DMB ST"]
    B -->|"LOCK 前缀或 XCHG"| D{"操作数地址边界"}
    D -->|"对齐或 16 B 内未对齐"| E["DMB ISH + LSE / LL-SC + DMB ISH"]
    D -->|"跨越 16 字节边界"| F["排空同进程执行会话后<br/>进程内排他执行"]
```

### x64 内存序（`STRONGMEM=0`）

- **普通访存**：普通 load/store、内存 ALU、`PUSH`/`POP`、`CALL`/`RET`、字符串与 SIMD/FP 访存不插 `DMB`，不保证 x86 TSO 的 Load→Load、Load→Store、Store→Store 顺序。依赖 TSO 而不使用 `LOCK`/`XCHG`/fence 的无锁并发算法（如普通 `MOV` 实现的 acquire/release 或 seqlock）在多核上可能观察到重排（`xta64` 包装的 pthread 库走 A64 原生同步不受影响）。
- **屏障与原子**：`LOCK` 读改写、内存 `XCHG`（隐式 LOCK）与 `LOCK CMPXCHG*` 前后各插 `DMB ISH`；`LFENCE`/`MFENCE`/`SFENCE` 分别映射 `DMB LD`/`DMB SY`/`DMB ST`。[`x64_ordering.rs`](../../../runtime/executor/rust/src/runtime/tests/x64_ordering.rs) 在多核上验证 `LOCK` 与 fence 禁止 MP/LB/SB 重排。

### x64 原子访存与跨 16 字节排他路径

| 地址范围 | 提交与恢复 |
|---|---|
| 按操作数宽度对齐 | 原生 LSE 或独占读写循环；`CMPXCHG` 失败也产生写周期，`CMPXCHG16B` 要求 16 字节对齐 |
| 未对齐但完整落在 16 字节对齐范围内 | 先在原操作数地址做同值字节写探测保留真实故障地址，再用 `CASPAL` 或 `LDAXP`/`STLXP` 原子更新整 16 字节（借用 `x0–x3` 并记录恢复点） |
| 跨越 16 字节边界 | 完整退场，通过执行线程私有 socketpair `FASYNC` 通知排空同进程全部已登记原生执行会话，取得排他许可后单步提交并从原产物续点重入 |

**保证范围仅限同进程经 shim 登记的执行会话**；跨进程共享内存的跨 16 字节未对齐原子操作未解决。

---

## 浮点运算与处理器状态

### SSE 浮点快速与精确双路径

x86/x64 运行期间 A64 `FPCR` 的 RMode/FZ 始终与 `MXCSR` 同步（`LDMXCSR`/`FXRSTOR`/`XRSTOR` 与进入 x86/x64 时同步）。默认配置与 Box64 相同（`BOX64_DYNAREC_FASTNAN=1`、`BOX64_DYNAREC_FASTROUND=1`，可在 `process.env` 或 Box64 rcfile 设为 `0`/`1`/`2`，经 `/dev/xta64` 固定至整个地址空间；非默认选项不入持久缓存）：

| x64 指令 | 快速路径发射 | 与 x86 精确语义差异 | 控制选项 |
|---|---|---|---|
| `ADD/SUB/MUL/DIV/SQRT SS/SD/PS/PD` | 单条 `FADD/FSUB/FMUL/FDIV/FSQRT`（标量加 `INS`） | 无效运算产 A64 正号默认 NaN；不更新 MXCSR 异常位，不交付 `#XM` | `FASTNAN=1` |
| `UCOMIS`/`COMIS` | `FCMP` + NZCV（紧随 `ADC`/`SBB` 用单条 `CSET`；可与后续分支原生融合） | IE 不并入 MXCSR，不交付 `#XM` | `FASTNAN=1` |
| 打包 `MIN/MAX PS/PD`、`HADD`/`HSUB`/`ADDSUB`、`CMPSS/SD/PS/PD` | NEON `FCMGT`+`BSL`（保持 ±0.0/NaN 次序）、水平加减与全 16 谓词 `FCMEQ`/`FCMGT`/`FCMGE`（+ `NOT`） | 不更新 MXCSR 异常位，不交付 `#XM` | `FASTNAN=1` |
| `CVTSI2SS`/`SD`、打包 `CVTDQ2PS`/`CVTDQ2PD` | `SCVTF`（标量加 `INS`） | 结果一致；PE 不并入 MXCSR | `FASTROUND=1\|2` |
| `CVT(T)SS2SI`/`SD2SI`、打包 `CVT(T)PS2DQ`/`PD2DQ` | （`FRINTI` +）`FCVTZS` + 无分支 NaN/超范围修正（`0x80000000`/`1<<63`） | 结果一致；IE/PE 不并入 MXCSR | `FASTROUND=1` |
| `CVTSS2SD`/`CVTPS2PD`、`CVTSD2SS`/`CVTPD2PS` | `FCVT`/`FCVTL`/`FCVTN` | NaN/异常位简化，不交付 `#XM` | `FASTNAN=1`（降精度另需 `FASTROUND=1`） |
| `ROUNDSS/SD/PS/PD` | `FRINTN/M/P/Z/I`（标量加 `INS`） | 结果一致；IE/PE 不并入 MXCSR | `FASTROUND=1` |

精确路径覆盖关闭快速选项的上述指令以及 `DPPS`/`DPPD`/`RCPPS`：入口清 FPSR 累计位，按 x86 规则修正 NaN 并逐条并入 IE/DE/ZE/OE/UE/PE，未屏蔽异常在提交前交付 `#XM`。标量 `MINSS/SD`/`MAXSS/SD` 始终走 4 指令有序热路径（`FCMP`/`B.VS`/`FCSEL`/清 IE），仅 NaN 跳尾部冷路径。

### 系统与 x87/FP 状态指令

- `CPUID`：报告实际实现的基础 SSE/SSE2 等，不广告 AVX/XSAVE/RDTSCP/CET/MPX，未知叶返回 0；与 x87、`PCMP*STR*`、标量 SHA、128÷64 长除法、`PDEP`/`PEXT` 统一经纯 Rust 冷路径 Helper 跳板执行（见[冷路径 Rust Helper](recovery.md#精确异常与恢复)）。
- `RDTSC`：读取与 Box64/Sentry vDSO 一致的 `CNTVCT_EL0` 计数域写入 `EDX:EAX`。
- `PAUSE`（`F3 90`）：发射 A64 `YIELD`（避免自旋等待退化忙等）；`ENDBR64` 与禁用 CET 时的 `RDSSPD/Q` 为 NOP。
- `FXSAVE`/`FXRSTOR`：512 字节 16 字节对齐映像，支持全部 XMM0–15、32/64 位 FIP/FDP 与完整 x87 环境；恢复前校验 `MXCSR` 保留位（掩码 `0x0000ffbf`，非法报 `#GP`）；`WAIT`/`FWAIT` 按 x87 控制字与 Linux x86 优先级交付挂起浮点异常。

---

## SIMD 向量数据路径

```mermaid
flowchart TB
    Y["256 位 YMM 向量输入"] --> L["低 128 位<br/>常驻原生 V0–15"] & H["高 128 位<br/>保存于 Frame.q16–31"]
    L & H --> N["NEON 分两半计算<br/>（借用 V16–31 临时寄存器）"]
    N --> R["按指令语义提交结果<br/>（VEX.128 自动清零高 128 位）"]
```

`XMM0–15` 固定驻留原生 `V0–15`，`YMM0–15` 高 128 位存 `Frame.q16–31`；宽操作用 `Q28–31` 保原值、`Q24–27` 保待提交高半部，确保恢复只见原始或完整状态。传统 128 位整数 SSE 内存源强制检查 16 字节对齐（违规 `#GP`），`MOVDQU` 等允许未对齐。内存源读入临时 `V16` 后立即切回非访存点，提交架构状态前遇异步通知统一按原指令 PC 重启；多状态提交（向量/GPR/RFLAGS + MXCSR）仅在结果算完后经零数学纯提交记录原子收尾（见[精确异常与恢复](recovery.md#精确异常与恢复)）。

| 类别 | 已映射代表指令与 NEON 发射要点 |
|---|---|
| 数据搬运与广播 | `MOVDQA/U`、`MOVAPS/U`、`MOVAPD/U`、`MOVD/Q`（按编码清高位）、`MOVDDUP`/`MOVSHDUP`/`MOVSLDUP`、`VBROADCASTSS/SD/F128/I128`、`VPBROADCASTB/W/D/Q`、`MOVNT*`（按对齐普通 `LDR`/`STR`，非 TSO）、`VMASKMOV*`/`VPMASKMOV*`（关闭 lane 不算地址不查权） |
| 整数逻辑/加减/乘/比较 | `PAND/N`/`POR`/`PXOR`、`AND/OR/XOR PS/PD`、`PADD/SUB B/W/D/Q`、`PMULLW/D`、`PMULHW/HUW`、`PMULDQ/UDQ`、`PMADDWD`（32 位回绕不饱和）、`PCMPEQ/GT B/W/D/Q`（`CMEQ`/`CMGT`） |
| 移位、掩码与测试 | `PSLL/RL/RA W/D/Q`（内存计数读 128 位仅用低 64 位，限幅后 `USHL`/`SSHL`，不改 NZCV/FPSR）、`PSLL/RLDQ`（`EXT`）、`VPSLL/RL/RAV D/Q`、`PMOVMSKB`/`MOVMSKPS/PD`（7/5/4 条指令无常量池）、`VPTEST`/`VTESTPS/PD`（256 位合并两半部写 ZF/CF） |
| 重排与混合 | `PUNPCKL/H`（`ZIP1`/`ZIP2`）、`PSHUFD`/`PSHUFLW/HW`（编译期选最优序列）、`VPERM2F/I128`、`VINSERT/EXTRACT F/I128`、`VPERMQ/PD`、`VPERMD/PS`（双寄存器 `TBL`）、变量 `VPERMILPS/PD`（单寄存器 `TBL`）、`PBLENDW`/`VBLENDPS/PD`/`VPBLENDD` |
| 精度与整数转换 | `CVTSS2SD`/`CVTSD2SS`、`CVTDQ2PS`/`CVTPS2PD`/`CVTDQ2PD`/`CVTPD2PS`（`SCVTF`/`FCVTL`/`FCVTN`）、`CVT(T)PS2DQ`/`CVT(T)PD2DQ`（默认 `FASTROUND=1` 走无分支饱和修正快路径；精确模式跨两半部累计 FP 状态并于最终 PC 一次性提交 MXCSR） |

未映射的 SSE/AVX/AVX2、MMX 与 x87 形式明确报未实现，不回退解释器。完整程序运行能力与验收覆盖见[验收结果](../../results/acceptance.md)与[执行端实测](../../results/shim.md)。
