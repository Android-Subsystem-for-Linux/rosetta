# shim 的代码生成

[shim 概览](overview.md) · [Hosted 执行](hosted.md)

A64生成码主要处理三类虚拟化：guest地址经窗口基址平移，TPIDR_EL0读写线程私有的guest TLS，SVC交回Sentry。x64则由独立前端把已支持的指令语义展开为最终A64，使用自己的GPR、栈和RFLAGS契约。本页说明寄存器布局、发射方式与精确恢复；未实现的指令和ABI不能借用宿主行为代替。

## 寄存器契约

下表为A64契约。x64的16个GPR常驻x0–x15，RSP为x4；x16/x17为临时寄存器，x27/x28仍为窗口基址和Frame，硬件SP保留宿主栈。x19–x22只保存一份延迟标志记录：左右操作数、结果与运算类型/宽度。它们不是x64的guest寄存器。

| 寄存器 | 内容 |
|---|---|
| x0–x15、x19–x26、x29、x30 | 同号 guest GPR，常驻硬件 |
| x16、x17 | 后端临时寄存器；guest x16/x17 的值在 Frame |
| x18 | Android 平台寄存器（ShadowCallStack），保持宿主值；guest x18 在 Frame |
| x27 | 地址窗口基址 B：guest 地址 G 的宿主地址为 B + G。B 按 32 字节对齐 |
| x28 | 当前 Frame |
| SP | A64：B + guest SP，整个原生调用期间有效；x64：宿主栈 |
| Q0–Q31、NZCV、FPCR/FPSR | guest 值常驻硬件 |

