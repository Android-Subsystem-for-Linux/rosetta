# x86 / x86_64 兼容层（`/dev/xta64`、`interwork` 与 Linux Box64 / Box32）

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [Wine ARM64EC / WoW64](wine-compat.md) · [x86 / x64 前端](x64-frontend.md) · [Box64 与 Wine 验证](../../testing/conformance.md#box64-官方测试集与-wine-验证) · [术语表](../../guide/glossary.md)

> 对应代码：`guest/xta64/linux/` · `contracts/abi/rust/shim/` · `runtime/executor/rust/src/runtime/files/execution.rs` · `runtime/executor/rust/src/runtime/asm/` · `runtime/sentry/go/pkg/sentry/extensions/xta64/`

`xta64` 的意思是 **X86 / X64 to A64**（其中的 `64` 指目标架构 A64）。为了让 Linux x86/x64 程序和 Windows Wine 程序复用同一套翻译内核、避免重复造轮子，兼容层按上下两层拆分：
1. **平台中立的执行接口 `/dev/xta64` 与纯汇编互调层 `interwork`**：同时服务于 Linux ELF 与原生 ARM64 Wine（Wine 侧详见 [Wine 兼容层](wine-compat.md)）；
2. **Linux x86 / x64 ELF 兼容层（`guest/xta64/linux/`，基于 Box64/Box32）**：负责 ELF 装载、执行循环、库包装与 `bridge` 直接调用。

全部 x86/x64 指令都由单一 `shim` 执行引擎单层翻译执行；原版 Box64 仅作只读测试基线，绝不作为执行回退。

---

## `/dev/xta64` 执行接口

可以把 `/dev/xta64` 理解成一张只在初始化时用一次的“门票设备”：任何 A64 用户态程序只需调用一次 `open`、`ioctl` 和 `mmap`，就能把一张 16 KiB 只读执行映像（`EXECUTION_IMAGE_SIZE = 16384`，同时兼容 4 KiB 与 16 KiB 宿主页）映射到自己地址空间里。准备完成后，后续所有的 ISA 切换与返回都是普通的原生函数跳转，不再经过 Sentry 或 Binder。该映像通过现有的[Executor 通道与映射文件](../ipc/executor-channel.md)以 `DESCRIPTOR_KIND_EXECUTION_IMAGE` 类型交付给 `executor`。

```mermaid
sequenceDiagram
    participant P as A64 调用方 - Linux xta64 / Wine DLL
    participant D as Sentry /dev/xta64
    participant E as executor shim
    P->>D: open + SHIM_PREPARE_EXECUTION
    D-->>P: 16 KiB 只读执行映像 FD
    P->>D: mmap PROT_READ | PROT_EXEC
    D->>E: IExecutor.filesUpdated + mmap 交付执行映像
    loop 运行
        P->>E: 调用固定偏移入口（ENTER / ENTER_PACKED / CALL）
        E->>E: 执行 x86 或 x64 产物并跨块衔接
        E-->>P: 返回 ExecutionEvent 并写回公开状态
    end
```

### 执行映像固定入口与调用方矩阵

`SHIM_PREPARE_EXECUTION` 返回带 `O_CLOEXEC` 标志的 16 KiB 只读映像 FD（未知命令返回 `ENOTTY`，非法配置或未知标志位返回 `EINVAL`）。映射时只允许 `PROT_READ | PROT_EXEC`；同一个地址空间只能有一组配置（冲突返回 `EINVAL`），`fork` 时子进程自动继承，`exec` 后允许重设。注意入口身份绑定在特殊映射上——把映像字节拷贝到普通内存去执行只会触发 `UDF`（`SIGILL`）；映像偏移 `+4096`（`EXECUTION_CONFIG`）存放创建时提交的 `ExecutionConfig`。

`ExecutionBinding::at` 按 `native_code_bitmap` 与 `isa` 对 7 个固定偏移入口实施严格二元分区，未绑定的偏移执行即触发 `UDF`（`SIGILL`）：
- **`native_code_bitmap != 0`（如 Wine ARM64EC）**：仅绑定 `+0`（`EXECUTION_ENTER`）与 `+24`（`EXECUTION_ENTER_PACKED`），禁止绑定 bridge、直通 syscall 与反向回调入口；
- **`native_code_bitmap == 0`（如 Linux Box64/Box32 与 Wine WoW64）**：永不绑定 `+24`（`EXECUTION_ENTER_PACKED`）；仅当 `isa` 包含 `EXECUTION_ISA_X64` 时绑定 `+4..+20`，纯 32 位 `EXECUTION_ISA_X86` 仅绑定 `+0`。

| 偏移 | 符号 | ISA | 主要调用方 | 用途 |
|---|---|---|---|---|
| `+0` | `EXECUTION_ENTER` | A64 | Linux Box64/Box32 · Wine WoW64 | 常规入场 `ExecutionEvent enter(const ExecutionStateView*)`，根据 `view.flags` 切入 x64 或 x86 |
| `+4` | `EXECUTION_RETURN` | A64 | Linux Box64 | `bridge` 直接调用的 A64 目标函数返回点 |
| `+8` | `EXECUTION_SYSCALL_RESTART` | A64 | Linux Box64 | 直通 x64 `SYSCALL` 遇到 `SA_RESTART` 时的重启点 |
| `+12` | `EXECUTION_SYSCALL_RESUME` | A64 | Linux Box64 | 直通 x64 `SYSCALL` 阻塞迁移或 Checkpoint 恢复点 |
| `+16` | `EXECUTION_CALL` | A64 | Linux Box64 | 反向回调快入场 `ExecutionEvent call(u64 target_pc, const ExecutionStateView*)` |
| `+20` | `EXECUTION_CALLBACK_RETURN` | x64 | Linux Box64 | x64 反向回调的哨兵返回点，命中时返回 `ExecutionExit::Returned` |
| `+24` | `EXECUTION_ENTER_PACKED` | A64 | Wine ARM64EC | 寄存器直通 x64 快入场（`x0..x15`/`q0..q15` 原地传 x64 寄存器，`x20=pc`、`x21=rflags`、`x22=view`） |

### `ExecutionConfig`、`ExecutionStateView` 与 `ExecutionExit`

调用方与 `shim` 之间通过三个结构交互：建映像时一次性传入的不可变配置 `ExecutionConfig`、每次入场传递的现场指针视图 `ExecutionStateView`，以及离场时返回的事件码 `ExecutionExit`。

**`ExecutionConfig`（1064 B，零值即最优默认，映像建立后不可变）**：

| 字段 | 契约 |
|---|---|
| `isa` | 位掩码：`EXECUTION_ISA_X64`、`EXECUTION_ISA_X86` 或二者组合（同一映像可按次切换 32/64 位） |
| `flags` | 保留为 `0`，非零未知位报 `EINVAL` |
| `nan_mode` / `round_mode` | `nan_mode`：**`0` 原生（默认）** / `1` 精确；`round_mode`：**`0` 原生（默认）** / `1` 精确 / `2` 仅整数转浮点走原生 |
| `tso_mode` | x64/x86 内存序档位：**`0` `Relaxed`（默认）** / `1` `StoreRelease` / `2` `ScalarTso` / `3` `Full`，对应[分级 TSO](codegen.md#x64-分级-tso-内存序) |
| `cpu_features` | `0` 默认（`EXECUTION_CPU_DEFAULT`，全量 AVX2/FMA）；`1 << 0`（`EXECUTION_CPU_DISABLE_AVX`）禁用全部 AVX/XSAVE 特性门控；`1 << 1`（`EXECUTION_CPU_DISABLE_AVX2`）保留 AVX1/F16C/XSAVE 且仅禁用 AVX2/FMA（`shim` 的 `CPUID` 能力边界见[x86 / x64 前端](x64-frontend.md#系统与-x87fp-状态指令)）；未知位报 `EINVAL` |
| `bridge_cache` | `0`，或按 `EXECUTION_BRIDGE_CACHE_ALIGN = 16 KiB` 对齐并独占所在页的 `ExecutionBridgeCache` 地址（与 `native_code_bitmap` 互斥） |
| `native_code_bitmap` | `0`，或按 4 KiB 页对齐的原生 A64 代码位图地址（每 4 KiB 客体页占 1 bit，仅配合 `EXECUTION_ISA_X64` 使用） |
| `native_code_va_limit` | 排他上界；`0` 表示跟随窗口容量，非零须 4 KiB 对齐且要求 `native_code_bitmap != 0` |
| `syscall_map` | 512 项 `u16`：`0` 表示交回调用方，`a64_nr + 1` 表示直通对应的 A64 系统调用号，与 `native_code_bitmap` 互斥（非零位图时须全 0），由 Sentry `validConfig` 校验 |

**`ExecutionStateView`（40 B，每次调用指向调用方已有存储）**：

| 字段 | 契约 |
|---|---|
| `registers` | 656 B `ExecutionRegisters`：16 个 GPR、`flags`、`pc` 以及 `XMM0–15`/`YMM` 高 128 位 |
| `segments` | 32 B `ExecutionSegments`：`fs`/`gs` 基址以及 6 个 16 位段选择子 `ES..GS` |
| `floating_point` | 160 B `ExecutionFloatingPoint`：`FCW`/`FSW`/`FTW`/`FOP`、`FCS`/`FDS`、`mxcsr`、`ip`/`dp` 与 8 个物理 x87 槽 |
| `flags` | `DISABLE_DIRECT_SYSCALL`、`ZERO_YMM`（YMM 高半部全零）、`ZERO_X87`（`FTW == 0xffff` 且 x87 全零）、`MODE_X86`（以 32 位 `Isa::X86` 运行）、`VOLATILE_YMM`（仅 `EXECUTION_ENTER_PACKED` 且与 `ZERO_YMM` 互斥：入场与正常 `NativeTarget` 退场跳过 256 B YMM 高半部搬运，冷退仍按实时值完整写回） |
| `doorbell` | `0` 或 4 B 对齐的客体 `u32` 协作门铃；入场提交前 Acquire 读到非零就立即返回 `Retry` |

读入现场遇缺页会保留 A64 参数重试，写回现场遇缺页则先把状态暂存起来，等 Sentry 建好映射后再补写。**调用方的 A64 信号处理器运行之前，公开状态必然已经写回。**

**`ExecutionExit` 返回事件**：

| 事件 | 编号 | 语义与 `detail` |
|---|---|---|
| `Retry` | 0 | 缺页、异步信号或 `doorbell` 已触发；拿写回后的状态重新入场即可 |
| `Syscall` | 1 | 已越过 `SYSCALL`，`RCX`/`R11` 已按指令语义更新 |
| `Breakpoint` | 2 | 已越过 `INT3`（`0xCC`） |
| `Interrupt` | 3 | 指向 `INT n`（`n != 3`）；`detail` 低 8 位是向量号，位 8..15 是指令长度 |
| `GeneralProtection` | 4 | `#GP(0)`，指向故障指令（非 canonical 控制目标/常数地址或特权操作） |
| `DivideError` | 5 | `#DE`，指向除法故障指令 |
| `FloatingPoint` | 6 | 未屏蔽的 x87/SSE 浮点异常，`detail` 为 Linux `FPE_*` `si_code` |
| `Unsupported` | 7 | 尚未实现的合法 x86/x64 指令，无解释器回退 |
| `Returned` | 8 | `EXECUTION_CALL` 发起的 x64 回调命中 `EXECUTION_CALLBACK_RETURN`，`detail` 为返回值 `RAX` |
| `SegmentLoad` | 9 | x86/x64 执行 `MOV sreg, r/m16` 或 `POP sreg` 的预提交出口（`pc`/`RSP`/`selectors` 保持指令前现场）；`detail` 编码段号（位 0..7）、指令长度（位 8..15）、新 16 位选择子（位 16..31）与弹栈字节数（位 32..39），调用方校验通过后再提交并刷新段基址 |
| `NativeTarget` | 10 | x64 控制流跳转到了 `native_code_bitmap` 中置位的页，`detail` 为目标 A64 PC |

### 直接调用缓存（`ExecutionBridgeCache`）

Box64 会把许多常见库函数（如 `libc`/`libm`）包装成原生 A64 调用，默认每次调用都要靠 `INT3` 退回 C 包装器，开销不小。`ExecutionBridgeCache` 允许调用方提前把“x64 单字节 `INT3` 地址 → A64 目标函数 → x64 续点（须为 near `RET` `0xC3`）”登记进无锁缓存，让执行引擎直接切去跑 A64 函数：

| 属性 | 契约 |
|---|---|
| 布局与探测 | `EXECUTION_BRIDGE_SLOTS = 4096` 个 32 B `ExecutionBridge` 槽（共 128 KiB），从 `(pc >> 2) & 4095` 开始线性探测最多 `EXECUTION_BRIDGE_PROBES = 8` 项（`pc = 0` 为空槽，`u64::MAX` 为写占槽） |
| 无锁 seqlock | 写者先 CAS 占槽并把 `seq` 增成奇数，写完 `target`/`continuation` 后以 Release 把 `seq` 增成偶数再发布 `pc`；读者 Acquire 匹配 `pc` 与偶数 `seq`，读出目标后执行 `dmb ishld` 再复查 `pc` 与 `seq` |
| 适用签名 | 只登记全寄存器传参（`RDI..R9 → x0..x5`、`XMM0..7 → V0..V7`）且返回值在 `RAX`/`RDX` 或 `XMM0` 的函数；可变参数、栈参数、结构体与 x87 返回值仍走常规 `Breakpoint` |
| 页对齐约束 | 按 `EXECUTION_BRIDGE_CACHE_ALIGN = 16 KiB` 对齐并独占所在页，既防止编译期[折叠缓存槽](cache-and-coherence.md#折叠的-guest-数据)时被无关写入误触发页写保护，又确保在 16 KiB 宿主上始终保持 `Uniform` 直映 |

---

## 统一纯汇编互调层（`interwork`）

如果每次在 A64 和 x86/x64 之间切换、转发高频系统调用或执行反向回调都要先退回 Rust 运行时，切换开销会拖慢整套兼容层。因此，全部跨 ISA 热路径都通过 `Frame.interwork` 首部 10 个 4 字节分支跳板直接跳进纯汇编实现（`runtime/executor/rust/src/runtime/asm/interwork*.S`），做到零 Rust 往返；只有在 `DIT` 模式下才自动切到 `shim_interwork_dit`，退回 Rust 冷路径 `runtime/executor/rust/src/runtime/gate.rs`。16 KiB 宿主下对落在 M2 页中的 `ExecutionStateView`、`stack_record` 与位图的穿透查表见[Layer 2: Executor 子页内存与别名池](subpage-virtualization.md#layer-2-executor-子页内存与别名池)。

| 通道 | 纯汇编热路径行为 | 冷回退（`Gate`）与不变量 |
|---|---|---|
| 常规入场与离场（`enter` / `leave`） | 覆盖 `EXECUTION_ENTER`、未命中 `bridge_cache` 的 `INT3` 与状态型 `SYSCALL`。纯汇编完成首尾页探测与按需停放，用纯整数 `shim_interwork_fpcr_from_mxcsr` 替代串行 `MRS FPCR`，无分支物化 8/16/32/64 位延迟标志后直跳 `LookupCache`；当 `ZERO_YMM`/`ZERO_X87` 置位且脏标记干净时，直接跳过 256 B `YMM` 与 128 B `x87` 搬运 | 遇罕见标志、缺页或暂存 `IC` 非空时无副作用退回 `Gate` |
| 高频 x64 `SYSCALL` 直通 | 因 `EXECUTION_ENTER_PACKED` 入口与 `syscall_map` 在配置期严格互斥，`shim_interwork_syscall` 仅核对三项条件：存在外层 `Frame.execution`、未置位 `DISABLE_DIRECT_SYSCALL`、`syscall_map[RAX] != 0`。全部满足时保持 `Isa::X64`，直接通过 `DOORBELL_RUN_AFFINE_RET` 零往返拿回结果 | 阻塞迁移或 Checkpoint 恢复到 `EXECUTION_SYSCALL_RESUME`；`SA_RESTART` 恢复到 `EXECUTION_SYSCALL_RESTART`（先重载 A64 浮点寄存器防 `D8..D15` 污染，再推进 `PC += 4` 重发） |
| 反向回调直通（`EXECUTION_CALL`） | 纯汇编校验 `FTW == 0xffff` 并压入 `EXECUTION_CALLBACK_RETURN` 哨兵后直跳 x64；`RET` 命中哨兵时写回 `RAX`/`RDX`/`R12..R15`/`XMM0`/`XMM1`/`x87_status`/`mxcsr` 并恢复 A64 现场返回 `Returned` | x87 栈非空时退回 `Gate::leave`；回调途中若遇 `INT3`、状态型 syscall 或缺页，无缝衔接到调用方循环 |
| 寄存器直通、原生位图与门铃（`EXECUTION_ENTER_PACKED`） | 把 x64 的 `RAX..R15` 与 `XMM0..15` 原地放在 `x0..x15`/`q0..q15`，省掉 384 B 内存拷贝；置位 `VOLATILE_YMM` 时入场与正常 `NativeTarget` 退场跳过 256 B YMM 高半部搬运，且 `interwork_packed.S` 始终同步 32 B 浮点头（含 `FCW`/`FSW`/`FTW`/`MXCSR`）、凭 `FTW == 0xffff` 跳过 128 B x87 槽位搬运。x64 出口未命中时经 `INTERWORK_NATIVE_CHECK` 核对 `native_code_va_limit` 并查 `native_code_bitmap`（稀疏缺页由 `source_read_fixup` 视为 `0`），命中置位即零拷贝返回 `NativeTarget` | 入场提交前 Acquire 检查 `doorbell`；任何非 `NativeTarget` 的冷退或异常前，都会把实时寄存器（含 YMM 高半部与 x87）完整写回 `ExecutionStateView` |
| 14 字节快进跳板折叠（`INTERWORK_NATIVE_TRAMPOLINE`） | 对 16 B 对齐入口精确匹配 `mov rax, rsp; mov [rax+0x20], rbx; push rbp; pop rbp; jmp rel32` 且目标规范的 x64 序列，在入口前发射 2 指令 `native_code_bitmap != 0` 守卫与离线查表桩：目标页置位时跳过 4 条序言直达 `NativeTarget(target)`（不改写 `[rsp+0x20]`、`[rsp-8]` 与 `rax`）；未启用位图或目标未置位（含 4 KiB / 16 KiB Uniform 稀疏缺页）时纯汇编直落原序言指令；全部 14 B 保留于 `Source` 段受写监视，且经 `guest_constant` 保持 `SHC3` 跨进程与重定位安全 | 16 KiB 非驻留 M2 位图槽、并发淘汰竞态或 DIT 退回 `ExecutionNativeTrampoline` 由 Rust 经 `AddressSpace::is_native_code` 精确裁决（未置位时单步推进首条指令，不误执行序言也不循环） |

---

## Linux ELF 兼容层（`guest/xta64/linux`，Box64 / Box32）

### 构建、资源版本与装载适配

`guest/xta64/BUILD.bazel` 将 `guest/xta64/linux/` 与 `guest/xta64/wine/` 的产物打包进 `//guest/xta64:payload`，再和固定版本的 A64 glibc 一起经 `//guest:core_erofs` 挂到容器的 `/mnt/asl/opt/` 下（Wine PE DLL 构建与 `pe_audit` 见 [Wine 兼容层](wine-compat.md)）：

| 项目 | 契约 |
|---|---|
| 固定基线 | `@box64_src`（`bazel/overlays/remote_deps.MODULE.bazel`）锁定上游 [v0.4.4](https://github.com/ptitSeb/box64/releases/tag/v0.4.4)（`2f130fab1d6e1a4ee8a71dc60cfdfcc839ad192a`）；`@guest_glibc`（`bazel/toolchains/deb_packages.MODULE.bazel`）锁定 Debian ARM64 `glibc 2.44-2`、`libgcc-s1 16.2.0-3` |
| 打包位置 | `//guest/xta64:payload` → `/mnt/asl/opt/xta64/`（含 `boot`、`etc/box64rc`、`licenses/box64`、来自 `@box64_src` 的 `x64lib/*`（保留 3 条 `libmbed*.so.*` 符号链接）与 `x86lib/*`、`wine/asl.xtajit64.dll`、`wine/asl.xtajit.dll`、`SHA256SUMS`，不携带 Box64 之外的任何第三方运行库）；`@guest_glibc` → `/mnt/asl/opt/glibc/lib/`，见[运行期资产与 rootfs](../kernel/assets-and-rootfs.md) |
| 跨语言生成 | `/dev/xta64` ABI 的唯一定义源位于 [`contracts/abi/rust/shim/src/lib.rs`](../../../contracts/abi/rust/shim/src/lib.rs)（`asl-abi-shim`），C 头文件由 `//tools/xta64-bindings` 派生，Go 常量由 `//tools/abi-codegen` 派生；Box64/Box32 的 C 签名由 `bindgen` 生成，Rust 导出符号由 `cbindgen` 双向核对 |
| 产物审计 | `boot` 经 `guest_elf_audit` 强制校验 `PT_INTERP=/mnt/asl/opt/glibc/lib/ld-linux-aarch64.so.1`、零 `DT_RUNPATH`，且不依赖 `libc++.so*` 或 `libc++abi.so*` |

### 执行循环与 interop 挂钩

容器里运行 x86/x64 Linux 程序时，Sentry 的 `binfmt`（`xta64-x86` / `xta64-x64`）会自动把程序交给 `/mnt/asl/opt/xta64/boot`，而 Box64 唯一的执行循环 `Run(emu)` 由 `guest/xta64/linux/src/run.rs` 接管：

```mermaid
flowchart TB
    A["Run(emu) 入口"] --> B["首次：open /dev/xta64 · ioctl + mmap 执行映像"]
    B --> C["同步段选择子/基址与 x87/MMX/MXCSR"]
    C --> D["按 CS 或 box64_is32bits 置位 MODE_X86 并调用 enter"]
    D --> E["导出段状态与 x87/MMX/MXCSR"]
    E --> F{"ExecutionEvent"}
    F -->|"Syscall / INT 0x80"| G["EmuX64Syscall / EmuX86Syscall"]
    F -->|"Breakpoint"| H["EmuInt3 → x64Int3 / x86Int3"]
    F -->|"SegmentLoad"| S["GetSegmentBaseEmu 刷新 TLS 基址"]
    F -->|"异常 / 未实现"| I["EmitSignal / UnimpOpcode"]
    G --> C
    H --> C
    S --> C
    I --> C
```

- **首次初始化、环境开关与状态映射**：启动时以 `EXECUTION_ISA_X64 | EXECUTION_ISA_X86` 提交 `ExecutionConfig`——将 Box64 浮点选项（`BOX64_DYNAREC_FASTNAN`/`FASTROUND`）、`BOX64_DYNAREC_STRONGMEM`（默认 `0 = Relaxed`，上游 `0..4` 钳位至 `0..3` → `tso_mode`）、`BOX64_AVX`（`0` → `EXECUTION_CPU_DISABLE_AVX`，`1` → `EXECUTION_CPU_DISABLE_AVX2`，`2` → `EXECUTION_CPU_DEFAULT`）、`bridge_cache` 与 77 项 64 位直通系统调用表（定义在 `guest/xta64/linux/src/syscalls.rs`，在日志或 Wine 模式下置空）交由 `/dev/xta64` 固定到地址空间。寄存器视图直接指向 `x64emu_t.regs`（编译期用 `offset_of!` 校验偏移），x87/MMX/MXCSR 按纯整数就近偶数舍入导入和导出。
- **32/64 位按次切换与信号返回拦截**：每轮执行前根据 `CS == 0x23` 或 `box64_is32bits` 同步 `EXECUTION_VIEW_MODE_X86`、`running32bits`、段状态与 `emu->sud_enabled`。32 位模式下关闭 64 位直通 syscall，统一通过 `x86Int3` 与 `EmuX86Syscall` 走 `wrapper32`。当处于信号处理器回调上下文（`(*emu).flags.quitonlongjmp() == 2`，即 `RunFunctionHandler` / `RunFunctionHandler32`）且客体执行 `sa_restorer` 的 `SYS_rt_sigreturn`（x64 `RAX == 15`）或 `INT 0x80` `SYS_sigreturn`/`SYS_rt_sigreturn`（x86 `EAX == 119 | 173`）时，`run.rs` 直接置 `emu->quit = 1` 交还 Box64 恢复 `xmm`/`ymm` 后再由宿主内核完成信号返回。
- **零侵入 interop 包装与运行库兜底**：通过 `guest/xta64/linux/interop/` 里的 6 个强制包含改名头（`core.h`、`signals.h`、`bridge.h`、`sysinfo.h`、`dynarec.h`、`wrappedlibc.h`）对接只读的 `@box64_src`（仅带最小上游 ABI/UAF 补丁，见 [`guest/xta64/AGENTS.md`](../../../guest/xta64/AGENTS.md)）。其中 `core.h` 在 `LoadEnvVariables` 后若 `!is_avx_overridden` 则默认置 `box64env.avx = 2`（仍允许 `box64rc` 按应用覆写），并在 `LoadLDPath` 之后、`LoadAndCheckElfHeader` / `LoadNeededLibs` 之前将 `/mnt/asl/opt/xta64/{x64lib,x86lib}` 追加到 `my_context->box64_ld_lib` 末尾，严格保持 **`LD_LIBRARY_PATH` > `BOX64_LD_LIBRARY_PATH` > 容器自有库目录 > `/mnt/asl/opt/xta64/{x64lib,x86lib}`** 兜底优先级（绝不经 binfmt `EnvAdd` 覆写）；`wrappedlibc.h` 配合 `-Wl,--wrap=CreateCPUInfoFile` 由 `cpuinfo.rs` 接管 `/proc/cpuinfo` 合成，保证 `flags`/`cpuid level`/`address sizes` 与 `shim` `CPUID` 严格 1:1 一致（不再广告未实现的 `adx`/`vaes`/`randr`，并按宿主 `HWCAP` 与 `BOX64_AVX=0|1|2` 动态门控）。`signals.h`（同时包装 `signals.c` 与 `signal32.c`）在导入到导出的窗口期内先幂等导出段与浮点状态；`FreeBridge` 卸载库前只清理对应地址区间的缓存槽；`DynaCall`（`guest/xta64/linux/src/callback.rs`）对 64 位常规回调直接走 `EXECUTION_CALL`，32 位与特殊情形委托给 `xta64_dyna_call`。

### bridge 直接调用

当 `xta64` 在 `INT3` 慢路径第一次遇到 `isSimpleWrapper(w) != 0` 且日志关闭的简单包装桥（bridge）时，就把它登记到 `bridge_cache`。此后 x64 代码再次执行到这枚单字节 `INT3` 时，会直接绕过 Box64 wrapper，经 `interwork.S` 中的 `shim_bridge` 原生调用 A64 目标函数并返回：

```mermaid
sequenceDiagram
    participant X as x64 生成码
    participant C as shim_bridge 调用
    participant F as A64 目标生成码
    participant R as shim_bridge 返回
    X->>C: CALL bridge，INT3 经 Frame.interwork 进入
    C->>C: 查缓存或在已折叠时直跳 INTERWORK_BRIDGE_DIRECT，A64 栈存 560 B 记录
    C->>F: 映射参数、LR 指向 EXECUTION_RETURN、取预载出口槽或查 A64 LookupCache
    F->>R: RET 至映像返回点，进入 INTERWORK_BRIDGE_RETURN
    R->>R: 恢复 x64 现场，x0/x1 写回 RAX/RDX
    R->>X: 弹出 x64 栈顶返回地址并跳回调用方
```

- **栈记录与热头部**：调用前在调用方 A64 `SP` 下方保存 560 B `ExecutionBridgeRecord`（存 SysV callee-saved GPR、RFLAGS、FPCR、FS/GS），`x19–x22` 里的 x64 延迟标志自然保持不动；外层 `Frame.execution` 只在需要交回 Sentry 或发生嵌套回调前才停放。未停放的返回热路径把首探测范围收窄到 96 B 热头部，配合 `EXECUTION_RETURN` 直跳与 16 项 L1D 返回缓存绕开 256 KiB `LookupCache`（跳转表准入、返回缓存失效与 PLT 穿透折叠见[缓存与代码一致性](cache-and-coherence.md#折叠的-guest-数据)）；本线程检查 `slot.pending` 使用普通 `LDR`。
- **浮点与跨 ISA 出口槽**：`bridge_direct` 直接用 `Frame.mxcsr` 做纯整数换算得到 FPCR，`bridge_return` 未停放热路径直接比对 `Frame.execution.resume.fpcr`，免去了昂贵的串行 `MRS FPCR`。已折叠的 `INT3` 与穿透折叠的 `JMP [got]` 都会附带跨 ISA A64 出口槽，直接落进 `shim_bridge_call_window`，跳过 A64 `LookupCache`。
- **停放与 Checkpoint 恢复**：如果外层离开过 `Frame` 再返回（包括 Checkpoint 恢复），会先探测三段公开状态的首尾页确认可写，再切回 x64；一旦缺页就保留 A64 返回点走常规 Sentry 缺页流程。

---

## 已知上游边界与失败归属

| 范围 | 当前边界 |
|---|---|
| x64 `clone3` | 固定的 Box64 v0.4.4 分派直接返回 `ENOSYS`，不能拿 A64 `clone3` 替代 |
| 32 位 `fork_32bits`（`tests32/test09`） | 上游 32 位测试源码调用 `usleep(20000)` 而不是 64 位版的 `wait(NULL)`；在 Android 上 `fork` 派生新 Executor 进程常超过 20 ms，导致父进程先打印输出（退出码为 0，功能本身正常） |
| 32 位 far 跳转与 `SYSENTER` | 支持 Linux `i386` ELF 与 `ARPL`；far `CALL`/`JMP`/`RETF` 与 `SYSENTER`/`SYSEXIT` 会触发 `SIGILL` |
| 信号与 YMM 现场 | 64/32 位 `sa_restorer` 信号返回已由 `run.rs` 拦截交还 Box64 恢复现场，64 位 YMM 信号往返门禁 `xta64_signal_ymm` 已纳入 `box64 --arch 64\|all` 与 `box64-suite`（默认 `BOX64_AVX=2`），见[一致性测试](../../testing/conformance.md#box64-官方测试集与-wine-验证) |
| 指令与内存序 | 4 级 TSO 内存序（`Relaxed`..`Full`）与非对齐 `BUS_ADRALN` 自愈见[分级 TSO](codegen.md#x64-分级-tso-内存序)与[精确恢复](recovery.md#x64-tso-非对齐自愈)；完整 AVX2/FMA3/F16C 指令边界见 [x86 / x64 前端](x64-frontend.md) |

失败归属原则很明确：只要是本系统改变了同一版 Box64 在普通 ARM64 Linux 上的行为，就由本系统修复；属于固定版本 Box64 兼容层自身的缺口，只如实记录边界，不 fork 或魔改原版测试；尚未定位原因的保留失败一律不计通过。完整验证方法见[一致性测试](../../testing/conformance.md#box64-官方测试集与-wine-验证)，指令开销见[普通程序指令执行成本](../../results/shim.md)。
