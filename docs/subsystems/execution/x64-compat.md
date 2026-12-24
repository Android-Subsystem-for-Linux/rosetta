# x86 / x86_64 兼容层（`/dev/xta64`、`interwork` 与 Linux Box64 / Box32）

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [Wine ARM64EC / WoW64](wine-compat.md) · [x86 / x64 前端](x64-frontend.md) · [精确恢复](recovery.md) · [Box64 官方测试](../../testing/x64-validation.md) · [术语表](../../guide/glossary.md)

> 对应代码：`guest/xta64/linux/` · `contracts/abi/rust/shim/` · `runtime/executor/rust/` · `runtime/sentry/go/pkg/sentry/extensions/shim/` · `runtime/sentry/go/pkg/sentry/extensions/xta64/`

`xta64` 意为 **X86 / X64 to A64**，`64` 指目标架构 A64。平台中立设备 `/dev/xta64` 与纯汇编互调层 `interwork` 同时承接两条单层翻译路径：Linux 32/64 位 ELF 由 `guest/xta64/linux/`（Box64/Box32）驱动，原生 ARM64 Wine 10/11 的 ARM64EC 与 WoW64 PE 载荷由 `guest/xta64/wine/` 驱动（见 [Wine 兼容层](wine-compat.md)）。全部指令交由单一 `shim` 执行引擎，零双重翻译。

```mermaid
flowchart TB
    ELF["Linux i386 / x86_64 ELF"] --> BIN["Sentry binfmt 识别<br/>xta64-x86 · xta64-x64"]
    BIN --> LINUX["/mnt/asl/opt/xta64/boot<br/>Box64 / Box32（guest/xta64/linux/）"]
    PE["Windows x86 / x64 PE"] --> WINE["原生 ARM64 Wine 10/11<br/>asl.xtajit64.dll · asl.xtajit.dll"]
    LINUX -->|"open / ioctl / mmap"| DEV["/dev/xta64 执行映像<br/>与纯汇编 interwork 互调层"]
    WINE -->|"svc #0 openat / ioctl / mmap"| DEV
    DEV <--> SHIM["executor shim<br/>A64 · x86 · x64 三前端"]
    SHIM <--> SENTRY["gVisor Sentry（platform/asl）"]
```

原版 Box64 成品仅作为只读的功能与性能对照基线，不是 shim 的执行回退。

---

## `/dev/xta64` 执行接口