guest 的 x16/x17/x18/x27/x28 称为保留寄存器。一个产物里出现至少三次的保留寄存器（以及 TPIDR）驻留在该产物完全不用的普通 GPR（载体）中：入口把载体的 guest 值存回 Frame 再装入保留值，每个出口（含跳转表衔接前）写回保留值并恢复载体，本体按载体直接执行原编码。使用较少或没有空闲 GPR 时，仍在用到时从 Frame 装入或借用一个本指令不触及的普通寄存器，结束前恢复。恢复记录在入口、本体和出口的每个原生字上都标明保留值与载体 guest 值的位置。LuaJIT 的 JIT 代码大量使用 x27/x28，这一项使其热循环的 Frame 读写基本消失。A64 SP 驻留硬件 SP，因此以 SP 为基址的访存保留原编码、原生写回和硬件对齐检查（Linux 设置 SCTLR_EL1.SA0，错位访问产生真实 SIGBUS/BUS_ADRALN，故障地址减 B 即 guest SP）；`ADD/SUB SP, SP, #imm` 原样执行；SP 作为普通数值读写时才各加一条 `SUB Xd, SP, X27` 或 `ADD SP, Xn, X27`。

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
| x64 访存 | 普通访存只发射访存本身，内存序见 [x64 内存序](#x64-内存序)；load 的目标若不是实际原生地址寄存器，先读 scratch，再提交 guest 目标 |

DBT 不做逐访存检查（对标 Box64）；窗口两端的保护页只把越界访问报告为 SIGSEGV。

x64 数据访存（包括 PUSH/POP、CALL/RET 的栈槽）在运行期不检查地址范围，与普通 MOV 和 Box64 相同：有效地址加窗口基址后直接访存，越出窗口的访问由保护带或宿主映射报告 SIGSEGV。因此非 canonical 的运行期数据地址得到带故障地址的 SIGSEGV，而不是 Linux 对 `#GP`/`#SS` 报告的 `SI_KERNEL` 信号（`#SS` 在 Linux 上是 SIGBUS）。编译期已知的常数地址仍在编译时判断，非 canonical 时发射本指令的 `#GP`。有效地址的第一条运算直接读取基址寄存器，24 位以内的位移最多两条 `ADD/SUB` 立即数；只作源操作数的内存 ALU 与普通 load 共用最短寻址形式（`[X27, Xn]`、缩放立即数或寄存器偏移）。控制目标（CALL/RET/JMP 的地址）要求符号扩展形式，内核半区也属于 canonical，仍用 `SBFX`/`EOR` 单地址检查。

x64 load 必须在故障时保留旧目标值。[Armv8-A 手册 DDI0487A.k，D1-1551](https://www.bitsavers.org/components/arm/ARM_Architecture_Reference_Manual_ARMv8_Rev_A.k_201609.pdf) 允许同步 Data Abort 把非实际基址/索引的 load 目的置为 UNKNOWN，因此这些 load 经 x17 暂存，成功后才写 guest；`LDR x0,[x27,x0]` 这类目标恰是实际地址索引的形式仍直接执行。该选择在编译时完成，没有逐次检查或额外 Frame 保存。8/16 位与高字节 load 的恢复布局同时保留目标的未写位。

## x64 内存序

x64 的内存序与原版 Box64 的默认配置（`BOX64_DYNAREC_STRONGMEM=0`）相同：

| x64 指令 | 生成代码 | Box64 默认行为 |
|---|---|---|
| 普通 load/store、内存 ALU、PUSH/POP、CALL/RET、字符串、SSE/AVX/MMX/x87 访存 | 只有访存本身，不加 DMB | `SMREAD`/`SMWRITE`/`SMEND` 在等级 0 不发射屏障 |
| LOCK 前缀的读改写、内存 XCHG（隐式 LOCK）、LOCK CMPXCHG/CMPXCHG8B/CMPXCHG16B | 访存前后各一条 `DMB ISH`，中间是 LSE 原子指令或独占循环 | `SMDMB`、`SMWRITELOCK(lock)` 发射 `DMB ISH` |
| LFENCE / MFENCE / SFENCE | `DMB LD` / `DMB SY` / `DMB ST` | `DMB_LD` / `DMB_SY` / `DMB_ST` |

x86 的 TSO 保证普通访存之间的 Load→Load、Load→Store、Store→Store 顺序，A64 的普通访存不保证这三种顺序。因此依赖 TSO、又不使用 LOCK 指令或 fence 的多线程同步，在其他核上可能观察到重排。典型例子是 x86 上编译成普通 MOV 的 C11/C++ `memory_order_release` store 与 `memory_order_acquire` load、用普通 MOV 释放的自旋锁、seqlock 读者，以及只靠普通 store 发布数据的无锁队列。用 LOCK 指令、XCHG 或 fence 实现的同步不受影响；x64rt 把 pthread 等库函数包装到 A64 实现，这部分同步按 A64 原生语义执行。

Box64 用同样的默认值，它随附的 `system/box64.box64rc` 为约 90 个程序（多为游戏）把 STRONGMEM 提到 1–3，以避免这类重排导致的崩溃。shim 目前只实现等级 0，没有按程序切换的配置。Rosetta 2 依赖 Apple 芯片的硬件 TSO 模式，Android 设备上的 Arm 核心没有这个模式，只能用软件围栏换取 TSO。

[`x64_ordering`](../../shim/src/runtime/tests/x64_ordering.rs) 在多核上验证 fence 与 LOCK 序列禁止 MP、LB 和 SB 重排；普通序列只用 `--ignored` 诊断报告 TSO 所禁止的结果在当前微架构上出现的次数。

## x64 SSE 浮点

SSE 标量/打包加减乘除和 UCOMISS/UCOMISD/COMISS/COMISD 与原版 Box64 的默认配置（`BOX64_DYNAREC_FASTNAN=1`）相同，直接映射为一条原生 FP 指令：

| x64 指令 | 生成代码 | 与 x86 的差异 |
|---|---|---|
| ADD/SUB/MUL/DIV SS/SD/PS/PD | 一条 FADD/FSUB/FMUL/FDIV；标量形式另用 INS 保留目的高 lane | 无效运算得到 A64 默认 NaN（正号），x86 为负号 QNaN；MXCSR 的异常标志不更新，未屏蔽异常不交付 `#XM` |
| UCOMIS/COMIS | FCMP / FCMPE 后按 NZCV 写 ZF/PF/CF，清 OF/SF/AF | IE 不并入 MXCSR，未屏蔽 IE 不交付 `#XM` |

x64 执行期间 FPCR 的 RMode/FZ 始终与 MXCSR 一致：LDMXCSR、FXRSTOR、XRSTOR 写入 MXCSR 时同步 FPCR，x64rt gate 进入 x64 时按 `x64emu_t.mxcsr` 设置 FPCR，因此快速路径的舍入方向无需逐条设置。异常标志只累计在 FPSR 中，STMXCSR 读出的是最后一次精确路径提交的值；Box64 默认同样不同步（仅 `BOX64_SSE_FLUSHTO0=1` 时在 STMXCSR 合并 FPSR）。

其余 SSE 浮点指令（SQRT、MIN/MAX、ROUND、DPPS、精度与整数转换、HADD/HSUB/ADDSUB、CMPPS/CMPSS 谓词）仍走精确路径：入口按 MXCSR 设置 FPCR 并清 FPSR 的累计位，按 x86 规则修正 NaN，逐条把 IE/DE/ZE/OE/UE/PE 并入 MXCSR，未屏蔽异常在提交结果前交付 `#XM`。

执行端进程环境设置 `BOX64_DYNAREC_FASTNAN=0`（attach 时读取一次，与 Box64 的启动期读取对应）时，加减乘除和比较改用上述精确路径；其他取值或未设置时用快速路径。该变量来自执行端进程环境，不是 x64rt 读取的 guest 环境；产品把 x64rt 接入 App 时，若要让用户从 guest 环境切换，需要由调用方转发（当前验收链路的 Hosted 驱动对两侧都设置同一组变量）。上游 CTest 清单对 `sse_intrinsics`、`avx_intrinsics` 等测试设置了该变量，验收运行器按清单的 `ENVIRONMENT` 属性转发（`BOX64_LD_LIBRARY_PATH` 除外，guest 内固定为 `/box64/x64lib`），因此官方测试在与 Box64 相同的设置下运行。

依赖这些差异的程序（检查 STMXCSR 标志、解除 MXCSR 异常屏蔽以捕获 SIGFPE、依赖 x86 默认 NaN 符号位）在 Box64 默认配置下行为相同。成本：LuaJIT x64 recursive-fib 的热 trace 中，一条寄存器源 SUBSD 从约 70 条 A64 降到 6 条（含源复制与保留高 lane 的 INS）；UCOMISD 去掉逐操作数的 NaN 分类与 MXCSR 提交，比较本身为一条 FCMP。

## x64 部分寄存器与整数

| 写入形式 | 状态效果 |
|---|---|
| AL–R15B、AX–R15W | 只替换低8/16位，保留其余位 |
| AH/CH/DH/BH | 替换RAX/RCX/RDX/RBX的位8–15；有效REX前缀下对应编码是SPL/BPL/SIL/DIL |
| EAX–R15D | 写低32位并清零高32位 |
| MOVZX/MOVSX、MOVSXD | 按源宽度零扩展或符号扩展，再按目标宽度提交；寄存器到32/64位目标直接用一条UBFX/SBFX，16位目标额外BFI保留高位 |

ADD/SUB/CMP、AND/OR/XOR/TEST支持8/16/32/64位的寄存器、立即数和内存操作数。共享Binary用Operand描述两个输入，目的标记为寄存器或左侧内存，内存地址只记录一处；A64的立即数与SP快路仍直接发射。8/16位先将左操作数移到W寄存器高端，右操作数移位并入ALU指令，使NZCV直接表达窄运算的符号、零、进位和溢出；结果右移归位后写入目标。AND/TEST用ANDS，OR/XOR再TST。中间阶段由整数完成记录恢复，不能将尚未右移的结果当成已提交值。

内存ALU先按旧寄存器计算有效地址并捕获另一个输入，再执行一次真实读取。读源成功以后，恢复表使用捕获的值完成运算和寄存器写回，不重读guest内存。内存目的使用普通LDR/STR，不加围栏（见[x64 内存序](#x64-内存序)），不使用原子RMW来代替非LOCK指令；CMP/TEST只读，不要求写权限。跨页写沿共用的同值字节探测处理故障原子性。

写内存的指令在实际store成功前保留原PC与原延迟标志记录，成功后才提交新标志；读内存的指令在读取成功前保留旧目的。BinaryCompletion的输入位置可以指向捕获寄存器或已经恢复的当前Frame，因此同片段前缀已修改的寄存器不会被入口快照覆盖。整数计算与NZCV快条件继续共用原发射器。

延迟记录只有三个运算值和tag四个字；tag区分运算族、8/16/32/64位宽度和CF/ZF局部改写。各运算值的含义由指令族决定，宽度外的无关高位不参与计算。逻辑运算未定义的AF在物化时取零。

32/64 位逻辑运算直接用原操作数形成结果和 tag，AND/OR/XOR 的 left/right 不参与后续物化，可以保留前序值；Add/Sub 仍保存真实左右输入。纯寄存器运算中的立即数和高字节输入直接物化到x19/x20记录槽，不再先经x16/x17复制；常驻guest GPR仍只做必要的输入捕获。整段受BinaryCompletion覆盖，通知恢复从尚未改写的逻辑输入完成本次运算。内存ALU在真实读取成功前保留旧延迟记录，加载时已经按ALU左右输入放入x19/x20，不再经过x24/x25中转；这一调整不改变记录格式、标志求值或A64发射。

POPCNT、BSF、BSR 的 ZF 取决于源是否为零；LZCNT/TZCNT 的 ZF 取决于计数结果是否为零。当前 BSF/BSR 在零源时保留原目的值，不能用这个目的值或内部计数结果判断 ZF。指令语义见 [Intel 指令手册](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2a-manual.pdf)。

CMOV 的内存源在条件真假两条路径上都必须读取；32 位形式即使条件为假也清除目的高 32 位，16 位形式保留其余位。依据见 [Intel SDM 的 CMOVcc 定义](https://cdrdv2-public.intel.com/868140/253666-089-sdm-vol-2a.pdf#page=277)。已知且可由单一 NZCV 条件表示的寄存器形式直接使用 CSEL；内存形式先以 CSET 捕获条件，再读取真实源，地址形成和访存保持 NZCV。任意入口或组合条件沿同一延迟标志求值路径捕获布尔值。读取故障保留本指令开始时的目的值；读取成功后，恢复布局从捕获条件、已读值和旧目的值完成选择并前进到下一条，不能重读内存或重新执行前序指令。CMOV 不改写 RFLAGS 或延迟记录。

MOVS、LODS、CMPS 的源地址保留 FS/GS 段前缀，STOS、SCAS 和字符串目的地址仍使用 ES 的零基址；依据见 [Intel SDM 的字符串地址定义](https://cdrdv2-public.intel.com/868140/253666-089-sdm-vol-2a.pdf#page=299)。32 位地址形式先截断 RSI/ESI 的偏移，再加完整的 64 位 FS/GS 基址；指针更新与恢复仍保存偏移，不把段基址写进 RSI/RDI。字符串复用普通地址生成和真实读取，段选择在编译时确定，没有执行期段分派；RCX 为零的 REP 在取源地址之前结束。迭代与故障恢复规则见[精确异常与恢复](#精确异常与恢复)。

无REX.W的MOVSXD按32位复制处理；66的寄存器形式按16位复制。66+MOVSXD内存形式因Intel与AMD的实际读取宽度不同而明确报Unsupported。66的同宽MOVZX/MOVSX仍读取真实16位源并保留目的高位，不省略可能故障的访存；编码依据见[Intel XED](https://raw.githubusercontent.com/intelxed/xed/main/datafiles/xed-isa.txt)。

## x64 原子访存

XADD、CMPXCHG、内存 XCHG、LOCK 整数运算、BTS/BTR/BTC 和 CMPXCHG8B 按实际地址选择原生提交路径。只读 BT 仍使用普通读取，不进入写者协调。CMPXCHG16B 要求 guest 地址本身按 16 字节对齐。

| 地址范围 | 提交与恢复 |
|---|---|
| 按操作数宽度对齐 | 原生 LSE 或独占读写循环；CMPXCHG 在重试期间保留最初的待写入值，比较失败也产生写周期 |
| 未对齐、完整落在一个对齐的 16 字节范围内 | CASPAL 或 LDAXP/STLXP 更新整个范围，保留操作数字段外的字节；其他线程的普通写入会使比较或独占写入失败并重试 |
| 跨越 16 字节边界 | 完整退场后排空同进程的原生执行会话，取得排他许可，只执行该指令；内存、寄存器和标志提交后释放许可，再从原产物的续点继续 |

宽原子路径临时借用 x0–x3，先把它们的当前 guest 值保存到 Frame，恢复表在借用期间指向这些位置。CAS 比较完整的 128 位，不能只比较 guest 字段而漏掉邻接写入；写入成功后立即切换为已提交恢复记录，再归还借用寄存器。恢复只使用捕获的旧值，不重读内存。XCHG/NOT 保留原标志，位测试替换 CF，CMPXCHG8B 替换 ZF，其余未修改位继续使用原延迟记录。

访问对齐范围之前，在原操作数地址做一次同值字节写权限探测，以保留只读、无权限与 EOF 的真实故障地址。这依赖调用期间映射、权限和后备文件长度稳定，与跨页写相同；不保证探测之后外部并发截短文件的精确故障。宽原子和原子协调会增加执行指令与重试成本，尚无普通 x64 程序性能结论。

每次从 Rust 进入原生代码持有一个进程内读许可，范围包含整条原生衔接链和普通访存；不在每次访存或对齐原子操作上登记读者。跨范围操作的两个内部出口只由 `ExecutionThread` 处理，不交给 Sentry。编译器只为可能进入慢路径的原子指令及下一条记录可重入位置；重入前从完整 Frame 恢复，必要时从唯一延迟记录重建原入口需要的进位，不重放已提交前缀、不重新翻译整段。

已绑定控制源的执行线程在首次实际执行时建立独立的私有 socketpair，用于排他请求的 FASYNC 通知；增加两个 FD，随 Registration 退出回收。它与调用方的 Wake 分开持有，调用方关闭 Wake 后的 EOF 语义不变。未绑定控制源的有限片段不建私有通知，排他操作等待它自然结束。通知仍经现有信号处置精确退场，调用者按恢复 PC 继续；登记、入场、请求及退役共用同一份会话状态。通知时短暂固定读者状态，确保 FD 在发送完成前不能关闭或复用。

**保证范围是同进程、经 shim 登记的原生执行会话。** 外部进程和未参与执行许可的原生访问者不受此排他机制约束，跨进程共享的跨范围原子仍未解决。单个原生原子范围内的 CAS/独占操作保持硬件原子性；不能据此宣称完整跨进程 LOCK 语义已经验收。

## x64 SIMD 数据路径

x64的XMM0–15固定驻留在原生V0–15，YMM0–15的高128位持久保存在Frame.q16–31，不把整套YMM长期装入另一组原生寄存器。V16–31供x64发射器暂用；宽操作分别计算两个半部，Q28–31保存已用XMM原值，Q24–27保存待提交的高半部结果，恢复记录只发布原始或完整状态。A64仍装入、保存和恢复全部32个Q；两种ISA复用现有入退场分支，没有新增向量缓存或寄存器副本。

| 指令 | 数据语义与发射 |
|---|---|
| MOVDQA/MOVDQU、MOVAPS/MOVUPS、MOVAPD/MOVUPD | 完整128位寄存器复制或访存；带A的形式检查16字节对齐，其余允许未对齐 |
| MOVD、MOVQ | GPR/XMM与32/64位内存之间搬运；写XMM时清零传输宽度以上的位，写32位GPR时清零高32位；XMM间MOVQ也清零高64位 |
| PAND/PANDN/POR/PXOR及AND/ANDN/OR/XOR的PS/PD形式 | 位运算，寄存器形式对应一条NEON；PANDN是左操作数取反后与右操作数相与 |
| PADDB/W/D/Q、PSUBB/W/D/Q | 按8/16/32/64位lane做模加减，寄存器形式对应一条NEON，不产生跨lane进位 |
| PMULLW/D、PMULHW/HUW、PMULDQ/UDQ、PMADDWD | 低位乘积对应一条MUL；高位乘积用两条扩宽乘法加UZP2；偶数32位元素先选位再扩宽乘法；有符号16位乘加用两条SMULL加ADDP |
| PSLLW/D/Q、PSRLW/D/Q、PSRAW/D | 各lane共用完整低64位计数，立即数保留全部8位；逻辑移位超宽归零，算术右移超宽按符号填充。有效非零立即数对应一条NEON，变量计数先限幅再USHL/SSHL |
| PSLLDQ、PSRLDQ | 按字节移动整个XMM；零计数不发射数据指令，1–15字节用零向量与EXT，至少16字节归零 |
| PCMPEQB/W/D/Q、PCMPGTB/W/D/Q | 逐元素相等或有符号大于比较，真为全1、假为全0；对应CMEQ/CMGT，不修改RFLAGS。Q形式分别属于SSE4.1和SSE4.2 |
| PUNPCKL/H BW、WD、DQ、QDQ | 交错排列两输入的低半或高半元素，对应一条ZIP1/ZIP2 |
| PMOVMSKB、MOVMSKPS/PD | 将各字节、32位或64位元素的最高位压成GPR掩码，高位清零；7/5/4条原生指令，无常量池或helper |
| PSHUFD、PSHUFLW/HW | 完整保留源数据中未重排的部分；立即数在编译时选择复制、广播、REV/EXT或DUP/INS序列 |
| 已映射的 VEX lane-wise 形式 | VEX.128复用对应128位语义并清零目的YMM高半部；VEX.256分别计算低/高半部，movemask与VPTEST合并两个半部结果，widening按实际源宽度选择原XMM切片 |
| VBROADCASTSS/SD/F128、VPBROADCASTB/W/D/Q、VBROADCASTI128 | 从原XMM最低元素或等宽内存广播；F/I128只接受VEX.256内存形式并复制完整128位。内存读取后的恢复使用捕获值，不重新读取guest内存 |
| VPERM2F/I128、VINSERTF/I128、VEXTRACTF/I128 | 按立即数选择原始左右源及半部；VPERM2支持逐半部清零，VINSERT保留另一个左源半部，VEXTRACT写XMM时清零其YMM高半部。均要求VEX.L=1 |
| VPERMQ、VPERMPD | 从原始256位源选择四个64位元素；先固定两个源半部，再按立即数组装目的，支持内存源和源目的同号 |
| VPERMD、VPERMPS | 动态索引的低3位选择完整256位源中的dword；索引乘0x04040404并加0x03020100得到TBL字节索引，两个连续表寄存器包含原始源半部 |
| 变量 VPERMILPS、VPERMILPD | PS按每个dword索引低2位、PD按每个qword索引bit1在对应128位半部内选择；单寄存器TBL使用原始源，VEX.128清零目的高半部，VEX.256独立选择两个半部 |
| PBLENDW、VBLENDPS、VBLENDPD、VPBLENDD | 按16/32/64位lane生成选择掩码；256位上半部使用控制字节的对应部分，执行与冷恢复共享同一移位后的控制 |
| VPSLLVD/Q、VPSRLVD/Q、VPSRAVD | 每个dword/qword使用独立无符号计数；先限幅再用USHL/SSHL，qword计数先饱和窄化避免大值被当成负位移。逻辑移位超宽归零，VPSRAVD超宽按31位计数保留符号 |
| CVTSS2SD、CVTSD2SS | 标量精度转换保留左源其它lane和NaN payload；SNaN quiet化并置IE。窄化使用真实MXCSR舍入方向和原生FP状态，原PC恢复入口FPCR，合并后的目的与MXCSR由同一FpResult完成记录发布 |
| CVTDQ2PS、CVTPS2PD、CVTDQ2PD、CVTPD2PS | 分别用SCVTF、FCVTL(2)、SXTL(2)+SCVTF、FCVTN(2)实现打包转换。PS2PD/DQ2PD的256位上半部读取原XMM高64位；内存第二段已经位于低lane，不重复取高lane。PD2PS只保留两个目的dword并清零其余部分。两半部FP状态合并后在最终PC发布，故障出口恢复保存的Q与入口FPCR |
| CVTPS2DQ、CVTTPS2DQ、CVTPD2DQ、CVTTPD2DQ | 逐lane按MXCSR或截断语义转换到有符号dword；NaN、超范围和SNaN使用0x80000000 indefinite并置IE，合法非精确结果置PE。宽形式跨两个半部累计状态，只在最终PC提交一次MXCSR |
| MOVDDUP、MOVSHDUP、MOVSLDUP | 分别重复低qword、奇数dword和偶数dword；DUP与TRN1/TRN2保持每个128位半部独立。DDUP每半部只读取64位，另外两种读取128位，VEX.128清零YMM高半部 |
| MOVNTPS、MOVNTPD、MOVNTDQ、MOVNTDQA | MOVNT存储只接受内存目的，MOVNTDQA只接受对齐内存源；按16/32字节对齐读写，当前使用普通有序LDR/STR而非NT专用优化。256位存储由两个16字节提交组成，进入下一条指令前必须完整 |
| VMASKMOVPS/PD、VPMASKMOVD/Q | 按元素符号位决定读写；关闭lane连地址生成和权限检查都不执行，开启lane使用真实LDR/STR及既有故障恢复。装载先组装暂存向量，存储允许按lane部分提交，进入下一条指令前完成全部活动lane |
| VPTEST、VTESTPS、VTESTPD | 按位计算ZF=(left&right)==0与CF=(~left&right)==0；256位形式合并两个128位半部，保留其它非算术RFLAGS和恢复语义 |

掩码发射先用USHR提取符号位，再以USRA逐级归并两个64位组中的位，最后提取并拼接两个低字节。立即数重排的源与目的相同时，原始输入保留在源寄存器或V16中，逐PC恢复记录随实际位置更新；不会从部分改写的目的再次求值。寄存器上的纯操作可在冷恢复中完成，内存源仍以一次完整128位读取成功为提交边界，即使控制字只选用其中一个元素也不缩减读取宽度。

变量移位经UMOV提取低64位，用LSR与CBZ判断是否超出lane宽度，限幅后DUP为NEON计数。CBZ不修改NZCV，所用指令也不修改FPSR；因此之前整数运算的快条件和延迟标志记录保持有效。有效计数的寄存器路径左移5条、右移6条，超宽计数各多1条，不含访存与入退场。冷恢复始终读取原始数据和原始计数，不能用已限幅的临时值替代。[Intel指令手册](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2b-manual.pdf#page=449)规定内存计数源读取128位、只用低64位计算；读取成功后的恢复不再取内存。

乘法的中间积保存在V17/V18，原输入和内存读取值V16保持到最终写回；寄存器形式的中断可恢复到原指令，内存形式在读取成功后仍按捕获输入完成。高位乘积与乘加各3条数据指令；偶数32位乘法通常3条，同源时共用一次选位、为2条。PMULDQ/PMULUDQ只乘第0和第2个32位元素，但内存源仍完整读取128位。PMADDWD按32位回绕，两个输入的相邻16位元素均为0x8000时输出0x80000000，不做饱和处理；语义见[Intel PMADDWD](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2b-manual.pdf#page=304)。

上述整数与位操作不改变RFLAGS、A64 FPCR/FPSR或x64 MXCSR。未映射的浮点算术、SSE/AVX/AVX2、MMX与x87形式明确报未实现，不借解释器或外部helper回退；当前集合不等于完整AVX/AVX2。数据通路采用与[Box64的NEON整数发射](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/dynarec/arm64/dynarec_arm64_660f.c)相同的直接指令映射原则，代码与状态管理由shim独立实现。

内存源先读入临时V16，读取成功后，恢复记录可从捕获值完成向量计算和写回，不重新读取guest内存；故障时旧XMM保持不变。内存目的使用普通STR，跨页写沿共用的同值字节探测确保静态映射下的故障提交边界，不把128位普通访存声明为原子操作。地址窗口、canonical地址、FS/GS与地址大小沿已有机制处理，内存序见[x64 内存序](#x64-内存序)。

[Intel的传统SSE异常规则](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2a-manual.pdf#page=63)要求本节128位整数运算的内存源按16字节对齐；对齐错误在访存前交付#GP。MOVDQU等允许未对齐的形式不加此限制。[MOVD/MOVQ](https://cdrdv2-public.intel.com/868141/253667-089-sdm-vol-2b.pdf)的位宽与高位清零按实际编码处理，不依赖译码库的助记符猜测。寄存器单指令发射不代表整程序性能；向量访存仍承担地址适配和故障恢复所需的成本。

## x64 系统与 FP 状态

| 指令或状态 | 当前契约 |
|---|---|
| `CPUID` | 报告当前实际实现的厂商、基础 SSE/SSE2 等特性；不广告 AVX、XSAVE、RDTSCP、CET 或 MPX。未知叶返回零，不能把该模型当成完整硬件 CPUID |
| `RDTSC` | 与 Box64 默认 ARM64 路径及 Sentry/vDSO 使用同一 `CNTVCT_EL0` 计数域，只写 EDX:EAX，不改变 RFLAGS |
| `PAUSE`（`F3 90`） | 自旋等待提示，发射 A64 `YIELD`（与 Box64 默认 `dynarec_pause=1` 一致）。不是 NOP 的别名：漏掉它会让自旋等待退化为忙等，且带 `F3` 的其它形式（`F3 0F 1E …`，CET 影子栈）仍按未支持处理 |
| `ENDBR64`、禁用 CET 时的 `RDSSPD/RDSSPQ` | 按当前不暴露 CET 的特性模型执行为 NOP；RDSSP 保持目的寄存器，不伪造 shadow-stack 状态。INCSSP 和真正的 CET 切换未实现 |
| `FXSAVE/FXRSTOR` | 支持 512 字节、16 字节对齐映像及全部 XMM0–15；无 REX.W 时使用 32 位 FIP/FDP 和 FCS/FDS，REX.W 时使用 64 位 FIP/FDP。内部保留完整 x87 标签、环境、寄存器槽和 MXCSR |

FXSAVE 逐段提交内存，FXRSTOR 逐段提交已读取的寄存器状态；后续访存故障保留原 PC，全部成功才进入下一条。MXCSR 保留位在恢复任何状态前交付 `#GP`，当前掩码为 `0x0000ffbf`。FXSAVE 不写软件可用的 464–511 字节及映像中的保留槽。x87 运算已覆盖当前前端支持的指令族；未映射的形式明确报未实现，保存/恢复能力不等于完整 x87 覆盖。

## 系统指令

| 指令 | 处理 |
|---|---|
| HINT 空间（NOP、YIELD、WFE/WFI、SEV、PAuth 的 `*SP`/`1716` 形式、BTI、CSDB 等） | 按 guest NOP 处理。Sentry 不向 guest 提供 PAuth、BTI、GCS（gVisor `cpuid.AllowedHWCap1/2`），按架构这些编码都是 NOP；不能原样执行，因为宿主启用 PAuth 时 PACIASP 会用 Android 的密钥改写 LR |
| DC CVAU/CVAC/CIVAC/ZVA | 以 B + guest 地址执行真实指令 |
| IC IVAU | 执行真实指令，把行地址暂存到 Frame 后继续；暂存满时返回 Rust 交付并重试，见[源码一致性](hosted.md#源码一致性) |
| ISB | 原样执行 |
| IC IALLU/IALLUIS | EL0 不可用，交付 SIGILL |
| DMB | 原样执行 |
| DSB | 原样执行；有暂存的 IC 行时随后返回 Rust 交付 |
| CNTFRQ_EL0、CNTVCT_EL0 读取 | 原样执行，与 Sentry 的 vDSO 使用同一宿主计数域 |
| CTR_EL0 读取 | 原样执行后清除 DIC，代码修改须经 IC 声明，见[源码一致性](hosted.md#源码一致性) |
| MRS/MSR NZCV、FPCR、FPSR | 原样执行，只重命名 Rt；这些寄存器在整个原生调用期间就是 guest 值 |
| x64rt 的 `HLT #0x724` | ISA 切换出口：写出口类型后跳到 `Frame.gate`，在原生调用内按 `x64emu_t` 布局切换现场（见 [hosted.md](hosted.md#原生调用内的切换)）；不作为原生陷阱或 Sentry syscall。x64 SYSCALL 使用同一出口 |
| x64rt 的 `HLT #0x725` 与 x64 INT3 | bridge 直接调用的返回点与调用点：写出口类型后跳到 `Frame.bridge`，条件不满足时分别回 Rust 或转入 gate（见 [hosted.md](hosted.md#bridge-直接调用)） |
| BRK | 真实陷阱，经精确恢复交付 |
| DIT 的三种访问 | 目标声明 DIT 时支持 |

其他系统寄存器访问不放开。CTR_EL0/DCZID_EL0 原样暴露宿主值；冷构造时核对宿主 cache 行与清零块不超过页大小，页对齐的平移因此保留其边界。

## 控制流与代码区域

**区域。** A64 入口沿本次取得的来源收集直接跳转、条件分支与调用可达的指令，组成一个 Artifact；区域内部边直接是原生分支，循环不回 Rust。`BL` 的目标已在区域内时，调用写入完整 LR 后直接跳转，返回点并入区域；区域内的 `RET` 先完整比较 64 位目标与已知返回点（多个返回点共用一棵按 PC 位划分的比较树），不中则沿原 Return 出口离开。没有私有返回栈，guest 改写 LR 或栈上返回地址时按真实值执行。区域跨度上限 16 KiB；SVC、IC、ISB 和未实现指令结束执行路径。

**跨产物。** 区外的 Jump、Call、Return 和顺序接续在出口处内联查当前 ISA 的跳转表，命中直接跳到另一份已准入 Artifact 的入口，不回 Rust。两种 ISA 各有一张表，同址 A64/x64 不会互跳。无 deferred 边且非独占的 A64/x64 产物均可准入；独占区域和带待补缺边的产物仍冷退出到 Rust。查表步骤、撤销与回收见[原生分派](hosted.md#原生分派与发布同步)。

### 独占访问

含 LDXR 的区域按整区寄存器使用分析，把保留寄存器与实际用到的 TLS 放进区域内不用的普通 GPR 或 Q lane，使 LDXR 与 STXR 之间不访问 Frame、不回 Rust，成败由真实硬件监视器决定。跨 BR/BL/RET 等冷边界保持监视器进展、LDXP/STXP 尚未实现。

### x64 控制流与标志

`Block::scan`从任意字节入口沿已取得的来源收集直接JMP/Jcc和顺序后继，按真实的1–15字节指令长度构图。分支可以进入另一指令的内部：各入口独立译码，发布Source只保存所用字节的并集；排序发射时，非连续的顺序后继用原生分支连接，不误入重叠的另一条指令流。循环与区域内条件分支在一次原生会话中完成。16 KiB跨度预算由所有指令的真实末端决定，不按指令数或最后入口估算。

入口指令缺少尾字节时，`Scan::More`返回第一个缺失字节地址，供调用方扩取相应页；完整的页尾单字节指令无需下一页。区域后继缺失、截断或未实现时留给冷取码，只有实际到达该PC才报告取指或能力错误，不伪造四字节x64指令。CALL/RET和间接JMP结束扫描，尚不扩展调用闭包。`Block::linear`保留显式完整输入的诊断用途；两种输入都由`Compiler::compile_block`消费同一份译码结果。底层有界取码和两页拼接已覆盖x64字节，Hosted的Context与取指异常仍遵守现有A64契约。

取码按[Intel指令长度上限](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2a-manual.pdf#page=54)限制在15字节内；已取得15字节仍无法完成的编码不会继续要求下一页。与[Box64构块时在后继取码故障处截短](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/dynarec/dynarec_native.c)的原则一致，未执行的后继不应阻止此前可执行区域发布；shim以安全字节切片和明确冷边界实现，不调用Box64。

near CALL是独立的多副作用操作：先从旧寄存器或旧有效地址捕获目标，再把完整的下一条guest PC写入`[RSP-8]`。因此`CALL RSP`、`CALL [RSP]`和目标槽与返回槽重叠的`CALL [RSP-8]`都在压栈前取目标。RET读取真实`[RSP]`，C2的imm16零扩展后加到8字节弹栈量上；没有影子返回栈，也不使用A64 LR代表x64调用。

| 阶段 | 故障或通知恢复 |
|---|---|
| CALL读取目标、检查目标或压栈指令尚未成功 | 原CALL PC、原RSP；不将内部保存的目标当作已完成跳转 |
| CALL压栈指令已经成功，RSP硬件寄存器尚未归位 | 恢复目标PC与新RSP；不重复写返回槽 |
| RET读取目标与查表期间 | 原RET PC与原RSP；没有写内存 |
| RET在跳转前一条ADD中弹栈后 | 恢复目标PC与推进后的RSP，不重读返回槽 |

near JMP 支持寄存器和 64 位内存目标，包括 RSP、RIP 相对、SIB、32 位有效地址和 FS/GS 覆盖。它读取当前指令现场中的目标，不写 guest 栈、不改变 RFLAGS。目标槽不可访问时保留本条 JMP 的 PC 与完整现场；跳转目标不满足声明的线性地址模型时交付 #GP，目标槽地址按普通数据访存处理。直接 JMP/Jcc 同样检查实际跳转的目标，Jcc 未成立时不会因无效目标报错。合法但未映射的目标先完成控制转移，其取指故障属于目标 PC。依据见 [Intel SDM 的 JMP 定义](https://cdrdv2-public.intel.com/868140/253666-089-sdm-vol-2a.pdf#page=614)。

CALL/RET不改变RFLAGS。无 deferred 边的普通 x64 区域在外部 JMP、CALL/RET 后经跳转表衔接目标；未准入的目标完整冷退出。区域内已知目标的直接JMP/Jcc为原生分支。指令能力通过不代表普通ELF运行能力或接近原版Box64的调用吞吐。

未对齐的跨页压栈不能直接依赖一条A64 STR的故障原子性：部分实现会在后页故障以前写入前页。CALL先用3条指令判断映射地址是否跨4KiB边界；普通栈槽仍直接STR。跨页路径先对两端做不改变字节值的原子写权限探测，再执行返回地址的实际写入。有原生LSE时用CASB WZR,WZR；没有LSE时用同值LDXRB/STXRB循环，临时借用的RAX由原Frame位置恢复。比较失配同样检查写权限，LL/SC失败必须重试，不能用普通读或读后写回旧值替代。

跨页路径会增加原子访问，也可能触发COW；不承诺与普通栈槽等价的吞吐。精确写故障依赖本次调用内映射、权限及后备范围稳定，外部并发截短文件仍未解决。访存故障保留真实宿主siginfo和ESR，不能将其冒充完整x64 Linux页故障ABI。

Jcc在同一直线片段内已知标志来源时保留直接NZCV快路。任意入口与合流处不信任宿主NZCV：延迟记录为空时读取Frame.flags，否则按实际运算和8/16/32/64位宽度仅计算该条件需要的CF、OF、ZF、SF、PF。生成码只使用x16/x17作临时值，不改写延迟记录、不调用宿主helper、不为一次Jcc物化全部RFLAGS。未知路径之后仍保持未知，直到下一条guest整数运算重新确立标志来源。

条件码在编译时决定需求集合，例如 JZ 只要求 ZF，JBE 要求 CF/ZF，JL 要求 SF/OF。旋转、ADC/SBB、SHLD/SHRD 的条件读取与指令副作用分开，未请求的标志计算不进入产物；旋转保留的 PF/ZF/SF 直接读取其旧记录。这里采用 [Box64 按所需标志发射的原则](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/dynarec/arm64/dynarec_arm64_emit_shift.c)，覆盖的是条件读取，还没有完整的跨块 flags 活跃性分析。

旋转、带进位与双移位记录的处理排在产物尾部，使已物化和常见整数记录的路径连续排列。编译器为每个使用点记录分支入口、返回标签、guest PC 与恢复布局，发射完成后该队列销毁；执行时只在同一产物内跳转，没有函数调用或额外现场保存。尾部代码使用原使用点的恢复信息，连续 SETcc 或指令内部的条件读取不会继承最后一条指令的 PC。长距离分支仍由同一布局计算处理。

SHL/SHR/SAR 和 SHLD/SHRD 的发射器在有效计数为零时保留旧记录。调用方构造的等价零计数记录在 x64 入场时通过同一物化规则折叠，保留原 RFLAGS 与 CF/ZF 补丁；生成码无需在每次条件读取时再次判断这种表示。其余有效记录仍保持延迟状态，A64 不执行这一步。冷边界与条件求值对未定义位采用相同的既定选择，例如普通移位的计数等于位宽时，CF 读取最后移出的位。

连续普通 ROL/ROR 直接复用前一条记录的 x20 中已打包的 PF/AF/ZF/SF；SHL/SHR/SAR 后的普通旋转则按结果位宽建立 NZCV，复用其结果决定的 PF/ZF/SF 和零 AF，不再逐位展开通用条件树。Carry 旋转与跨块合流仍走通用求值。这些编译期来源只在同一直线且后续指令不改写延迟记录时保留。

x64编译目标必须显式选择48位或57位线性地址模型，与宿主A64地址宽度及窗口容量无关。直接CALL常数目标及不含索引、FS/GS的常数内存地址在编译时判断；内存中加载的调用目标仍在运行时检查。动态控制目标不满足canonical形式（最高有效位的符号扩展）时，在栈副作用提交前产生本指令的#GP：CALL在压栈前检查；RET与间接JMP的跳转表只接受`2^38`以下的目标，检查放在未命中路径上，弹栈也推迟到跳转前或检查之后。它报告Linux的SIGSEGV、SI_KERNEL，不伪造故障地址或A64 ESR；canonical但不可执行的目标属于转移完成后的取指故障。

操作数大小前缀66的near CALL/RET因Intel/AMD语义不同而明确报Unsupported；66的间接near JMP也尚未验收并明确拒绝。67仅改变显式目标地址计算，隐含RSP仍为64位；FS/GS在32位地址截断之后加完整base。支持普通C3/C2、F3 C3及MPX未提供时的F2 RET；F3 C2未实现。间接JMP/CALL的F2 BND与F3 NOTRACK前缀在当前不广告MPX/CET时不改变目标。TF单步、启用AC的对齐检查事件、CET/MPX，以及多个同时非法条件的完整异常优先级尚未验收。保留RFLAGS中的位不代表已实现这些事件。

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

REP 字符串指令在两次迭代之间收到控制通知时恢复到 REP 本身的 PC，RCX、RSI/RDI 与 CMPS/SCAS 的 RFLAGS 是已完成迭代的结果；重新执行继续剩余迭代，计数为零时直接结束。REPE/REPNE 在提交一次迭代以前先判定是否终止，终止的那次迭代提交后恢复到下一条 PC，不会因重新执行而多比较一次。与 [QEMU 的 REP 循环](https://github.com/qemu/qemu/blob/v10.1.0/target/i386/tcg/translate.c) 相同，恢复 PC 与剩余计数共同决定续跑位置。

REPE/REPNE CMPS/SCAS 的**访存故障**有不同的 flags 规则：[Intel 指令手册的 REP 条目](https://www.intel.com/content/dam/www/public/us/en/documents/manuals/64-ia-32-architectures-software-developer-vol-2b-manual.pdf) 要求保留已推进的指针与计数，但将 RFLAGS 回退到本次指令入口。生成码在入口用 x19 保存 Frame.flags，Frame.deferred 保留入口算术记录；后续迭代只更新当前 flags，tag 为零时其余延迟记录字不再有架构意义。恢复记录只在 REP 的实际访存点标明该快照：SEGV/BUS 使用入口 flags，BRK 与控制通知使用当前迭代 flags，不通过 ESR 是否存在来猜测恢复原因。没有每迭代的完整现场副本，也不改变 A64 的执行热路径。

执行线程首次登记时安装进程级处置：只处理落在本线程当前 Artifact 内的同步故障和控制通知，其余信号（含 `kill`、排队信号）原样转交原处置链。线程身份由常驻 pthread key 查找，信号处理不分配、不取锁。

## Target 与 CPU 特性

`A64Features` 显式记录 DIT 与 LSE。guest 获得某特性而原生目标不满足时构造失败；发布时用 `getauxval(AT_HWCAP)` 核对实际宿主，不满足返回 Unsupported，不消耗代码区。未向 guest 提供的特性指令交付精确的 SIGILL。
