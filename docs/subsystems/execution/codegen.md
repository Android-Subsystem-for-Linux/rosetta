# 代码生成：寄存器、访存与控制流

[文档目录](../../README.md) · [shim 概览](overview.md) · [x86 / x64 前端](x64-frontend.md) · [精确恢复](recovery.md) · [双宿主页虚拟化](subpage-virtualization.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/src/backend/` · `runtime/executor/rust/src/ir/` · `runtime/executor/rust/src/target.rs`

`shim` 的 A64 与 x86 / x64 前端共用一个 A64 后端。本页说明 Direct 路径生成代码的核心结构：寄存器与地址窗口布局、基址影子、访存编码、A64 系统指令、控制流区域及目标 CPU 特性。16 KiB 宿主混合子页的 Soft-MMU 发射、Fast/Slow 分流与 A64 块级 `SP` 缓存见[Layer 3: DBT Soft-MMU 与故障恢复](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复)；x86/x64 指令语义见 [x86 / x64 前端](x64-frontend.md)；故障与中断现场重建见[精确恢复](recovery.md)。

| 虚拟化目标 | Direct 路径做法 |
|---|---|
| guest 地址 | 直接加窗口基址 `x27` 访存，不做逐访存范围检查（两端 4 GiB `PROT_NONE` 保护带拦截越界）；16 KiB 混合子页热点指令去优化走 [Soft-MMU](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复) |
| `TPIDR_EL0` / guest TLS | 读写 `Frame` 中的线程私有槽，热产物中驻留在空闲 GPR |
| A64 `SVC` | 离开生成码，交由 Sentry 处理 Linux 系统调用 |
| x64 `SYSCALL` | 命中 `/dev/xta64` 白名单时走亲和门铃直通 Sentry 并原地续跑，其余交回调用方（`EXECUTION_ENTER_PACKED` 显式禁用直通），详见 [interwork 互调层](x64-compat.md#devxta64-执行接口) |

## 地址窗口与寄存器模型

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

`Frame` 保存 guest 现场快照，`GPR` 是通用寄存器，`PC` 是指令地址，`TLS` 是线程局部存储，`NZCV` 保存 A64 标志，`Q` 寄存器保存向量；更多缩写见[术语表](../../guide/glossary.md)。

## 寄存器契约

下表并列给出 A64 与 x64 / x86 的原生寄存器分工。32 位 `Isa::X86` 将 `EAX..EDI` 映射到 `x0..x7`（`ESP` 对应 `w4`），32 位写入清零高 32 位，不使用 `R8–R15` 与 `XMM8–XMM15`。

| 寄存器 | A64 | x64 / x86 |
|---|---|---|
| `x0–x7` | 同号 guest GPR，常驻硬件 | `RAX/RCX/RDX/RBX/RSP/RBP/RSI/RDI`（`x4` 为 `RSP`）；x86 对应 `EAX..EDI`（`w4` 为 `ESP`），高位清零 |
| `x8–x15` | 同号 guest GPR，常驻硬件 | x64 对应 `R8–R15`；x86 不使用 |
| `x16`、`x17` | 后端临时寄存器；guest `x16`/`x17` 存于 `Frame` | 后端临时寄存器 |
| `x18` | Android 平台寄存器（ShadowCallStack），保持宿主值；guest `x18` 存于 `Frame` | 保持宿主值（Android 平台或 ARM64EC TEB） |
| `x19–x22` | 同号 guest GPR，常驻硬件 | 驻留 4 字延迟标志记录，见[x64 的延迟标志](recovery.md#x64-的延迟标志) |
| `x23–x26` | 同号 guest GPR，常驻硬件 | 后端暂存；`x25`/`x26` 按需复用为 x64 共享[基址影子](#基址影子) |
| `x27` | 地址窗口基址 `B`（32 B 对齐）：guest 地址 `G` 映射为 `B + G` | 地址窗口基址 `B`（同 A64） |
| `x28` | 当前 `Frame` 指针 | 当前 `Frame` 指针 |
| `x29`、`x30` | 同号 guest GPR，常驻硬件 | 专用 x64 [基址影子](#基址影子)载体，非 guest 寄存器 |
| `SP` | `B + guest SP`，整个原生调用期间有效 | 宿主栈 |
| `Q0–Q31`、`NZCV`、`FPCR`/`FPSR` | guest 值常驻硬件 | `V0–V15` 驻留 `XMM0–15`（x86 仅 `XMM0–7`），`YMM` 高 128 位存 `Frame.q16–31`；`FPCR` 与 `MXCSR` 同步 |

### 保留寄存器与栈

A64 guest 的 `x16`/`x17`/`x18`/`x27`/`x28` 与运行时用途冲突，称为保留寄存器。编译器按整份产物的使用次数分配承载方式：

| 场景 | 保存位置与精确恢复规则 |
|---|---|
| 至少使用 3 次且存在空闲普通 GPR | 用空闲 GPR 承载；入口保存原 guest 值，出口写回保留值并恢复原值 |
| 使用较少或无空闲 GPR | 按需读写 `Frame`，或临时借用本指令未触及寄存器并在指令前恢复 |
| 四指令 A64 PLT 入口（`adrp x16; ldr x17; add x16; br x17`） | 整体发射且不计入保留寄存器使用次数：可折叠 GOT 按[折叠的 guest 数据](cache-and-coherence.md#折叠的-guest-数据)降为 4 B 常数出口槽 `B`；未折叠则装入 `P + o` 后 `LDR X17, [X27, X16]` 原位查表。`x16` 中间值 `P` 记于恢复布局，四条指令边界均可精确恢复 |
| 中断或故障 | 恢复记录标明每条原生指令处的实际存放位置，不把临时值误认作 guest 值 |

A64 硬件 `SP` 保存 `B + guest SP`。以 `SP` 为基址的访存保留原编码、写回和硬件对齐检查，真实对齐故障换算回 guest 地址；`ADD/SUB SP, SP, #imm` 原样执行，仅将 `SP` 当作普通数值读写时才加减 `B`。运行时据此强制三条约束：
1. 执行线程登记独立信号栈（≥128 KiB，两端保护页），六个托管信号（`SEGV`、`BUS`、`ILL`、`FPE`、`TRAP`、`CHLD`）始终带 `SA_ONSTACK` 安装。
2. 出口查表与入退场汇编绝不触碰 `SP` 下方内存：查表仅用 `x16`/`x17`，入口与控制块经 `Frame.tables` 和 `Frame.control` 访问。
3. 受控执行线程创建时屏蔽未托管的异步信号。

## 访存

Direct 路径（4 KiB 宿主与 16 KiB `Uniform` 页）不做逐访存范围检查：有效地址加 `B` 后直接访存，越出窗口由两端 4 GiB 保护带或宿主映射报告 `SIGSEGV`。运行期非 canonical 数据地址在 Direct 路径产生带故障地址的 `SIGSEGV`，而非 Linux 对 `#GP`/`#SS` 报告的 `SI_KERNEL`。16 KiB 混合子页去优化块的 Soft-MMU 翻译、跨 4 KiB 跳板、块首 Fast/Slow 分流与 A64 块级 `SP` 缓存统一见[Layer 3: DBT Soft-MMU 与故障恢复](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复)。

| 访存形态 | Direct 路径生成代码 |
|---|---|
| 普通 GPR 基址 + 立即数/寄存器偏移 | 首次 `ADD X16, X27, Xn` 后保留原寻址编码；A64 直线段内基址与 `x16` 未改写时后续标量、成对、`[base, idx]` 与 SIMD 访存复用 `x16`；热循环与 x64 另可启用[基址影子](#基址影子) |
| A64 驻留保留寄存器访存 | 驻留于空闲 GPR 的保留寄存器直接作源/目的，仅合成地址自覆盖时经 `x17` 中转 |
| 前/后索引写回（普通 GPR 基址） | 先 `ADD/SUB Xn, Xn, #imm` 推进基址，再经 `x16` 中原映射地址访存；故障或中断时从 `x16` 恢复原基址 |
| `SP` 基址 | 原编码直接以硬件 `SP` 为基址，写回即提交 |
| 成对与 SIMD structure/lane | `LDP`/`STP`、`LDPSW` 与 `LD1–LD4`/`ST1–ST4`/`LDnR` 保留单条原生指令及其原子性条件，仅替换基址与索引寄存器 |
| LSE 原子九族 | 地址平移后发射单条原生原子指令（`CAS`、`SWP`、`LDADD` 等）；要求宿主 LSE，无软件展开 |
| `LDXR`/`STXR`、`LDAR`/`STLR` | 发射原生指令；含独占 load 的区域整体留在单一 Artifact，见[独占访问](#独占访问) |
| x86 / x64 访存 | 普通访存不插屏障，内存序见 [x64 内存序](x64-frontend.md#x64-内存序strongmem0)；当 load 目的非实际原生地址寄存器时先读暂存再提交 |

### x64 寻址编码与目的寄存器保护

| 类别 | 后端发射与故障恢复规则 |
|---|---|
| 常数与复杂有效地址 | 64 位编译期常数地址先验 canonical（非法直接发射 `#GP`），装入 `x16` 后以 `[x27, x16]` 访存；guest PC 派生值随产物重定位。24 位以内位移最多用 2 条 `ADD/SUB` 立即数；复杂基址/索引/位移先在 `x16` 合成 guest 地址再加窗口基址（如 `movupd xmm7, [r15+8*r9-0x10]` 生成 `ADD X16, X15, X9, LSL #3` + `SUB X16, X16, #0x10` + `LDR Q7, [X27, X16]`） |
| 32 位地址、段基址与向量 | 32 位地址用 `UXTW` 同步截断并将窗口加法并入末步；不检对齐的 ≤128 位 SSE/VEX.128 访存共用最短编码与[基址影子](#基址影子)；对齐检查、256 位分半与 MMX 访存先在 `x16` 合成地址 |
| 动态控制目标 canonical 检查 | 64 位 `CALL`/`RET`/`JMP` 的动态目标用 `SBFX`/`EOR` 做单地址符号扩展检查（内核半区亦属 canonical） |
| 全宽 load 直写目的 | 32/64 位 `MOV`/`MOVZX`/`MOVSX`、64 位 `POP` 与非 VEX 整寄存器 SSE load 直写目的（按 Armv8-A 手册，同步 Data Abort 允许非地址输入目的为 `UNKNOWN`，缺页重做完整覆盖，仅交付 guest 故障时可能异于旧值，与原版 Box64 一致） |
| 目的兼作地址输入 | 8/16 位、高字节 load 及一般“目的同时是地址输入”的 load 先读入 `x17` 再提交。`LDR x0, [x27, x0]` 由架构保证故障不变，直接发射；目的即基址且 `Rn` 指向 `B + 基址`（`x16` 或基址影子）时直接发射（如 `mov rax, [rax+0x18]` → `LDR X0, [Xn, #0x18]`），故障恢复将 `RAX` 绑定为 `Rn - B`，链表遍历零额外复制 |

### 基址影子

基址影子把 `B + 基址` 缓存在原生载体寄存器中，使 `[基址 + 位移]` 与成对访存各省为 1 条指令，`[基址 + 索引 + 位移]` 省为 2 条。仅适用于 `Isa::A64` 与 64 位 `Isa::X64`（`AddressWidth::Bits64` 且无段覆盖）；32 位 `Isa::X86` 与 Soft-MMU 路径不使用基址影子。

| 维度 | 做法与不变量 |
|---|---|
| 载体分配 | **x64（至多 4 槽）**：前 2 槽固定占专用寄存器 `x29`/`x30`；满额且存在高收益基址时，后 2 槽按需复用共享暂存 `x25`/`x26` 并独立跟踪破坏位图（`CLOBBER_X25`/`CLOBBER_X26`）。**A64（至多 2 槽）**：非独占区域从保留寄存器分配后的剩余空闲 GPR 借用，随 `Aliases` 在入口/出口保存恢复，循环加权阈值 `A64_MIN_SCORE = 8` |
| 装入与循环不变量提升 | 在 IR 上做前向必达分析：对单顺落入口自然循环（`natural_loops`），循环不变量基址经 `shadow_hoist` 在循环头对齐前一次装入，循环体内零重装；其余位置仅在可能过期（入口、调用/原子续点、基址改写、合流或通道破坏）时重装 `ADD Xshadow, X27, Xbase` |
| 选择与恢复 | 按循环深度加权择优分配（改写基址或指令内循环的栈/串/原子形式不用影子）；影子不是 guest 状态，恢复记录不引用它，装入指令归属指令开头恢复点，中断整条重做 |
| 发射后校验与降级 | 从全部原生入口重做必达分析，逐点核对影子读点及冷路径 Helper 破坏集（保留 `x29`/`x30` 与未改写 guest GPR）。x64 共享槽未通过先降级为仅保留 `x29`/`x30` 重发，仍不满足则关闭影子重发 |

## 系统指令

| 指令 | 处理 |
|---|---|
| HINT 空间（`NOP`、`YIELD`、`WFE`/`WFI`、`SEV`、PAuth `*SP`/`1716`、`BTI`、`CSDB` 等） | 按 guest `NOP` 处理；Sentry 不向 guest 提供 PAuth、BTI 或 GCS，避免宿主密钥改写 `LR` |
| `DC CVAU`/`CVAC`/`CIVAC`/`ZVA` | Direct 路径以 `B + guest 地址` 执行真实指令；16 KiB Soft-MMU 路径经平坦 PTE 翻译至 `alias_va` 后执行，见[双宿主页虚拟化](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复) |
| `IC IVAU` | 执行真实指令并将逻辑 `guest_ea` 行地址暂存到 `Frame`；暂存满时回 Rust 交付并重试，见[源码一致性](cache-and-coherence.md#源码一致性) |
| `ISB` / `DMB` | 原样执行 |
| `DSB` | 原样执行；若 `Frame` 有暂存 `IC` 行则回 Rust 合并交付 |
| `IC IALLU`/`IALLUIS`、`HLT` | EL0 不可用/未定义，交付 `SIGILL`（ISA 切换不依赖指令编码） |
| `CNTFRQ_EL0`、`CNTVCT_EL0` 读取 | 原样执行，与 Sentry vDSO 共用同一宿主计数域 |
| `CTR_EL0` 读取 | 原样执行并清除 `DIC`（bit 29），确保代码修改经 `IC` 声明 |
| `DCZID_EL0` 读取 | 原样执行，保留宿主 `DC ZVA` 清零块几何 |
| `MRS`/`MSR` `NZCV`、`FPCR`、`FPSR` | 原样执行，仅重命名 `Rt`；三者在整个原生调用期间即 guest 值 |
| `BRK` | 真实陷阱，经精确恢复交付 |
| `DIT` 三种访问 | 目标声明 `DIT` 时支持 |

其余系统寄存器访问均不开放。冷构造时核对宿主 cache 行与清零块不超过页大小，页对齐平移因此保持行与块边界。

## 控制流与代码区域

| 机制 | 设计契约 |
|---|---|
| 区域与调用并入 | A64 入口沿已取得来源收集直接跳转、条件分支与顺序后继组成单一 Artifact（区域跨度上限 16 KiB，不递归扫描任意调用目标）。`BL` 目标已在区域内时写入完整 `LR` 直接跳转并将返回点并入区域；区域内 `RET` 与已知返回点做 64 位比较（多返回点用按 PC 位划分的比较树），未命中沿 Return 出口离场。区域外条件跳转统一下沉至尾部冷区（`far_exits`）保持顺落热路径连续 |
| 对齐与边界 | 产物起点按 64 B 发布；区域内向后跳转目标（循环头）在填充 ≤16 B 时对齐到 32 B（填充 `NOP` 归属循环头恢复点）。不维护私有返回栈；`SVC` 形成出口，`IC` 暂存失效行，`DSB` 有待交付行时退出，`ISB` 原样执行且不中断扫描 |
| 跨产物衔接与原生位图桩 | 区外 Jump/Call/Return 与顺序接续通过 4 B 常数出口槽 `B` 或内联查询每 ISA 独立跳转表衔接已准入产物，不回 Rust，见[原生分派](cache-and-coherence.md#原生分派跳转表与发布同步)。仅可衔接的 `Isa::X64` 产物在末尾额外附带共享 3 指令 `INTERWORK_NATIVE_CHECK` 出口桩（查 `Frame.native_code_bitmap`），不编码运行期位图地址以保持 L2 `SHC3` 位置无关 |

### 独占访问

含 `LDXR`/`LDXP` 的区域按整区寄存器使用分析，将保留寄存器与实际用到的 TLS 放进空闲普通 GPR 或 Q lane，使 `LDXR`/`LDXP` 与 `STXR`/`STXP` 之间不访问 `Frame`、不回 Rust，成败完全由硬件独占监视器决定。16 KiB 宿主下独占区遇混合子页故障触发整区去优化（`PreResolved` 预解载体与 `AtomicSync` 回退）见[Layer 3: DBT Soft-MMU 与故障恢复](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复)。跨 `BR`/`BL`/`RET` 冷边界保持硬件独占监视器进展不受支持。

## Target 与 CPU 特性

`A64Features` 显式声明 `DIT`、`LSE`、`AES`、`PMULL` 与 `CRC`。若 guest 要求某特性而原生目标不满足，构造直接失败；发布前再用 `getauxval(AT_HWCAP)` 核对实际宿主，不满足则返回 `Unsupported` 且不消耗代码区。未向 guest 开放的特性指令交付精确 `SIGILL`。
