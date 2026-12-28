# 代码生成：寄存器、访存与控制流

[文档目录](../../README.md) · [shim 概览](overview.md) · [x86 / x64 前端](x64-frontend.md) · [精确恢复](recovery.md) · [Hosted 执行](hosted.md) · [分层成本](../../results/shim.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/`

shim 的 A64 与 x86 / x64 前端共用一个 A64 后端。本页说明后端生成代码的结构：guest 寄存器布局、地址平移方式、TPIDR 与系统调用虚拟化以及跨产物控制流衔接。x86/x64 指令语义见 [x86 / x64 前端](x64-frontend.md)，故障与中断现场重建见[精确恢复](recovery.md)。

| 虚拟化 | 做法 |
|---|---|
| guest 地址 | 4 KiB 宿主与 16 KiB `Uniform` 页直接加窗口基址 `x27` 访存，不做逐访存范围检查（窗口两端 4 GiB 保护带拦截越界）；16 KiB 混合子页热点指令去优化为内联平坦 4 KiB PTE Soft-MMU 发射 |
| `TPIDR_EL0` / guest TLS | 读写 `Frame` 中的线程私有槽，热产物中驻留在空闲 GPR |
| A64 `SVC` | 离开生成码，交由 Sentry 处理 Linux 系统调用 |
| x64 `SYSCALL` | 命中 `/dev/xta64` 直通白名单时经 `platform/asl` 亲和门铃交 Sentry 并在 x64 原地续跑；其余经纯汇编 `shim_interwork_leave_syscall` 交回调用方。`EXECUTION_ENTER_PACKED` 路径显式禁用直通，统一返回 `ExecutionExit::Syscall` |

```mermaid
flowchart TB
    I["guest 指令流（A64 / x86 / x64）"] --> D["前端译码与可达区域分析"]
    D --> V["地址窗口、保留寄存器与系统指令适配"]
    V --> A["生成 A64 机器码与紧凑恢复记录"]
    A --> E["Arena 发布并在原生线程执行"]
    E -->|"同步故障或异步控制通知"| R["按原生 PC 恢复记录重建精确 guest 现场"]
```

`Frame` 是保存 guest 现场的结构，`GPR` 是通用寄存器，`PC` 是指令地址，`TLS` 是线程局部存储，`NZCV` 保存 A64 标志，`Q` 寄存器保存向量。更多缩写见[术语表](../../guide/glossary.md)。

## 寄存器契约

下表并列给出 A64 与 x64 / x86 的原生寄存器分工。32 位 `Isa::X86` 将 `EAX..EDI` 映射到 `x0..x7`（`ESP` 对应 `w4`），32 位写入清零高 32 位，且不使用 `R8–R15` 与 `XMM8–XMM15`。

| 寄存器 | A64 | x64 / x86 |
|---|---|---|
| `x0–x7` | 同号 guest GPR，常驻硬件 | `RAX/RCX/RDX/RBX/RSP/RBP/RSI/RDI`（`x4` 为 `RSP`）；x86 对应 `EAX..EDI`（`w4` 为 `ESP`），高位清零 |
| `x8–x15` | 同号 guest GPR，常驻硬件 | x64 对应 `R8–R15`；x86 不使用 |
| `x16`、`x17` | 后端临时寄存器；guest `x16`/`x17` 存于 `Frame` | 后端临时寄存器 |
| `x18` | Android 平台寄存器（ShadowCallStack），保持宿主值；guest `x18` 存于 `Frame` | 保持宿主值（供 Android 平台或 ARM64EC TEB 保留） |
| `x19–x22` | 同号 guest GPR，常驻硬件 | 驻留 4 字延迟标志记录，规则见[x64 的延迟标志](recovery.md#x64-的延迟标志) |
| `x23–x26` | 同号 guest GPR，常驻硬件 | 后端暂存；`x25`/`x26` 按需复用为 x64 共享[基址影子](#基址影子) |
| `x27` | 地址窗口基址 `B`（32 B 对齐）：guest 地址 `G` 映射为 `B + G` | 地址窗口基址 `B`（同 A64） |
| `x28` | 当前 `Frame` 指针 | 当前 `Frame` 指针 |
| `x29`、`x30` | 同号 guest GPR，常驻硬件 | 专用 x64 [基址影子](#基址影子)载体，非 guest 寄存器 |
| `SP` | `B + guest SP`，整个原生调用期间有效 | 宿主栈 |
| `Q0–Q31`、`NZCV`、`FPCR`/`FPSR` | guest 值常驻硬件 | `V0–V15` 驻留 `XMM0–15`（x86 仅 `XMM0–7`），`YMM` 高 128 位存 `Frame.q16–31`；`FPCR` 与 `MXCSR` 同步 |

### 保留寄存器与栈

A64 guest 的 `x16`/`x17`/`x18`/`x27`/`x28` 与运行时用途冲突，称为保留寄存器。编译器按整份产物的使用次数分配承载方式：

| 使用情况 | 保存位置与成本 |
|---|---|
| 至少使用三次，且存在空闲普通 GPR | 用空闲 GPR 承载；入口保存原 guest 值，出口写回保留值并恢复原值 |
| 使用较少或没有空闲 GPR | 按需读写 `Frame`，或临时借用本指令未触及的寄存器并在指令前恢复 |
| 中断或故障 | 恢复记录标明每条原生指令处的实际存放位置，不把临时值误认作 guest 值 |

链接器生成的四指令 A64 PLT 入口（`adrp x16, P; ldr x17, [x16, #o]; add x16, x16, #o; br x17`，地址连续且中间无跳转目标）会整体发射，不计入保留寄存器使用次数：

- **可折叠 GOT**：只读或可监视可写的 GOT 页在编译期[折叠 GOT 项](cache-and-coherence.md#折叠的-guest-数据)，把目标与 `P + o` 写回 `Frame` 的 `x17`/`x16`，将 `br x17` 降为单条 4 字节常数出口槽 `B`。
- **未折叠 GOT**：`x16` 装入 `P + o`，执行 `LDR X17, [X27, X16]` 读出 GOT 项并直接从 `x17` 原位查表。
- **精确恢复**：`x16` 的中间值 `P` 仅记录在恢复布局中，四条 guest 指令边界均可精确恢复；GOT 不可读时故障停在 `LDR`，此时 `x16` 为 `P`。

A64 硬件 `SP` 保存 `B + guest SP`。以 `SP` 为基址的访存保留原编码、写回和硬件对齐检查，真实对齐故障换算回 guest 地址。`ADD/SUB SP, SP, #imm` 原样执行；仅在把 `SP` 当作普通数值读写时才加减 `B`。

由于硬件 `SP` 指向 guest 栈，运行时强制三条约束：

- 执行线程登记独立信号栈（至少 128 KiB，两端保护页），六个托管信号（`SEGV`、`BUS`、`ILL`、`FPE`、`TRAP`、`CHLD`）始终带 `SA_ONSTACK` 安装。
- 出口查表与入退场汇编绝不触碰 `SP` 下方内存：查表仅用 `x16`/`x17`，入口与控制块经 `Frame.tables` 和 `Frame.control` 访问。
- 受控执行线程在创建时屏蔽未托管的异步信号。

## 访存

| 形态 | 生成代码 |
|---|---|
| 普通 GPR 基址 + 立即数/寄存器偏移 | 首次 `ADD X16, X27, Xn` 后保留原寻址编码。A64 直线段内若基址与 `x16` 未改写，后续同基址标量、成对、`[base, idx]` 与 SIMD 访存直接复用 `x16`；循环热基址与 x64 访存另可启用[基址影子](#基址影子) |
| A64 驻留保留寄存器访存 | 驻留于空闲 GPR 的保留寄存器直接充当访存源/目的，仅合成地址自覆盖时经 `x17` 中转 |
| 前/后索引写回（普通 GPR 基址） | 先 `ADD/SUB Xn, Xn, #imm` 推进基址，再经 `x16` 中原映射地址访存；故障或中断时从 `x16` 恢复原基址 |
| `SP` 基址 | 原编码直接以硬件 `SP` 为基址，写回即提交 |
| 成对与 SIMD structure/lane | `LDP`/`STP`、`LDPSW` 与 `LD1–LD4`/`ST1–ST4`/`LDnR` 保留单条原生指令及其原子性条件，仅替换基址与索引寄存器 |
| LSE 原子九族 | 地址平移后发射单条原生原子指令（`CAS`、`SWP`、`LDADD` 等）；要求宿主 LSE，无软件展开 |
| `LDXR`/`STXR`、`LDAR`/`STLR` | 发射原生指令；含独占 load 的区域整体留在单一 Artifact，见[独占访问](#独占访问) |
| x86 / x64 访存 | 普通访存不插屏障，内存序见 [x64 内存序](x64-frontend.md#x64-内存序strongmem0)；当 load 目的非实际原生地址寄存器时先读暂存再提交 |

DBT 在 Direct / Uniform 路径不做逐访存范围检查：A64 与 x86/x64 普通数据访存（含栈槽）均将有效地址加 `B` 后直接执行，越出窗口时由两端保护带或宿主映射报告 `SIGSEGV`。运行期非 canonical 数据地址在 Direct 路径产生带故障地址的 `SIGSEGV`，而非 Linux 对 `#GP`/`#SS` 报告的 `SI_KERNEL`（Linux `#SS` 对应 `SIGBUS`）。

### 16 KiB 子页 Soft-MMU 发射与块首快路径

在 16 KiB 宿主上，后端通过 `Compiler::compile_block_with(..., SoftMmuMode)` 共用同一套 Soft-MMU 发射实现冷单步（`SingleStep`）与热去优化（`Deopt`），不另写客体 ISA 解释器；4 KiB 宿主与未去优化块始终走 `Direct`（零指令变化）。

- **零额外 GPR、零 `NZCV` 内联翻译序列**：仅使用临时寄存器 `x16`/`x17` 覆盖全部 A64/x64/x86 访存族（标量、成对、SIMD、`LD1–LD4`、`FX`/`XSAVE`/`x87`、字符串与原子指令），全路径禁用基址影子、`a64_mapped_base` 与 `Location::GuestAddress(16)`：
  1. `N > 1` 时先做跨 4 KiB 检测（`add x17, x16, #(N-1); eor x17, x17, x16; tbnz x17, #12, .Lslow_cross`）；
  2. 动态窗口边界检查（`ldr x17, [x28, #WINDOW_SIZE]; sub x17, x16, x17; bic x17, x17, x16; tbz x17, #63, .Lslow_oob`），无 `NZCV` 副作用地精确拦截 `[window_size, u64::MAX]`；
  3. 平坦 4 KiB PTE 查询（`ldr x17, [x28, #PAGE_TABLE]; ror x16, x16, #12; ldr x17, [x17, w16, uxtw #3]; ror x16, x16, #52`）；
  4. `cbz x17, .Luniform` 直通主窗（加 0），否则校验 `PTE_EFF_R` / `PTE_EFF_W`（失败进 `.Lslow`），清除低 12 位得 `alias_delta` 后计算 `host_va = x27 + x16 + x17`。`SingleStep` 模式在 `.Luniform` 前无条件记录 `Frame.soft_mmu_ea` 供 `AliasPool` 截断 `SIGBUS` 恢复精确地址。
- **跨 4 KiB 跳板（`.Lslow_cross`）**：冷桩在产物末尾保存 `Frame.soft_mmu_ea` 并内嵌 8 字节对齐 64 位 `SoftMmuCrossDesc`（位于 `.Lret - 8`），跳转 `shim_soft_mmu_trampoline`（在宿主栈建立 832 B 帧保存 `x0..x15`、`x19..x26`、`x29..x30`、`q0..q31`、`NZCV`、`FPCR`/`FPSR` 并恢复宿主 `x18`）。Rust 助手 `shim_helper_soft_mmu_cross` 按先 P0 后 P1 校验权限与 EOF，写操作先经 `shim_probe_write_u8`（无竞态 `ldxrb`/`stxrb`）探测两页避免半提交副作用，随后经栈缓冲分半读写并直接提交目的寄存器、前/后索引写回、`LD1–LD4` 交织/去交织或 `x87` 10 字节扩展精度数。成功返回 `.Lret + 4`（跳至提交后恢复点），故障返回 `.Lret + 0`（执行 1 字 `BRK`）。
- **x64/x86 跨页原子**：`CMPXCHG16B` 先校验 16 字节对齐 `#GP` 再翻译；单 4 KiB 原子翻译一次后原地执行原生 LSE/LLSC 或 16 B 内宽原子；跨 4 KiB 原子经 `ExitKind::AtomicBegin` 进入进程内 `atomic_sync::exclusive()`，再由 Soft-MMU 分半读写提交。
- **块首 `PTE == 0` 快慢双路径分流（Block-Entry Fast/Slow Split）**：对含循环（含 `REP MOVS/STOS/LODS/CMPS/SCAS`）或至少 2 处去优化访存的块（上限 256 指令、至多 4 个独立入口/前缀拷贝基址、不含原子/独占指令），在块首以零 `NZCV` 守卫核对每个基址满足非跨 4 KiB、在窗口内且 `PTE == 0`。全部命中进入 100% 无损原生 `[x27 + reg]` Fast Body（循环回边留在 Fast Body 内）；任一未命中进入完整 Soft-MMU Slow Body。Uniform 推进到 Mixed 页边界时至多触发 1 次单步过渡故障即转入 Slow Body，无活锁。
- **A64 块级 `SP` 基址缓存与批量去优化**：保持硬件 `SP = B + guest_sp` 不变。当 A64 块内去优化点为 `[sp, #off]`（支持整块 `SP` 不变、序言常量 `add/sub sp, sp, #imm12` 与尾声 `SP` 恢复，排除循环改写 `SP` 或偏移跨度 `> 4096`），通过 `Aliases` 借用 1 个空闲 GPR 载体，在块首一次完成 16 字节 `SP` 对齐检查（保 `SCTLR_EL1.SA0`）、单 4 KiB 跨度校验与平坦 PTE 翻译，装入 `carrier = sp + sp_delta + alias_delta`（同时覆盖 Uniform 与 M2 混合栈）。命中后块内标量、成对与 SIMD `[sp, #off]` 各退化为单条 `[carrier, #off]` 指令，未命中走完整 Soft-MMU 慢体；运行时通过 `collect_block_sp_access_pcs` 将同块全部 `SP` 访存一次批量去优化，避免连续重编。

### x64 寻址编码与目的寄存器保护

x86 / x64 有效地址与目的写回在编译期按最短形式发射：

- **常数与复杂有效地址**：编译期常数地址在 64 位模式下先验 canonical（非法直接发射 `#GP`），装入 `x16` 后以 `[x27, x16]` 访存；guest PC 派生值随产物重定位。24 位以内位移最多用两条 `ADD/SUB` 立即数；复杂基址/索引/位移先在 `x16` 合成 guest 地址再以 `[x27, x16]` 加窗口基址。例如 `movupd xmm7, [r15+8*r9-0x10]` 生成 `ADD X16, X15, X9, LSL #3`、`SUB X16, X16, #0x10` 与 `LDR Q7, [X27, X16]`。
- **32 位地址、段基址与向量访存**：32 位地址用 `UXTW` 同步截断并把窗口加法并入最后一步；不检查对齐的 128 位以内 SSE/VEX.128 访存与整数访存共用最短编码及[基址影子](#基址影子)；对齐检查、256 位分半与 MMX 访存先在 `x16` 合成地址。
- **控制目标 canonical 检查**：64 位 `CALL`/`RET`/`JMP` 的动态目标用 `SBFX`/`EOR` 做单地址符号扩展检查（内核半区亦属 canonical）。
- **全宽 load 直接写目的**：32/64 位 `MOV`、`MOVZX`/`MOVSX`、64 位 `POP` 与非 VEX 整寄存器 SSE load 直接写目的寄存器。按 [Armv8-A 手册 DDI0487A.k，D1-1551](https://www.bitsavers.org/components/arm/ARM_Architecture_Reference_Manual_ARMv8_Rev_A.k_201609.pdf)，同步 Data Abort 允许置非地址输入目的为 `UNKNOWN`；缺页重做会完整覆盖，仅交付 guest 故障时信号帧目的可能与旧值不同（与原版 Box64 一致）。
- **目的兼作地址输入时的保护**：
  - 8/16 位、高字节 load 及一般“目的同时是地址输入”的 load 先读入 `x17`，成功后写回 guest，恢复布局保留未写位。
  - `LDR x0, [x27, x0]` 这类目的恰为实际索引寄存器的形式由架构保证故障不变，直接发射。
  - 目的即基址且 `Rn` 指向 `B + 基址`（`x16` 或基址影子）时直接发射，例如 `mov rax, [rax+0x18]` 生成单条 `LDR X0, [Xn, #0x18]`，故障恢复将 `RAX` 绑定为 `Rn - B`，链表遍历零额外复制。

### 基址影子

shim 的 executor 运行在 Android 应用进程中，guest 地址必须平移到窗口基址 `B`。基址影子把 `B + 基址` 缓存在原生载体寄存器中，使 `[基址 + 位移]` 与成对访存各省为 1 条指令，`[基址 + 索引 + 位移]` 省为 2 条。

基址影子仅适用于 `Isa::A64` 与 64 位 `Isa::X64`（要求 `AddressWidth::Bits64` 且无段覆盖）；32 位 `Isa::X86` 始终走 32 位截断寻址，不使用基址影子。

- **x64（至多 4 槽）**：前 2 槽固定占用专用原生寄存器 `x29`/`x30`；满额且存在高收益基址时，后 2 槽按需复用共享暂存通道 `x25`/`x26`，并独立跟踪破坏位图（`CLOBBER_X25` / `CLOBBER_X26`），一条通道被破坏时另一条保持存活。
- **A64（至多 2 槽）**：非独占区域从保留寄存器分配后的剩余空闲 GPR 中借用至多 2 个载体，随 `Aliases` 在入口/出口保存恢复原 guest 值。阈值取循环加权 `A64_MIN_SCORE = 8`，仅在循环体复用基址时分配。

| 环节 | 做法 |
|---|---|
| 装入与循环不变量提升 | 在 IR 上执行前向必达分析：对单顺落入口自然循环（`natural_loops`），循环不变量基址经 `shadow_hoist` 在循环头对齐前一次装入，循环体内零重装；其余位置仅在影子可能过期（入口、调用/原子续点、基址改写、合流或通道破坏）时重装 `ADD Xshadow, X27, Xbase` |
| 选择 | 按循环深度加权统计有效访存次数，择优分配；改写基址或指令内循环的栈、串与原子形式不使用影子 |
| 恢复 | 影子本身不是 guest 状态，恢复记录不引用它（A64 借用的空闲 GPR 由入口/出口别名表恢复原值）；装入指令位于指令开头恢复点内，中断时整条重做 |
| 机器码校验与降级 | 发射后从全部原生入口重做必达分析，逐点核对影子读点及冷路径 Helper 破坏集（保留 `x29`/`x30` 与未改写 guest GPR）。x64 共享槽未通过先降级为仅保留 `x29`/`x30` 重发，仍不满足则关闭影子重发 |

## 系统指令

| 指令 | 处理 |
|---|---|
| HINT 空间（`NOP`、`YIELD`、`WFE`/`WFI`、`SEV`、PAuth `*SP`/`1716`、`BTI`、`CSDB` 等） | 按 guest `NOP` 处理。Sentry 不向 guest 提供 PAuth、BTI 或 GCS，不可原样执行以免宿主密钥改写 `LR` |
| `DC CVAU`/`CVAC`/`CIVAC`/`ZVA` | Direct 路径以 `B + guest 地址` 执行真实指令；16 KiB Soft-MMU 路径经平坦 PTE 翻译至 `alias_va` 后执行（`DC CVAU`/`CVAC` 走 `CacheRead`，`DC CIVAC` 走 `CacheWrite`，`DC ZVA` 走 `Write`） |
| `IC IVAU` | 执行真实指令并将逻辑 `guest_ea` 行地址暂存到 `Frame`（Soft-MMU 路径直接读取逻辑 `guest_ea`，不从 `alias_va - x27` 反推）；暂存满时回 Rust 交付并重试，见[源码一致性](cache-and-coherence.md#源码一致性) |
| `ISB` | 原样执行 |
| `IC IALLU`/`IALLUIS` | EL0 不可用，交付 `SIGILL` |
| `DMB` | 原样执行 |
| `DSB` | 原样执行；若 `Frame` 有暂存 `IC` 行则回 Rust 合并交付 |
| `CNTFRQ_EL0`、`CNTVCT_EL0` 读取 | 原样执行，与 Sentry vDSO 共用同一宿主计数域 |
| `CTR_EL0` 读取 | 原样执行并清除 `DIC`（bit 29），确保代码修改经 `IC` 声明，见[源码一致性](cache-and-coherence.md#源码一致性) |
| `DCZID_EL0` 读取 | 原样执行，保留宿主 `DC ZVA` 清零块几何 |
| `MRS`/`MSR` `NZCV`、`FPCR`、`FPSR` | 原样执行，仅重命名 `Rt`；三者在整个原生调用期间即 guest 值 |
| `HLT` | EL0 未定义，交付 `SIGILL`；ISA 切换不依赖指令编码 |
| `BRK` | 真实陷阱，经精确恢复交付 |
| `DIT` 三种访问 | 目标声明 `DIT` 时支持 |

其余系统寄存器访问均不开放。冷构造时核对宿主 cache 行与清零块不超过页大小，页对齐平移因此保持行与块边界。

## 控制流与代码区域

**区域与调用并入。** A64 入口沿已取得来源收集直接跳转、条件分支与顺序后继组成单一 Artifact，内部边直接走原生分支。当 `BL` 目标已在区域内时，写入完整 `LR` 后直接跳转并将返回点并入区域；区域内 `RET` 先与已知返回点做 64 位比较（多返回点共用按 PC 位划分的比较树），未命中则沿 Return 出口离场。A64 与 x86/x64 的区域外条件跳转统一下沉至产物尾部冷区（`far_exits`），保持顺落热路径连续。

**循环对齐与边界。** 产物起点按 64 字节发布；区域内向后跳转目标（循环头）在填充不超过 16 字节时对齐到 32 字节（填充的 `NOP` 归属循环头恢复点），降低热循环对取指块偏移的敏感度。执行端不维护私有返回栈，guest 改写 `LR` 或栈上返回地址时按真实值执行。区域跨度上限为 16 KiB，不递归扫描任意调用目标；`SVC` 形成出口，`IC` 暂存失效行，`DSB` 在有待交付行时退出，`ISB` 原样执行且不中断扫描。

**跨产物衔接与原生位图检查。** 区外 Jump、Call、Return 与顺序接续通过常数出口槽 `B` 或内联查询当前 ISA 独立跳转表直接衔接已准入产物，不回 Rust；常数槽改写、查找缓存、撤销与回收机制见[原生分派](cache-and-coherence.md#原生分派跳转表与发布同步)。无待补缺边且非独占的 A64/x86/x64 产物均可准入；仅可衔接的 `Isa::X64` 产物在末尾额外附带共享 3 指令 `INTERWORK_NATIVE_CHECK` 出口桩（查 `Frame.native_code_bitmap`），桩代码不编码运行期位图地址，保持 L2 持久缓存 `SHC3` 位置无关。

### 独占访问

含 `LDXR`/`LDXP` 的区域按整区寄存器使用分析，将保留寄存器与实际用到的 TLS 放进空闲普通 GPR 或 Q lane，使 `LDXR`/`LDXP` 与 `STXR`/`STXP` 之间不访问 `Frame`、不回 Rust，成败完全由硬件独占监视器决定。

在 16 KiB 宿主上，含独占区的产物（`Artifact::has_a64_exclusive`）一遇混合子页故障即触发**整区去优化**（跳过冷阈值）：

- **预解载体快路径（`PreResolved`）**：独占窗内无其他混合访存且基址不变时，在 `LDXR`/`LDXP` 之前一次查平坦 PTE 并把 `alias_va` 存入额外借用的空闲 GPR 或 Q lane（同时将 `!EFF_W` 编码到 bit 63），确保 `LDXR..STXR` 之间零额外内存访问；`STXR`/`STXP` 测试 bit 63，无写权限时经冷桩带 `guest_ea` 触发 `BRK #0x7001`，避免只读 M2 页活锁。
- **排他串行回退（`AtomicSync`）**：独占窗内夹杂其他访存、基址变化或无可用载体时，块入口经 `ExitKind::AtomicBegin` 申请进程内 `atomic_sync::exclusive()`，以 `Frame.soft_mmu_val[1]` 维护局部独占标志并将 `STXR`/`STXP` 降级为普通 Soft-MMU 写入。

跨 `BR`/`BL`/`RET` 冷边界保持硬件独占监视器进展仍不受支持。

## Target 与 CPU 特性

`A64Features` 显式声明 `DIT`、`LSE`、`AES`、`PMULL` 与 `CRC`。若 guest 要求某特性而原生目标不满足，构造直接失败；发布前再用 `getauxval(AT_HWCAP)` 核对实际宿主，不满足则返回 `Unsupported` 且不消耗代码区。未向 guest 开放的特性指令交付精确 `SIGILL`。