任何 A64 用户态程序均可经 `open`、`ioctl` 与 `mmap` 从 `/dev/xta64` 获取可调用的执行映像。准备阶段只需一次 `ioctl` 与一次 `mmap`；之后的 ISA 切换与返回均是普通原生跳转，不经过 Sentry 或 Binder。映像通过现有[映射文件通道](../ipc/executor-channel.md#映射文件协议与闲置缓存)以 `DESCRIPTOR_KIND_EXECUTION_IMAGE` 种类交付给 executor。

```mermaid
sequenceDiagram
    participant P as A64 调用方（Linux xta64 / Wine DLL）
    participant D as Sentry 的 /dev/xta64
    participant E as executor 的 shim
    P->>D: open + SHIM_PREPARE_EXECUTION(ExecutionConfig)
    D-->>P: 执行映像 FD（4 KiB 只读 memfd）
    P->>D: mmap(PROT_READ | PROT_EXEC)
    D->>E: IExecutor.filesUpdated + mmap（DESCRIPTOR_KIND_EXECUTION_IMAGE）
    loop 运行
        P->>E: 调用映像固定偏移入口（如 EXECUTION_ENTER / EXECUTION_ENTER_PACKED）
        E->>E: 执行 x86 或 x64 产物并跨块衔接
        E-->>P: ExecutionEvent + 写回状态
    end
```

### 执行映像固定入口

`SHIM_PREPARE_EXECUTION` 返回 `O_CLOEXEC` 的 4 KiB 只读映像 FD（未知命令返回 `ENOTTY`，非法配置返回 `EINVAL`）。`mmap` 仅允许 `PROT_READ | PROT_EXEC`；同一地址空间只允许一组配置（冲突返回 `EINVAL`），`fork` 继承，`exec` 后可重设。入口身份由映射绑定决定，复制映像字节到普通内存仅得 `UDF`（`SIGILL`）。映像末尾偏移 `+2048`（`EXECUTION_CONFIG`）保存建立时的 `ExecutionConfig`。

| 偏移 | 符号 | ISA | 用途 |
|---|---|---|---|
| `+0` | `EXECUTION_ENTER` | A64 | 常规入场 `ExecutionEvent enter(const ExecutionStateView*)`，按 `view.flags` 切入 x64 或 x86 |
| `+4` | `EXECUTION_RETURN` | A64 | bridge 直接调用的 A64 目标函数返回点 |
| `+8` | `EXECUTION_SYSCALL_RESTART` | A64 | 直通 x64 `SYSCALL` 遇 `SA_RESTART` 时的重启点 |
| `+12` | `EXECUTION_SYSCALL_RESUME` | A64 | 直通 x64 `SYSCALL` 阻塞迁移或 Checkpoint 恢复点 |
| `+16` | `EXECUTION_CALL` | A64 | 反向回调快入场 `ExecutionEvent call(u64 target_pc, const ExecutionStateView*)` |
| `+20` | `EXECUTION_CALLBACK_RETURN` | x64 | x64 反向回调的哨兵返回点，命中后返回 `ExecutionExit::Returned` |
| `+24` | `EXECUTION_ENTER_PACKED` | A64 | 寄存器直通 x64 快入场（`x0..x15`/`q0..q15` 原地传 x64 寄存器，`x20=pc`、`x21=rflags`、`x22=view`） |

### `ExecutionConfig` 与 `ExecutionStateView`

**`ExecutionConfig`（1048 B，映像建立后不可变）**：

| 字段 | 契约 |
|---|---|
| `isa` | 位掩码：`EXECUTION_ISA_X64`、`EXECUTION_ISA_X86` 或二者组合（同一映像可按次切换 32/64 位） |
| `nan_mode` / `round_mode` | `nan_mode`：`0` 精确 / `1` 原生；`round_mode`：`0` 精确 / `1` 原生 / `2` 仅整数转浮点原生 |
| `bridge_cache` | `0` 或按 `16 KiB` 对齐且独占所在页的 `ExecutionBridgeCache` 地址 |
| `native_code_bitmap` | `0` 或按 4 KiB 页对齐的原生 A64 代码位图地址（每 4 KiB 客体页 1 bit，仅配合 `EXECUTION_ISA_X64`） |
| `syscall_map` | 512 项 `u16`：`0` 表示交回调用方，`a64_nr + 1` 表示直通目标 A64 系统调用号，由 Sentry `validConfig` 校验 |

**`ExecutionStateView`（40 B，每次调用可指向调用方已有存储）**：

| 字段 | 契约 |
|---|---|
| `registers` | 656 B `ExecutionRegisters`：16 个 GPR、`flags`、`pc` 与 `XMM0–15`/`YMM` 高 128 位 |
| `segments` | 32 B `ExecutionSegments`：`fs`/`gs` 基址与 6 个 16 位段选择子 `ES..GS` |
| `floating_point` | 160 B `ExecutionFloatingPoint`：`FCW`/`FSW`/`FTW`/`FOP`、`FCS`/`FDS`、`mxcsr`、`ip`/`dp` 与 8 个物理 x87 槽 |
| `flags` | `DISABLE_DIRECT_SYSCALL`（禁直通 `SYSCALL`）、`ZERO_YMM`（YMM 高半部全零）、`ZERO_X87`（`FTW == 0xffff` 且 x87 全零）、`MODE_X86`（以 32 位 `Isa::X86` 运行） |
| `doorbell` | `0` 或 4 字节对齐的客体 `u32` 协作门铃；入场提交前 Acquire 读非零即返回 `Retry` |

读入缺页保留 A64 参数重试，写回缺页暂存现场经 Sentry 建映射后补写。**调用方的 A64 信号处理器运行前，公开状态必然已写回。**

### `ExecutionExit` 返回事件

| 事件 | 语义与 `detail` |
|---|---|
| `Retry`（0） | 缺页、异步信号或 `doorbell` 已触发；使用写回状态重新入场 |
| `Syscall`（1） | 已越过 `SYSCALL`，`RCX`/`R11` 已按指令语义更新 |
| `Breakpoint`（2） | 已越过 `INT3`（`0xCC`） |
| `Interrupt`（3） | 指向 `INT n`（`n != 3`）；`detail` 低 8 位为向量号，位 8..15 为指令长度 |
| `GeneralProtection`（4） | `#GP(0)`，指向故障指令（非 canonical 控制目标/常数地址或特权操作） |
| `DivideError`（5） | `#DE`，指向除法故障指令 |
| `FloatingPoint`（6） | 未屏蔽的 x87/SSE 浮点异常，`detail` 为 Linux `FPE_*` `si_code` |
| `Unsupported`（7） | 尚未实现的合法 x86/x64 指令，无解释器回退 |
| `Returned`（8） | `EXECUTION_CALL` 发起的 x64 回调命中 `EXECUTION_CALLBACK_RETURN`，`detail` 为返回值 `RAX` |
| `SegmentLoad`（9） | x86 执行 `MOV sreg, r/m16` 或 `POP sreg` 写回新选择子后请求刷新段基址；`detail` 低 8 位为段号，位 16..31 为新选择子 |
| `NativeTarget`（10） | x64 控制流转移至 `native_code_bitmap` 置位页，`detail` 为目标 A64 PC |

### 直接调用缓存（`ExecutionBridgeCache`）

调用方可在 `bridge_cache` 登记“x64 单字节 `INT3` 地址 → A64 目标函数 → x64 续点（须为 near `RET` `0xC3`）”：

- **布局与无锁 seqlock**：包含 `EXECUTION_BRIDGE_SLOTS`（4096）个 32 B `ExecutionBridge` 槽（共 128 KiB），从 `(pc >> 2) & 4095` 起线性探测至多 `EXECUTION_BRIDGE_PROBES`（8）项（`pc = 0` 空槽、`u64::MAX` 写占槽）。写者 CAS 占槽并将 `seq` 增至奇数，写入 `target`/`continuation` 后以 Release 增至偶数再发布 `pc`；读者 Acquire 匹配 `pc` 与偶数 `seq`，读出目标后执行 `dmb ishld` 并复核 `pc` 与 `seq`。
- **适用签名**：仅登记全寄存器传参（`RDI..R9 → x0..x5`、`XMM0..7 → V0..V7`）且返回在 `RAX`/`RDX` 或 `XMM0` 的函数；可变参数、栈参数、结构体与 x87 返回值走常规 `Breakpoint`。
- **页对齐约束**：缓存按 `EXECUTION_BRIDGE_CACHE_ALIGN = 16 KiB` 对齐并独占所在页，避免 shim 编译期[折叠缓存槽](cache-and-coherence.md#折叠的-guest-数据)时被无关写入触发页写保护故障。

实现分布：

- 设备与映像：`runtime/sentry/go/pkg/sentry/extensions/shim/`
- 执行端导入：`runtime/executor/rust/src/runtime/files/execution.rs`
- 纯汇编互调层：`runtime/executor/rust/src/runtime/asm/{interwork.S,interwork_entry.S,interwork_callback.S,interwork_packed.S}`
- 缺页/DIT/非空 x87 冷回退：`runtime/executor/rust/src/runtime/gate.rs`

---

## 统一纯汇编互调层（`interwork`）、直通系统调用与反向回调

全部跨 ISA 热路径经 `Frame.interwork` 首部 10 槽 4 字节分支跳板进入纯汇编实现，零 Rust 往返；DIT 模式下自动切换至 `shim_interwork_dit` 退回 Rust 冷路径 `Gate`。

- **常规入场与离场（`enter` / `leave`）**：`EXECUTION_ENTER`、未命中简单缓存的 `INT3` 与状态型 `SYSCALL` 均在纯汇编内完成首尾页探测与按需内联停放。热路径用纯整数 `shim_interwork_fpcr_from_mxcsr` 替代串行 `MRS FPCR`，无分支物化 8/16/32/64 位算术逻辑延迟标志并直跳 `LookupCache`。当 `ZERO_YMM`/`ZERO_X87` 置位、`Code.x64_features` 未记录对应扩展且 `Frame.x64_dirty` 干净时，跳过 256 B `YMM` 与 128 B `x87`/`MMX` 搬运；罕见标志、缺页或暂存 `IC` 非空时无副作用退回 `Gate`。
- **高频 x64 `SYSCALL` 直通**：`shim_interwork_syscall` 按序核对四项条件：存在外层 `Frame.execution`、非 `EXECUTION_ENTER_PACKED` 路径（`call_packed == 0`，packed 入场显式禁用直通并交回调用方）、未置 `DISABLE_DIRECT_SYSCALL` 且 `syscall_map[RAX]` 非零。命中后直接离场至 `State::run()`，预写状态并保持 `Isa::X64`，经 `DOORBELL_RUN_AFFINE_RET` 零往返传回结果。阻塞迁移或 Checkpoint 恢复至 `EXECUTION_SYSCALL_RESUME`，`SA_RESTART` 恢复至 `EXECUTION_SYSCALL_RESTART`（重载 A64 浮点寄存器防 `D8..D15` 污染并推进 `PC += 4` 重发）。
- **反向回调直通（`EXECUTION_CALL` / `EXECUTION_CALLBACK_RETURN`）**：纯汇编校验 `FTW == 0xffff` 并压入 `EXECUTION_CALLBACK_RETURN` 哨兵后直跳 x64。正常 `RET` 命中哨兵时写回 `RAX`/`RDX`/`R12..R15`/`XMM0`/`XMM1`/`x87_status`/`mxcsr` 并恢复 A64 现场返回 `Returned`。非空 x87 栈自动退回 `Gate::leave`；回调中途遇 `INT3`、状态型 syscall 或缺页则无缝衔接调用方循环。
- **寄存器直通、原生位图与协作门铃（`EXECUTION_ENTER_PACKED` / `INTERWORK_NATIVE_CHECK`）**：该通道平台中立，由调用方（如 `asl.xtajit64.dll`）通过 `native_code_bitmap` 提供 4 KiB 页位图、通过 `view.doorbell` 提供协作门铃。`EXECUTION_ENTER_PACKED` 将 x64 `RAX..R15` 与 `XMM0..15` 原地置于 `x0..x15` 与 `q0..q15`，省去 384 B 内存拷贝；x64 出口未命中经 `INTERWORK_NATIVE_CHECK` 查位图（稀疏缺页由 `source_read_fixup` 视为 `0`），置位即零拷贝返回 `NativeTarget`。入场提交前 Acquire 检查 `doorbell`，非 `NativeTarget` 冷退或异常前均把实时寄存器完整落盘至 `ExecutionStateView`。

---

## Linux ELF 兼容层（`guest/xta64/linux`，Box64 / Box32）

### 构建、资源版本与装载适配

`guest/xta64/BUILD.bazel` 将 `guest/xta64/linux/` 与 `guest/xta64/wine/` 产物聚合进 `//guest/xta64:payload`，并与固定版本 A64 glibc 一起打包到 APK 的 `/mnt/asl/opt/`（Wine PE DLL 构建与 `pe_audit` 详见 [Wine ARM64EC / WoW64 兼容层](wine-compat.md)）：

| 项目 | 契约 |
|---|---|
| 固定基线 | `@box64_src`（`remote_deps.archive`）锁定上游 [v0.4.4](https://github.com/ptitSeb/box64/releases/tag/v0.4.4)（`2f130fab1d6e1a4ee8a71dc60cfdfcc839ad192a`）；`@guest_glibc` 锁定 Debian ARM64 `glibc 2.44-2`、`libgcc-s1 16.2.0-3`（SHA-256 锁定在 `MODULE.bazel.lock`） |
| 打包位置 | `//guest/xta64:payload` → `/mnt/asl/opt/xta64/`（`boot`、`etc/box64rc`、`licenses/box64`、`wine/asl.xtajit64.dll`、`wine/asl.xtajit.dll`、`SHA256SUMS`）；`@guest_glibc` → `/mnt/asl/opt/glibc/lib/`，见[运行期资产](../kernel/assets-and-rootfs.md) |
| 跨语言生成 | `/dev/xta64` ABI 单源位于 [`contracts/abi/rust/shim/src/lib.rs`](../../../contracts/abi/rust/shim/src/lib.rs)（`asl-abi-shim`），C 头文件由 `//tools/xta64-bindings` 派生、Go 常量由 `//tools/abi-codegen` 派生；Box64/Box32 C 签名由 `bindgen` 生成，Rust 导出符号由 `cbindgen` 双向核对 |
| 产物审计 | `boot` 经 `guest_elf_audit` 强制断言 `PT_INTERP=/mnt/asl/opt/glibc/lib/ld-linux-aarch64.so.1`、零 `DT_RUNPATH` 与零 `libc++.so*`/`libc++abi.so*` 依赖 |

### 执行循环与 interop 挂钩

Box64 唯一执行入口 `Run(emu)` 由 `guest/xta64/linux/src/run.rs` 实现：

```mermaid
flowchart TB
    A["Run(emu) 入口"] --> B["首次：open /dev/xta64<br/>ioctl + mmap 执行映像"]
    B --> C["同步段选择子/基址与 x87/MMX/MXCSR"]
    C --> D["按 CS / box64_is32bits 置位 MODE_X86<br/>调用 enter(state) 执行 x86/x64"]
    D --> E["导出段状态与 x87/MMX/MXCSR"]
    E --> F{"ExecutionEvent"}
    F -->|"Syscall / INT 0x80"| G["EmuX64Syscall / EmuX86Syscall"]
    F -->|"Breakpoint"| H["EmuInt3 → x64Int3 / x86Int3"]
    F -->|"SegmentLoad"| S["GetSegmentBaseEmu 刷新 TLS 基址"]
    F -->|"异常 / 未实现"| I["EmitSignal / UnimpOpcode"]
    G & H & S & I --> C
```

- **首次初始化与状态映射**：首次进入 `Run` 以 `EXECUTION_ISA_X64 | EXECUTION_ISA_X86` 提交 Box64 浮点选项、`bridge_cache` 与 77 项 64 位直通系统调用表（`guest/xta64/linux/src/syscalls.rs`，日志或 Wine 模式下全空）。寄存器视图直指 `x64emu_t.regs`（编译期 `offset_of!` 校验），x87/MMX/MXCSR 按纯整数就近偶数舍入导入导出。
- **32/64 位按次切换**：每轮按 `CS == 0x23` 或 `box64_is32bits` 同步 `EXECUTION_VIEW_MODE_X86`、`running32bits`、段状态与 `emu->sud_enabled`。32 位模式关闭 64 位直通 syscall，经 `x86Int3`/`EmuX86Syscall` 走 `wrapper32`。
- **零侵入 interop 包装**：`guest/xta64/linux/interop/` 经强制包含改名头文件包装只读 `@box64_src` 中的 `signals.c`、`signal32.c`、`bridge.c`、`sysinfo.c` 与 `dynarec.c`。信号处理器在导入至导出窗口内先幂等导出段与浮点状态；`FreeBridge` 卸载库前仅清对应区间缓存槽。`DynaCall`（`guest/xta64/linux/src/callback.rs`）对 64 位常规回调直接走 `EXECUTION_CALL`，32 位与特殊情形委托 `xta64_dyna_call`。

### bridge 直接调用

xta64 在 `INT3` 慢路径首次遇到 `isSimpleWrapper(w) != 0` 的 bridge 且日志关闭时，将其登记到 `bridge_cache`。此后 x64 执行到该单字节 `INT3` 时绕过 Box64 wrapper，直接经 `interwork.S` 中的 `shim_bridge` 调用 A64 目标函数并返回：

```mermaid
sequenceDiagram
    participant X as x64 生成码
    participant C as shim_bridge（调用）
    participant F as A64 目标（生成码）
    participant R as shim_bridge（返回）
    X->>C: CALL bridge，INT3 经 Frame.interwork 进入
    C->>C: 查缓存（已折叠直跳 INTERWORK_BRIDGE_DIRECT），在 A64 栈保存 560 B 记录
    C->>F: 映射参数、LR 指向 EXECUTION_RETURN、取预载出口槽或查 A64 LookupCache
    F->>R: RET 到映像返回点，进入 INTERWORK_BRIDGE_RETURN
    R->>R: 恢复 x64 现场，x0/x1 → RAX/RDX
    R->>X: 弹出 x64 栈顶返回地址并跳回调用方
```

- **栈记录与热头部**：在调用方 A64 `SP` 下保存 560 B `ExecutionBridgeRecord`（SysV callee-saved GPR、RFLAGS、FPCR、FS/GS），`x19–x22` 中的 x64 延迟标志自然保持；外层 `Frame.execution` 仅在交回 Sentry 或嵌套回调前才停放。未停放返回路径的首探测收窄为 96 B 热头部，配合 `EXECUTION_RETURN` 直跳与 16 项 L1D 返回缓存绕开 256 KiB `LookupCache`（跳转表准入、返回缓存与 PLT 穿透折叠见[缓存与代码一致性](cache-and-coherence.md#折叠的-guest-数据)）；本线程私有 `slot.pending` 检查使用普通 `LDR`。
- **浮点与跨 ISA 出口槽**：`bridge_direct` 用 `Frame.mxcsr` 纯整数换算 FPCR，`bridge_return` 未停放热路径直接比对 `Frame.execution.resume.fpcr`，免除串行 `MRS FPCR`；FPSR 两侧共用。已折叠 `INT3` 与穿透折叠的 `JMP [got]` 附带跨 ISA A64 出口槽，直落 `shim_bridge_call_window` 跳过 A64 `LookupCache`。
- **停放与 Checkpoint 恢复**：外层离开 `Frame` 后返回（含 Checkpoint 恢复）先触及三段公开状态首尾页确认可写再切回 x64，缺页保留 A64 返回点走常规 Sentry 缺页。

---

## 已知上游边界与失败归属

| 范围 | 当前边界 |
|---|---|
| x64 `clone3` | 固定 Box64 v0.4.4 分派返回 `ENOSYS`，不能以 A64 `clone3` 替代 |
| 32 位 `fork_32bits`（`tests32/test09`） | 上游 32 位源码调用 `usleep(20000)` 而非 64 位版的 `wait(NULL)`，Android 下 `fork` 派生新 Executor 进程常超过 20 ms 导致父进程先打印（退出码 0，功能正常） |
| 32 位 far 跳转与 `SYSENTER` | 覆盖 Linux `i386` ELF 与 `ARPL`；far `CALL`/`JMP`/`RETF` 与 `SYSENTER`/`SYSEXIT` 触发 `SIGILL` |
| 信号与 YMM 现场 | 完整 YMM 信号现场探针尚未通过验收，见[验收覆盖边界](../../results/acceptance.md#覆盖边界) |
| 指令与内存序 | 完整 AVX/AVX2 与普通访存 TSO 顺序见 [x86 / x64 前端](x64-frontend.md) |

失败归属原则：本系统改变了同一 Box64 在普通 ARM64 Linux 上行为的由本系统修复；固定 Box64 兼容层自身缺口只记录边界，不 fork 或修改原版测试；尚未定位的保留失败不计通过。完整程序成本见[执行端实测](../../results/shim.md)。
