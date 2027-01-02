# 代码生成：寄存器、访存与控制流

[文档目录](../../README.md) · [shim 概览](overview.md) · [x86 / x64 前端](x64-frontend.md) · [精确恢复](recovery.md) · [双宿主页虚拟化](subpage-virtualization.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/src/backend/` · `runtime/executor/rust/src/ir/` · `runtime/executor/rust/src/target.rs`

即使客体程序本身也是 ARM64 指令，也不能原样直接执行——执行引擎必须把 guest 的访存限制在受控地址窗口内、把线程私有存储（TLS）隔离开，还要拦截系统调用交回 Sentry。`shim` 的 A64 前端与 x86 / x64 前端共用同一个 A64 后端。本页说明最常用的 **Direct（直映）路径**怎样生成原生代码，涵盖寄存器分工、地址窗口、基址影子、访存编码、A64 系统指令、控制流区域与目标 CPU 特性。16 KiB 宿主遇到混合子页时的 Soft-MMU 翻译、快慢分流与 A64 块级 `SP` 缓存见[Layer 3: DBT Soft-MMU 与故障恢复](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复)；x86/x64 指令语义见 [x86 / x64 前端](x64-frontend.md)；故障与中断现场重建见[精确恢复](recovery.md)。

| 虚拟化目标 | Direct 路径做法 |
|---|---|
| guest 地址 | 直接给有效地址加上窗口基址 `x27` 访存，不做逐次软件边界检查（窗口两端各放 4 GiB `PROT_NONE` 保护带，由硬件拦截越界）；在 16 KiB 宿主页内核上，反复命中混合子页的热点指令会重编（去优化）走 [Soft-MMU](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复) |
| `TPIDR_EL0` / guest TLS | 读写 `Frame` 里的线程私有槽；高频访问的热产物会把它暂驻在空闲通用寄存器（GPR）中 |
| A64 `SVC` | 离开生成的机器码，把 Linux 系统调用交回 Sentry 处理 |
| x64 `SYSCALL` | 命中 `/dev/xta64` 白名单时走亲和门铃直通 Sentry 并在原地继续跑，其余交回调用方（`EXECUTION_ENTER_PACKED` 显式禁用直通），详见 [interwork 互调层](x64-compat.md#devxta64-执行接口) |

## 地址窗口与寄存器模型

Executor 进程会在虚拟地址空间里预留一大片连续区域（默认 320 GiB，其中 312 GiB 供 guest 使用），把窗口基址 `B` 固定放在原生寄存器 `x27` 中。这样任何 guest 地址 `G` 只要加上 `x27` 就能直接访问，不需要每次访存都插入软件范围判断；一旦越界，窗口上下两端的 4 GiB `PROT_NONE` 保护带会让硬件直接报错：

```mermaid
flowchart LR
    subgraph Regs["原生寄存器分工（A64 后端）"]
        R1["x27：地址窗口基址 B（32 B 对齐）"]
        R2["x28：当前 Frame 指针"]
        R3["x16 · x17：后端临时寄存器"]
        R4["x18：保留宿主值（ShadowCallStack / TEB）"]
        R5["x19..x22：A64 存 GPR · x86/x64 存延迟标志"]
        R6["x29..x30：A64 存 GPR · x64 存专用基址影子"]
    end
    subgraph VA["Executor 进程地址窗口（320 GiB 保留）"]
        G1["低端 4 GiB PROT_NONE 保护带"]
        GW["Guest 窗口 B .. B + capacity（默认 312 GiB）"]
        G2["高端 4 GiB PROT_NONE 保护带"]
    end
    R1 -->|"guest 地址 G 映射为 B + G"| GW
    R2 -->|"TLS · 跳转表 · Helper · Soft-MMU 元数据"| FR["线程私有 Frame"]
```

本文常见缩写含义：`Frame` 保存 guest 现场快照，`GPR` 是通用寄存器，`PC` 是指令地址，`TLS` 是线程局部存储，`NZCV` 是 A64 条件标志寄存器，`Q` 寄存器保存 SIMD 向量；更多术语见[术语表](../../guide/glossary.md)。

## 寄存器契约

下表对照列出 A64 与 x64 / x86 两种前端下每个原生 A64 寄存器的分工。32 位 `Isa::X86` 将 `EAX..EDI` 映射到 `x0..x7`（其中 `ESP` 对应 `w4`），32 位写入自动清零高 32 位，不使用 `R8–R15` 与 `XMM8–XMM15`。

| 寄存器 | A64 | x64 / x86 |
|---|---|---|
| `x0–x7` | 同号 guest GPR，常驻硬件 | `RAX/RCX/RDX/RBX/RSP/RBP/RSI/RDI`（`x4` 为 `RSP`）；x86 对应 `EAX..EDI`（`w4` 为 `ESP`），写入时清零高 32 位 |
| `x8–x15` | 同号 guest GPR，常驻硬件 | x64 对应 `R8–R15`；x86 不使用 |
| `x16`、`x17` | 后端临时寄存器；guest `x16`/`x17` 存在 `Frame` 中 | 后端临时寄存器 |
| `x18` | Android 平台寄存器（ShadowCallStack），保持宿主值；guest `x18` 存在 `Frame` 中 | 保持宿主值（Android 平台或 ARM64EC TEB） |
| `x19–x22` | 同号 guest GPR，常驻硬件 | 存放 4 字延迟标志记录，见[x64 的延迟标志](recovery.md#x64-的延迟标志) |
| `x23–x26` | 同号 guest GPR，常驻硬件 | 后端暂存；`x25`/`x26` 按需复用为 x64 / x86 共享[基址影子](#基址影子) |
| `x27` | 地址窗口基址 `B`（32 B 对齐）：guest 地址 `G` 映射为 `B + G` | 地址窗口基址 `B`（与 A64 相同） |
| `x28` | 当前 `Frame` 指针 | 当前 `Frame` 指针 |
| `x29`、`x30` | 同号 guest GPR，常驻硬件 | 专用的 x64 / x86 [基址影子](#基址影子)载体，不存 guest 寄存器 |
| `SP` | `B + guest SP`，整个原生调用期间保持有效 | 宿主栈指针 |
| `Q0–Q31`、`NZCV`、`FPCR`/`FPSR` | guest 值常驻硬件 | `V0–V15` 驻留 `XMM0–15`（x86 仅 `XMM0–7`），`YMM` 高 128 位存 `Frame.q16–31`；`FPCR` 与 `MXCSR` 保持同步 |

### 保留寄存器与栈

因为后端把原生 `x16`/`x17`/`x18`/`x27`/`x28` 留作运行时专用，所以 A64 guest 程序用到的这 5 个寄存器被称为**保留寄存器**。编译器会统计整份产物里它们的使用频次，择优选择存放方式：

| 场景 | 保存位置与精确恢复规则 |
|---|---|
| 至少使用 3 次，且产物里有空闲普通 GPR | 借用空闲 GPR 承载：入口先保存被借寄存器的原 guest 值，出口再写回保留寄存器值并还原原值 |
| 使用不到 3 次，或没有空闲 GPR | 按需直接读写 `Frame`，或者临时借用一个当前指令未用到的寄存器并在指令执行前还原 |
| 四指令 A64 PLT 入口（`adrp x16; ldr x17; add x16; br x17`） | 作为整体识别并生成，不计入保留寄存器使用次数。如果目标 GOT 项可以编译期折叠（见[折叠的 guest 数据](cache-and-coherence.md#折叠的-guest-数据)），就化简为单条 4 B 常数出口槽 `B`；不能折叠时先装入 `P + o`，再用 `LDR X17, [X27, X16]` 原位查表。`x16` 的中间值 `P` 会记在恢复布局里，四条指令的任一边界都能精确恢复 |
| 中断或故障 | 恢复记录标明了每条原生指令处各寄存器的实际存放位置，绝不会把临时值误认作 guest 值 |

为了省去每次访问栈都要加基址的开销，A64 硬件 `SP` 直接保存 `B + guest SP`。这样以 `SP` 为基址的访存可以保留原指令编码、写回语义和硬件对齐检查，真触发对齐故障时再把地址换算回 guest 栈地址；`ADD/SUB SP, SP, #imm` 也能原样执行，只有在把 `SP` 当普通数值读写时才需要加减 `B`。为了让宿主栈和信号机制不被这一设计干扰，运行时强制三条约束：
1. 每个执行线程都登记独立信号栈（≥128 KiB，两端各带保护页），六个托管信号（`SEGV`、`BUS`、`ILL`、`FPE`、`TRAP`、`CHLD`）始终带 `SA_ONSTACK` 安装。
2. 出口查表与入退场汇编绝不碰 `SP` 下方内存：查表只用 `x16`/`x17`，入口与控制块统一通过 `Frame.tables` 和 `Frame.control` 访问。
3. 受控执行线程创建时屏蔽所有未托管的异步信号。

## 访存

在 Direct 路径（4 KiB 宿主页内核，以及 16 KiB 宿主页内核上的 `Uniform` 页）上，后端不会在每次访存前插范围检查：它把有效地址直接加上 `B` 发起访存，越出地址窗口由两端 4 GiB 保护带或宿主内核映射触发 `SIGSEGV`。需要注意的是，运行期如果出现非 canonical 数据地址，Direct 路径产生的是带故障地址的 `SIGSEGV`，而不是 Linux 对 `#GP`/`#SS` 报告的 `SI_KERNEL`。16 KiB 混合子页去优化块的 Soft-MMU 翻译、跨 4 KiB 跳板、块首快慢分流与 A64 块级 `SP` 缓存统一见[Layer 3: DBT Soft-MMU 与故障恢复](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复)。

| 访存形态 | Direct 路径生成代码 |
|---|---|
| 普通 GPR 基址 + 立即数/寄存器偏移 | 首次执行 `ADD X16, X27, Xn` 后保留原寻址编码；在 A64 直线片段内，只要基址和 `x16` 没被改写，后续的标量、成对、`[base, idx]` 与 SIMD 访存会直接复用 `x16`；热循环与 x64 还可进一步启用[基址影子](#基址影子) |
| A64 驻留保留寄存器访存 | 已驻留在空闲 GPR 里的保留寄存器直接作源或目的，只有在合成地址会覆盖自身时才通过 `x17` 中转 |
| 前/后索引写回（普通 GPR 基址） | 先执行 `ADD/SUB Xn, Xn, #imm` 推进基址，再用 `x16` 里原来的映射地址访存；如果访存故障或被中断，就从 `x16` 还原原基址 |
| `SP` 基址 | 保留原编码直接以硬件 `SP` 为基址，写回同步提交 |
| 成对与 SIMD structure/lane | `LDP`/`STP`、`LDPSW` 与 `LD1–LD4`/`ST1–ST4`/`LDnR` 保留单条原生指令及其原子性条件，只替换基址与索引寄存器 |
| LSE 原子九族 | 平移地址后直接发射单条原生原子指令（`CAS`、`SWP`、`LDADD` 等）；要求宿主支持 LSE，不做软件展开 |
| `LDXR`/`STXR`、`LDAR`/`STLR` | 发射原生指令；含独占 load 的区域整体留在单个 `Artifact` 内，见[独占访问](#独占访问) |
| x86 / x64 访存 | 按 `Target.x64_tso` 4 级内存序（见下文[x64 分级 TSO 内存序](#x64-分级-tso-内存序)）发射普通或有序访存；当 load 的目的寄存器不是实际原生地址寄存器时，先读入暂存寄存器再提交 |

### x64 分级 TSO 内存序

`runtime/executor/rust/src/backend/memory/tso.rs` 按 `Target.x64_tso`（与 `asl_abi_shim::ExecutionTsoMode` 一一对应）对 x86/x64 普通访存实施 4 档分级有序发射，并在宿主缺少硬件 RCpc 扩展或客体 PC 命中 `tso_unaligned_pcs` 时自动回退到 Half-Barrier：

| 档位（`X64TsoMode`） | 标量 Load | 标量 Store | SIMD / 串操作 | 典型调用方默认值 |
|---|---|---|---|---|
| `Relaxed (0)` | 普通 `LDR` | 普通 `STR` | 普通 `LDR Q`/`STR Q` | Linux Box64/Box32（`BOX64_DYNAREC_STRONGMEM=0`） |
| `StoreRelease (1)` | 普通 `LDR` | `STLUR`（`LRCPC2`）或 `STLR` | 普通 `LDR Q`/`STR Q` | 无 `FEAT_LRCPC` 宿主上的 Wine |
| `ScalarTso (2)` | `LDAPUR`（`LRCPC2`）/ `LDAPR`（`LRCPC`，有符号扩充接 `SXT*`）/ `LDR + DMB ISHLD`（无 `LRCPC`） | `STLUR`（`LRCPC2`）或 `STLR` | 普通 `LDR Q`/`STR Q` | ARMv8.3+（`FEAT_LRCPC`）宿主上的 Wine |
| `Full (3)` | 同档位 2 | 同档位 2 | 向量 `LDAPUR`/`STLUR`（`LRCPC3`）或 `LDR Q + DMB ISHLD` / `DMB ISH + STR Q`；`REP MOVS`/`STOS` 补屏障 | 显式 `BOX64_DYNAREC_STRONGMEM=3` 或 `ASL_XTA64_TSO=3` |

若有序访存在运行期遇到未对齐客体地址触发 `SIGBUS/BUS_ADRALN`，信号恢复路径会将其登记进 `tso_unaligned_pcs` 并将该 PC 单点重编为 Half-Barrier（`LDR + DMB ISHLD` / `DMB ISH + STR`），详见[x64 TSO 非对齐自愈](recovery.md#x64-tso-非对齐自愈)。

### x64 寻址编码与目的寄存器保护

x64 支持复杂的“基址 + 比例变址 + 位移”寻址，同时需要确保 load 指令在发生缺页故障时不会把用于算地址的原寄存器破坏掉。后端按以下五条规则处理：

| 类别 | 后端发射与故障恢复规则 |
|---|---|
| 常数与复杂有效地址 | 64 位编译期常数地址先检查是否 canonical（非法直接发射 `#GP`），装入 `x16` 后以 `[x27, x16]` 访存；由 guest PC 派生的地址会随产物重定位。24 位以内位移最多用 2 条 `ADD/SUB` 立即数；复杂基址/索引/位移先在 `x16` 算出 guest 地址再加窗口基址（例如 `movupd xmm7, [r15+8*r9-0x10]` 会生成 `ADD X16, X15, X9, LSL #3` + `SUB X16, X16, #0x10` + `LDR Q7, [X27, X16]`） |
| 32 位地址、段基址与向量 | 无段覆盖的 32 位 `LEA` 与普通访存有效地址直接发射 32 位 `ADD/SUB Wd` 原地回绕并清零高 32 位（无尾部 `MOV Wd, W16`），`Plain`/`HalfBarrier` 访存用 `[X27, X16]` 两指令完成；带窗口加法的未影子化 32 位地址用 `UXTW` 截断并把窗口加法并入最后一步；不要求对齐检查的 ≤128 位 SSE/VEX.128 与 x87 缓存段访存共用最短编码与[基址影子](#基址影子)；需要对齐检查、256 位拆半与 MMX 的访存先在 `x16` 合成地址 |
| 动态控制目标 canonical 检查 | 64 位 `CALL`/`RET`/`JMP` 的动态目标用 `SBFX`/`EOR` 做单地址符号扩展检查（内核半区同样算 canonical） |
| 全宽 load 直写目的 | 32/64 位 `MOV`/`MOVZX`/`MOVSX`、64 位 `POP` 与非 VEX 整寄存器 SSE load 直接写入目的寄存器。按 Armv8-A 手册，同步 Data Abort 允许非地址输入的目的寄存器变为 `UNKNOWN`，缺页重做时会完整覆盖，只有在真正向 guest 交付故障时它才可能与旧值不同（这一行为与原版 Box64 一致） |
| 目的兼作地址输入 | 8/16 位、高字节 load，以及一般“目的同时充当地址输入”的 load，都会先读到 `x17` 再提交。两类特例可以直接发射：`LDR x0, [x27, x0]` 由硬件保证故障时不破坏 `x0`；目的即基址且 `Rn` 正指向 `B + 基址`（来自 `x16` 或基址影子）时直接发射（如 `mov rax, [rax+0x18]` → `LDR X0, [Xn, #0x18]`），故障恢复会把 `RAX` 还原为 `Rn - B`，从而让链表遍历零额外复制 |

### 基址影子

如果热循环或直线访存序列反复通过同一个指针访存（比如连续读取结构体多个字段、栈帧局部变量或 x87 浮点蝶形数组），每次都先算一遍 `B + 基址` 会平白多出 1–2 条地址计算指令。**基址影子**把 `B + 基址` 缓存在原生载体寄存器里，让 `[基址 + 位移]` 和成对访存各省成 1 条指令，`[基址 + 索引 + 位移]` 省成 2 条指令。该优化支持 `Isa::A64`、64 位 `Isa::X64`（`AddressWidth::Bits64` 且无段覆盖）以及 32 位 `Isa::X86`（`AddressWidth::Bits32`、无段覆盖且无 SIB 索引）；Soft-MMU 路径不使用基址影子。

| 维度 | 做法与不变量 |
|---|---|
| 载体分配 | **x64 / x86（最多 4 槽）**：前 2 槽固定使用专用寄存器 `x29`/`x30`（覆盖标量、SIMD、间接 `CALL`/`JMP`、`PUSH [mem]` 与 `x87` 内存操作数）；这两槽占满且还有高收益基址时，后 2 槽按需借用共享暂存 `x25`/`x26`，并用破坏位图（`CLOBBER_X25`/`CLOBBER_X26`）单独跟踪。含 `POPA/POPAD` 或 16 位串操作的 32 位区域自动禁用影子。**A64（最多 2 槽）**：在非独占区域中，从保留寄存器分配剩下的空闲 GPR 里借用，随 `Aliases` 在入口保存、出口恢复，循环加权收益阈值 `A64_MIN_SCORE = 8` |
| 装入与循环不变量提升 | 在 IR 上沿控制流向前做必达分析：对于单顺落入口的自然循环（`natural_loops`），循环不变量基址通过 `shadow_hoist` 提到循环头对齐前一次装入，循环体内零重装；其他位置只在影子可能过期（入口、调用/原子续点、基址改写、分支合流或通道被破坏）时重新装入（A64/x64 为 `ADD Xshadow, X27, Xbase`，32 位 x86 为 `ADD Xshadow, X27, Wbase, UXTW`） |
| 32 位 `Isa::X86` 回绕守卫 | 仅零位移（`disp == 0`）的槽绝不发生 32 位回绕，直接以单条 `ADD Xshadow, X27, Wbase, UXTW` 装入、无守卫无慢路径。含有位移访问（`|disp| <= 4064`，在 ±4096 内预留 32 B 宽访存余量，非原子且指令数 ≤ 256，加权收益阈值 `X86_GUARDED_MIN_SCORE = 4`）的槽在装入前发射 3 指令零 NZCV 守卫（`ADD W16, Wbase, #4096` + `LSR W16, W16, #13` + `CBZ W16, slow_pc`）；仅当 `Wbase < 4096` 或 `Wbase >= 0xffff_f000` 时才跳至产物尾部无影子慢路径体的对应 `pc` 按 32 位精确回绕执行，常规用户态指针全部命中单指令 `LDAPUR`/`STLUR [Xshadow, #simm9]` 热路径。融合标志窗口内部禁止新增受守卫装入，`x87` 缓存段入口守卫前一次性提升段内所需的非共享受守卫影子 |
| 选择与恢复 | 按循环深度加权择优分配（会改写基址或带指令内循环的栈/串/原子指令不用影子）。影子寄存器不是 guest 状态，恢复记录绝不引用它；装入影子的指令归属原指令开头的恢复点，中途被打断直接整条指令重做 |
| 发射后校验与降级 | 机器码发射完后，从全部原生入口重跑一次必达分析，逐点核对所有影子读点以及冷路径 Helper 破坏集（要求保留 `x29`/`x30` 与未改写的 guest GPR）。如果 x64/x86 共享槽没通过校验，先降级成只保留 `x29`/`x30` 重发；仍不满足就彻底关闭基址影子重发 |

## 系统指令

客体程序里的 A64 系统指令不能直接裸跑，哪些原样放行、哪些转译处理、哪些直接拒绝，由以下显式白名单控制：

| 指令 | 处理 |
|---|---|
| HINT 空间（`NOP`、`YIELD`、`WFE`/`WFI`、`SEV`、PAuth `*SP`/`1716`、`BTI`、`CSDB` 等） | 统一按 guest `NOP` 处理；Sentry 不向 guest 提供 PAuth、BTI 或 GCS，防止宿主密钥改写 `LR` |
| `DC CVAU`/`CVAC`/`CIVAC`/`ZVA` | Direct 路径用 `B + guest 地址` 执行真实缓存维护指令；16 KiB Soft-MMU 路径先查平坦 PTE 翻译到 `alias_va` 再执行，见[双宿主页虚拟化](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复) |
| `IC IVAU` | 执行真实指令，并把逻辑 `guest_ea` 行地址暂存到 `Frame`；暂存槽写满时回 Rust 交付并重试，见[源码一致性](cache-and-coherence.md#源码一致性) |
| `ISB` / `DMB` | 原样执行 |
| `DSB` | 原样执行；如果 `Frame` 里有尚未交付的 `IC` 行，则回 Rust 合并交付 |
| `IC IALLU`/`IALLUIS`、`HLT` | EL0 用户态不可用或未定义，直接交付 `SIGILL`（ISA 切换不靠特殊指令编码） |
| `CNTFRQ_EL0`、`CNTVCT_EL0` 读取 | 原样执行，与 Sentry vDSO 共用同一个宿主计数器域 |
| `CTR_EL0` 读取 | 原样执行并清除 `DIC` 位（bit 29），强制 guest 修改代码后必须发 `IC` 声明 |
| `DCZID_EL0` 读取 | 原样执行，保留宿主 `DC ZVA` 的清零块大小 |
| `MRS`/`MSR` `NZCV`、`FPCR`、`FPSR` | 原样执行，只重命名 `Rt`；三者在整个原生调用期间始终存放真实 guest 值 |
| `BRK` | 保留真实硬件陷阱，通过精确恢复交付给 guest |
| `DIT` 三种访问 | 仅在目标声明支持 `DIT`（数据无关计时模式）时开放 |

白名单之外的系统寄存器访问一律不开放。初始化构造阶段（冷路径）会校验宿主 cache 行和 `DC ZVA` 清零块都不超过页大小，因此页对齐的地址平移天然保持行和块边界不变。

## 控制流与代码区域

为了尽量减少回到 Rust 运行时的开销，编译器不会一次只翻一个基本块，而是从冷入口沿着可达跳转收集一片相连代码，编译成单个 `Artifact` 一起发布：

| 机制 | 设计契约 |
|---|---|
| 区域与调用并入 | A64 入口沿已取得的来源字节收集直接跳转、条件分支与顺序后继，合成单个 `Artifact`（区域跨度上限 16 KiB，不递归扫描任意调用目标）。当 `BL` 的目标恰好已在当前区域内时，直接写入完整 `LR` 并跳过去，同时把返回点并入区域；区域内的 `RET` 会和已知返回点做 64 位比较（多个返回点用按 PC 位拆分的比较树），未命中则从 Return 出口离场。跳往区域外的条件分支统一沉到产物尾部冷区（`far_exits`），让顺序执行（fall-through）热路径保持紧凑连续 |
| 对齐与边界 | 产物起点按 64 B 对齐发布；区域内的向后跳转目标（循环头）只要填充不超过 16 B 就对齐到 32 B（填充的 `NOP` 归属循环头恢复点）。A64 不维护私有返回栈；`SVC` 形成出口，`IC` 暂存失效行，`DSB` 在有待交付行时退出，`ISB` 原样执行且不打断扫描 |
| 跨产物衔接与硬件 RSB | 离开区域的 Jump、Call、Return 与顺序接续，都通过原地 4 B 常数出口槽（`B` 或 x86/x64 `CALL` 的 `BL`）或内联查询每 ISA 独立跳转表直接连到下一个已准入产物，不回 Rust，见[原生分派](cache-and-coherence.md#原生分派跳转表与发布同步)。x86/x64 的直接与间接 `CALL`（不含 `call $+5` PIC 惯用法）配对每线程 32 项返回地址栈与 ARM64 `BL`/`BLR` + `RET` 硬件 RSB，返回垫经受跟踪的 `B` 槽跳往 `next_pc`；只有可衔接的 `Isa::X64` 产物会在末尾附带一段共享的 3 指令 `INTERWORK_NATIVE_CHECK` 出口桩（查 `Frame.native_code_bitmap`），桩里不写死运行期位图地址，以保证 L2 `SHC3` 持久缓存位置无关 |

### 独占访问

ARM64 的 LL/SC 独占访问（`LDXR`/`LDXP` 配对 `STXR`/`STXP`）要求中间不能夹杂无关内存访问，否则硬件独占监视器会被冲掉导致活锁。因此含 `LDXR`/`LDXP` 的区域会做整区寄存器使用分析，把用到的保留寄存器和 TLS 全放进空闲普通 GPR 或 Q lane，确保 `LDXR`/`LDXP` 与 `STXR`/`STXP` 之间既不访问 `Frame` 也不退回 Rust，成败完全由硬件独占监视器决定。16 KiB 宿主下独占区遇到混合子页故障时，会触发整区去优化（走 `PreResolved` 预解载体或 `AtomicSync` 排他回退），详见[Layer 3: DBT Soft-MMU 与故障恢复](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复)。跨 `BR`/`BL`/`RET` 冷边界保持硬件独占监视器进展目前不支持。

## Target 与 CPU 特性

`A64Features` 以紧凑的 `u16` 位图显式声明 8 项原生与客体特性：`DIT`、`LSE`、`AES`、`PMULL`、`CRC`、`LRCPC`（`AT_HWCAP` `HWCAP_LRCPC`）、`LRCPC2`（`HWCAP_ILRCPC`）与 `LRCPC3`（`AT_HWCAP2` `HWCAP2_LRCPC3`），同时 `Target` 显式携带 x86/x64 地址宽度、浮点模式、`x64_tso` 与 `x64_cpu_features`。如果 guest 要求某项特性而原生目标不满足，构造阶段会直接失败；发布代码前还会通过 `Target::validate_host()` 核对 `getauxval(AT_HWCAP)` / `AT_HWCAP2`，不满足就返回 `Unsupported` 且不消耗代码区空间。未向 guest 开放的特性指令一律交付精确 `SIGILL`。
