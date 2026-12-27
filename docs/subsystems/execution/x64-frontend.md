# x86 / x64 前端：指令语义、内存序、浮点与向量

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [x86 / x86_64 兼容层](x64-compat.md) · [Wine ARM64EC / WoW64](wine-compat.md) · [代码生成](codegen.md) · [精确恢复](recovery.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/`

shim 用 `yaxpeax-x86` 统一译码 32 位 `i386`（`Isa::X86`）与 64 位 `x86_64`（`Isa::X64`）指令并直接生成 A64 机器码，与 A64 前端共用后端、运行时、三种 ISA 各自独立的两级跳转表与精确恢复机制。尚未支持的指令明确返回 `Unsupported`，无解释器回退。

```mermaid
flowchart TB
    G["x86 / x64 客体代码<br/>（Linux ELF / Wine PE）"] --> D["shim：yaxpeax-x86（X86 / X64）译码与区域分析"]
    D --> A["生成 A64 机器码（含 NEON / LSE）"]
    A --> R["原生执行与精确故障恢复"]
    R -->|"SYSCALL 白名单直通"| K["platform/asl → Sentry"]
    R -->|"未直通 SYSCALL / INT / 库回调"| C["调用方兼容层<br/>（Box64/Box32 或 Wine DLL）"]
    C --> K
```

## 能力与限制总览

| 关注点 | 当前行为 |
|---|---|
| 普通访存 | 不为普通 load/store 插入屏障，不提供完整 x86 TSO 顺序（对应 `BOX64_DYNAREC_STRONGMEM=0`） |
| 原子操作 | 对齐与 16 字节内未对齐使用原生 LSE / LL-SC；跨 16 字节边界依赖同进程排他执行 |
| 浮点 | 默认快速路径与 Box64 一致（`FASTNAN=1`/`FASTROUND=1`），可切精确路径 |
| 整数与字符串 | 按位宽提交，RFLAGS 延迟计算加局部原生标志融合，`REP` 按迭代精确恢复 |
| 向量（SIMD） | 已映射 SSE/VEX 指令直接生成 NEON（256 位分半）；**完整 AVX/AVX2 未实现** |
| 控制流与栈 | 使用 guest 真实栈，无影子返回栈；64 位支持 48/57 位 canonical 地址检查，32 位按 32 位回绕 |
| 处理器特性 | `CPUID` 按 `Isa::X64`/`Isa::X86` 区分特性，两者均不广告 AVX、XSAVE、RDTSCP、CET 或 MPX；用户态 `HLT` 或无权 `IN` 在原 PC 报 `#GP(0)` |
| 32 位 `Isa::X86` 模式 | 共用后端与恢复表，默认 32 位操作数/地址与 `ESP` 栈指针，覆盖 `PUSHAD`/`POPAD`/`ENTER`/`LOOP`/`XLAT`/`LAHF`/`SAHF`/BCD/`ARPL`、`SegmentLoad`、14/28/94/108 B x87 环境与超越函数；不暴露 `R8–R15` 与 `XMM8–XMM15` |
| 故障 ABI | 精确重建 guest 现场，部分信号信息仍反映 A64 宿主，不等同完整 x86/x64 Linux 异常 ABI |

---

## 控制流、调用与标志

### 区域扫描、真实栈与地址检查

- **区域扫描**：`Block::scan` 从任意字节入口按 1–15 字节（[Intel 长度上限](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2a-manual.pdf#page=54)）真实指令长度收集直接 `JMP`/`Jcc` 与顺序后继，支持重叠指令流与 16 KiB 跨度预算。缺失、截断或未实现后继留给冷取码，实际到达才报错；`CALL`/`RET` 与间接 `JMP` 结束扫描。
- **near `CALL` / `RET` / `JMP`**：
  - **64 位 `Isa::X64`**：`CALL` 先按旧寄存器或有效地址捕获目标，再将下一条 PC 压入 `[RSP-8]`；`RET` 读取真实 `[RSP]` 并按 `C2 imm16` 零扩展累加弹栈。压栈失败保留原 PC 与原 `RSP`，压栈成功后恢复目标 PC 与新 `RSP`。
  - **32 位 `Isa::X86`**：`CALL` 与 `RET` 使用 4 字节槽 `[ESP-4]` 与 `[ESP]`，栈指针与转移目标均按 32 位截断回绕，不做 64 位 canonical 检查。
  - **区域外分支**：区域外 `Jcc` 将出口统一下沉至产物尾部冷区，不转移路径直落下一条指令。
- **普通 store 与跨页读改写**：`PUSH`/`CALL`/`MOV` 与 SIMD 普通 store 用单条 `STR` 提交；跨 4 KiB 页写入非原子，仅在最终交付 guest `SIGSEGV`/`SIGBUS` 时可能观察到前页已改，与 Box64 一致。宽度大于 1 字节的读改写内存目的（如 `ADD [mem]`、`INC`/`NEG`/移位/`ADC`/`BTS`）、字符串与原子操作可能跨页时，先用 3 条指令检测跨页并对两端执行同值字节原子写探测（LSE `CASB WZR, WZR` 或 `LDXRB`/`STXRB` 循环），确认两端可写后再修改。
- **Canonical 地址与编码边界**：64 位编译目标显式选择 48 位或 57 位线性地址模型，非 canonical 动态控制目标在栈副作用提交前交付 `#GP`（Linux `SIGSEGV`/`SI_KERNEL`）。`66` 前缀的 near `CALL`/`RET`/间接 `JMP` 与 `F3 C2` 明确报 `Unsupported`；`F2 BND` 与 `F3 NOTRACK` 视作无操作；TF 单步、AC 对齐检查与 CET/MPX 未验收。

### 延迟标志与原生标志融合

4 字延迟记录（驻留 `x19–x22`）、写回时机、恢复约束与 `SAFEFLAGS=1` 活跃度边界见[x64 的延迟标志](recovery.md#x64-的延迟标志)（逻辑运算未定义 AF 物化取 0）。本前端在代码生成阶段执行四类标志优化：

- **死标志精简发射**：死标志寄存器目的 `ADD`/`SUB`/`AND`/`OR`/`XOR`（含 32/64 位立即数形式）、`INC`/`DEC`/`NEG`、移位与旋转仅发射运算本身。死标志双/三操作数 `IMUL` 只发射单条 `MUL` 求低半积；死标志 `CMP`/`TEST` 整条省略；内存读改写跳过延迟记录写回并保留跨页探测。
- **NZCV 快路与立即数直编**：直线片段内跨过不改写 `NZCV` 的指令保留直接 `NZCV` 快路。32/64 位 `CMP`/`TEST` 立即数直接编码 24 位正负 `SUBS`/`ADDS`（含移位 12 位）与逻辑立即数 `TST`。
- **非相邻原生标志融合**：覆盖生产者 `CMP`/`TEST`、32/64 位 `ADD`/`SUB`/`AND`/`OR`/`XOR`/`INC`/`DEC`（`INC`/`DEC` 要求消费者不读 CF 且链后 CF 已死）及 `FASTNAN` 标量 `UCOMIS`/`COMIS`。支持单读者与多消费者链（中间 `Jcc` 分支 `live_in == 0` 或不破坏标志的 `CMOVcc`/`SETcc`），跨距至多 8 条不改标志指令；后续标志均死时只设 `NZCV` 不写延迟记录，对应 `BOX64_DYNAREC_NATIVEFLAGS`。
- **`TEST + Jcc` 融合**：32/64 位单消费 `TEST r, r + JE/JNE` 直接融合为单条 `CBZ`/`CBNZ`，省去 `TST`。

合流与任意入口按 `Jcc`/`SETcc`/`CMOVcc` 实际需求仅求所需标志（用 `x16`/`x17` 临时计算，不物化完整 RFLAGS），旋转、带进位与双移位求值放在产物尾部。移位与旋转计数截为 5/6 位，有效计数为 0 时不改标志，32 位目的仍清高 32 位；连续普通 `ROL`/`ROR` 与移位后旋转复用打包标志。

---

## 整数、部分寄存器与字符串

| 写入 / 操作 | 语义与发射 |
|---|---|
| 部分寄存器 | `AL–R15B`/`AX–R15W` 仅替换低 8/16 位；`AH`/`CH`/`DH`/`BH` 替换位 8–15，带 REX 时对应 `SPL`/`BPL`/`SIL`/`DIL`；32 位写清高 32 位。`MOVZX`/`MOVSX`/`MOVSXD` 用 `UBFX`/`SBFX`（16 位加 `BFI`）；`66+MOVSXD` 内存形式因 Intel/AMD 差异报 `Unsupported` |
| 整数算术与内存 ALU | 8/16 位移至 W 高端运算使 `NZCV` 直接表达符号、零、进位与溢出后再右移归位；内存 ALU 先算地址并捕获另一输入再读内存，非 `LOCK` 内存目的用普通 `LDR`/`STR` |
| 位计数 | `POPCNT` 用 4 指令 NEON（`FMOV` + `CNT` + `ADDV` + `UMOV`）。`POPCNT`/`BSF`/`BSR` 的 ZF 取决于源是否为 0（零源保原目的）；`LZCNT`/`TZCNT` 的 ZF 取决于计数是否为 0 |
| `CMOV` 与 `SETcc` | `CMOV` 内存源无论真假必读，32 位条件假亦清高 32 位；寄存器形式用 `CSEL`，内存形式先 `CSET` 捕获条件再读内存。`SETcc` 用 `CSET` 加合并/存储无分支提交 |
| 字符串与 `REP` | `MOVS`/`LODS`/`CMPS` 源保留 FS/GS 前缀，`STOS`/`SCAS` 与目的用 ES 零基址；32 位地址先截断偏移再加段基址；`RCX == 0` 在取源地址前结束；64 位正向（`DF=0`）`REP STOSB` 页内走 16 B NEON 批量写循环（`DUP V16.16B` + `STR Q16`），跨 4 KiB 页界回退逐字节 |

---

## 内存序与原子操作

```mermaid
flowchart TB
    A["x86 / x64 访存与屏障指令"] --> B{"操作类型"}
    B -->|"普通读写"| C["地址平移后直接访存<br/>（A64 弱内存序 STRONGMEM=0）"]
    B -->|"LFENCE / MFENCE / SFENCE"| G["发射 DMB LD / DMB SY / DMB ST"]
    B -->|"LOCK 前缀或 XCHG"| D{"操作数地址边界"}
    D -->|"对齐或 16 B 内未对齐"| E["DMB ISH + LSE / LL-SC + DMB ISH"]
    D -->|"跨越 16 字节边界"| F["排空同进程执行会话后<br/>进程内排他执行"]
```

### x64 内存序（`STRONGMEM=0`）

- **普通访存**：普通 load/store、内存 ALU、`PUSH`/`POP`、`CALL`/`RET`、字符串与 SIMD/FP 访存不插 `DMB`，不保证 x86 TSO 的 Load→Load、Load→Store、Store→Store 顺序。依赖 TSO 而不使用 `LOCK`/`XCHG` 或屏障的无锁算法在多核上可能观察到重排；由 `xta64` 包装的 pthread 库走 A64 原生同步，不受影响。
- **屏障与原子**：`LOCK` 读改写、内存 `XCHG`（隐式 `LOCK`）与 `LOCK CMPXCHG*` 前后各插 `DMB ISH`；`LFENCE`/`MFENCE`/`SFENCE` 分别映射 `DMB LD`/`DMB SY`/`DMB ST`。[`x64_ordering.rs`](../../../runtime/executor/rust/src/runtime/tests/x64_ordering.rs) 在多核上验证 `LOCK` 与屏障禁止 MP/LB/SB 重排。

### x64 原子访存与跨 16 字节排他路径

| 地址范围 | 提交与恢复 |
|---|---|
| 按操作数宽度对齐 | 原生 LSE 或独占读写循环；`CMPXCHG` 失败也产生写周期，`CMPXCHG16B` 要求 16 字节对齐 |
| 未对齐但落在单一 16 字节对齐块内 | 先在原地址做同值字节写探测保留真实故障地址，再用 `CASPAL` 或 `LDAXP`/`STLXP` 原子更新整 16 字节，借用 `x0–x3` 并记录恢复点 |
| 跨越 16 字节边界 | 完整退场，通过执行线程私有 socketpair `FASYNC` 通知排空同进程全部已登记原生执行会话，取得排他许可后单步提交并从原产物续点重入 |

跨 16 字节排他路径的原子性**仅覆盖同进程内经 shim 登记的执行会话**，跨进程共享内存的跨 16 字节未对齐原子操作未解决。

---

## 浮点运算与处理器状态

### SSE 浮点快速与精确双路径

x86/x64 运行期间 A64 `FPCR` 的 RMode 与 FZ 始终与 `MXCSR` 同步（`LDMXCSR`/`FXRSTOR`/`XRSTOR` 与入场时同步）。默认浮点配置与 Box64 一致：`BOX64_DYNAREC_FASTNAN=1`、`BOX64_DYNAREC_FASTROUND=1`。用户可在 `process.env` 或 Box64 rcfile 中设为 `0`/`1`/`2`，经 `/dev/xta64` 固定到整个地址空间；非默认配置产物不进入持久缓存。

| x86 / x64 指令 | 快速路径发射 | 与精确语义差异 | 控制选项 |
|---|---|---|---|
| `ADD/SUB/MUL/DIV/SQRT SS/SD/PS/PD` | 单条 `FADD`/`FSUB`/`FMUL`/`FDIV`/`FSQRT`（标量加 `INS`） | 无效运算产 A64 正号默认 NaN；不更新 MXCSR 异常位，不交付 `#XM` | `FASTNAN=1` |
| `UCOMIS`/`COMIS` | `FCMP` + `NZCV`；紧随 `ADC`/`SBB` 用单条 `CSET`，可与后续分支融合 | IE 不并入 MXCSR，不交付 `#XM` | `FASTNAN=1` |
| 打包 `MIN/MAX PS/PD`、`HADD`/`HSUB`/`ADDSUB`、`CMPSS/SD/PS/PD` | NEON `FCMGT` + `BSL`（保持 ±0.0/NaN 次序）、水平加减与全 16 谓词 `FCMEQ`/`FCMGT`/`FCMGE` | 不更新 MXCSR 异常位，不交付 `#XM` | `FASTNAN=1` |
| `CVTSI2SS`/`SD`、打包 `CVTDQ2PS`/`CVTDQ2PD` | `SCVTF`（标量加 `INS`） | 结果一致；PE 不并入 MXCSR | `FASTROUND=1\|2` |
| `CVT(T)SS2SI`/`SD2SI`、打包 `CVT(T)PS2DQ`/`PD2DQ` | `FRINTI`（截断省略）+ `FCVTZS` + 无分支 NaN/超范围修正（`0x80000000` / `1 << 63`） | 结果一致；IE/PE 不并入 MXCSR | `FASTROUND=1` |
| `CVTSS2SD`/`CVTPS2PD`、`CVTSD2SS`/`CVTPD2PS` | `FCVT`/`FCVTL`/`FCVTN` | NaN 与异常位简化，不交付 `#XM` | `FASTNAN=1`（降精度另需 `FASTROUND=1`） |
| `ROUNDSS/SD/PS/PD` | `FRINTN`/`M`/`P`/`Z`/`I`（标量加 `INS`） | 结果一致；IE/PE 不并入 MXCSR | `FASTROUND=1` |

精确路径覆盖关闭快速选项的上述指令以及 `DPPS`/`DPPD`/`RCPPS`：入口清 `FPSR` 累计位，按 x86 规则修正 NaN 并逐条并入 IE/DE/ZE/OE/UE/PE，未屏蔽异常在提交前交付 `#XM`。标量 `MINSS/SD`/`MAXSS/SD` 始终走 4 指令有序热路径（`FCMP`/`B.VS`/`FCSEL`/清 IE），仅 NaN 跳尾部冷路径。

### 系统与 x87/FP 状态指令

- **`CPUID` 特性分工**：经纯 Rust 冷路径 Helper 执行（见[冷路径跳板](recovery.md#冷路径-rust-helper-跳板与信号中止)），未知叶返回 0。`Isa::X64` 报告 `SSE..SSE4.2`、`MOVBE`、`POPCNT`、`CMPXCHG16B`、`SEP`、`SYSCALL`、`NX`、`LM` 与 48 位地址宽度。`Isa::X86` 清除 `SEP`、`SYSCALL` 与 `LM`，并将叶 `0x8000_0008` 设为 32 位地址宽度（32 位无 REX.W `CMPXCHG16B`）。两者均不广告 `AVX`、`XSAVE`、`RDTSCP`、`CET` 或 `MPX`。
- **`RDTSC`**：读取与 Box64/Sentry vDSO 一致的 `CNTVCT_EL0` 计数域并写入 `EDX:EAX`。
- **`PAUSE` 与 CET 占位**：`PAUSE`（`F3 90`）发射 A64 `YIELD` 避免自旋忙等；`ENDBR32`、`ENDBR64` 与禁用 CET 时的 `RDSSPD`/`RDSSPQ` 按 NOP 处理。
- **`FXSAVE` / `FXRSTOR` 与 x87**：支持 512 字节 16 字节对齐映像、全部 `XMM0–15`、32/64 位 FIP/FDP 与完整 80 位 x87 环境。恢复前按掩码 `0x0000ffbf` 校验 `MXCSR` 保留位（非法报 `#GP`）；`WAIT`/`FWAIT` 按 x87 控制字与 Linux x86 优先级交付挂起浮点异常。x87、`PCMP*STR*`、标量 SHA、128÷64 长除法与 `PDEP`/`PEXT` 统一经冷路径 Rust Helper 执行。

---

## SIMD 向量数据路径

```mermaid
flowchart TB
    Y["256 位 YMM 向量输入"] --> L["低 128 位<br/>常驻原生 V0–15"] & H["高 128 位<br/>保存于 Frame.q16–31"]
    L & H --> N["NEON 分两半计算<br/>（借用 V16–31 临时寄存器）"]
    N --> R["按指令语义提交结果<br/>（VEX.128 自动清零高 128 位）"]
```

`XMM0–15` 固定驻留原生 `V0–15`（32 位 `Isa::X86` 仅使用 `XMM0–7`），`YMM0–15` 高 128 位保存在 `Frame.q16–31`；宽操作以 `Q28–31` 保留原值、`Q24–27` 暂存待提交高半部。传统 128 位整数 SSE 内存源强制检查 16 字节对齐（违规报 `#GP`），`MOVDQU` 等允许未对齐。向量访存读入 `V16` 后的异步通知重启与多状态原子提交规则见[精确异常与恢复](recovery.md#精确异常与恢复)。

| 类别 | 已映射代表指令与 NEON 发射要点 |
|---|---|
| 数据搬运与广播 | `MOVDQA`/`U`、`MOVAPS`/`U`、`MOVAPD`/`U`、`MOVD`/`Q`（按编码清高位）、`MOVDDUP`/`MOVSHDUP`/`MOVSLDUP`、`VBROADCASTSS`/`SD`/`F128`/`I128`、`VPBROADCASTB`/`W`/`D`/`Q`、`MOVNT*`（普通对齐 `LDR`/`STR`，非 TSO）、`VMASKMOV*`/`VPMASKMOV*`（关闭 lane 不算地址不查权） |
| 整数逻辑/加减/乘/比较 | `PAND`/`N`、`POR`/`PXOR`、`AND`/`OR`/`XOR PS/PD`、`PADD`/`SUB B/W/D/Q`、`PMULLW`/`D`、`PMULHW`/`HUW`、`PMULDQ`/`UDQ`、`PMADDWD`（32 位回绕不饱和）、`PCMPEQ`/`GT B/W/D/Q`（`CMEQ`/`CMGT`） |
| 移位、掩码与测试 | `PSLL`/`RL`/`RA W/D/Q`（内存计数读 128 位仅用低 64 位，限幅后 `USHL`/`SSHL`，不改 `NZCV`/`FPSR`）、`PSLL`/`RLDQ`（`EXT`）、`VPSLL`/`RL`/`RAV D/Q`、`PMOVMSKB`/`MOVMSKPS`/`PD`（7/5/4 指令无常量池）、`VPTEST`/`VTESTPS`/`PD`（256 位合并两半部写 ZF/CF） |
| 重排与混合 | `PUNPCKL`/`H`（`ZIP1`/`ZIP2`）、`PSHUFD`/`PSHUFLW`/`HW`（编译期选最优序列）、`VPERM2F`/`I128`、`VINSERT`/`EXTRACT F/I128`、`VPERMQ`/`PD`、`VPERMD`/`PS`（双寄存器 `TBL`）、变量 `VPERMILPS`/`PD`（单寄存器 `TBL`）、`PBLENDW`/`VBLENDPS`/`PD`/`VPBLENDD` |
| 精度与整数转换 | `CVTSS2SD`/`CVTSD2SS`、`CVTDQ2PS`/`CVTPS2PD`/`CVTDQ2PD`/`CVTPD2PS`（`SCVTF`/`FCVTL`/`FCVTN`）、`CVT(T)PS2DQ`/`CVT(T)PD2DQ`（默认 `FASTROUND=1` 走无分支饱和修正快路径；精确模式跨两半部累计状态并在最终 PC 一次性提交 `MXCSR`） |

未映射的 SSE/AVX/AVX2、MMX 与 x87 形式明确报 `Unsupported`，无解释器回退。完整程序运行能力与验收覆盖见[验收结果](../../results/acceptance.md)与[执行端实测](../../results/shim.md)。
