# x86 / x86_64 兼容层（xta64、Box64/Box32、Wine ARM64EC/WoW64 与 `/dev/xta64`）

[文档目录](../../README.md) · [执行引擎概览](overview.md) · [x86 / x64 前端](x64-frontend.md) · [精确恢复](recovery.md) · [Box64 官方测试](../../testing/x64-validation.md) · [术语表](../../guide/glossary.md)

> 对应代码：`guest/xta64/` · `contracts/abi/rust/shim/` · `runtime/sentry/go/pkg/sentry/extensions/shim/` · `runtime/sentry/go/pkg/sentry/extensions/xta64/`

**`xta64` 意为 X86 / X64 to A64（`64` 指目标架构 A64）。容器内同时覆盖两条单层翻译路径：Linux 32/64 位 ELF 由 `/mnt/asl/opt/xta64/boot`（`guest/xta64/linux/`，Box64/Box32 兼容层 + Rust crate `xta64`）启动；原生 ARM64 Wine 10/11 的 64 位 ARM64EC 与 32 位 WoW64 载荷由 `/mnt/asl/opt/xta64/wine/{asl.xtajit64.dll,asl.xtajit.dll}`（`guest/xta64/wine/`，无 CRT 薄 PE DLL）承接。两条路径统一通过平台中立虚拟设备 `/dev/xta64` 将全部 x86、x64 与 A64 指令交由单一 `shim` 执行引擎，零双重翻译。**

```mermaid
flowchart TB
    X["容器内 i386 / x86_64 ELF"] --> F["Sentry binfmt 识别<br/>xta64-x86（ELF32）· xta64-x64（ELF64）"]
    F --> B["/mnt/asl/opt/xta64/boot<br/>（EROFS 只读资源挂载）"]
    B --> C["Box64 / Box32 兼容层（A64 代码）<br/>装载 · 动态链接 · 库 wrapping · ABI"]
    B --> XCode["guest x86 / x64 指令流"]
    C -->|"open / ioctl / mmap /dev/xta64"| E["executor shim<br/>A64 · x86 · x64 三前端"]
    XCode --> E
    E <-->|"asl 共享协议区与信号"| K["gVisor Sentry"]
```

原版 Box64 成品只作只读的功能与性能对照，不是 shim 的执行回退。

---

## 构建、资源版本与装载适配

`guest/xta64/BUILD.bazel` 聚合 `guest/xta64/linux/` 与 `guest/xta64/wine/` 两部分客体产物，与固定版本 A64 glibc 一起打入 APK 的 `/mnt/asl/opt/`：

| 项目 | 契约 |
|---|---|
| 固定基线 | `@box64_src`（`remote_deps.archive`）固定于上游 [v0.4.4](https://github.com/ptitSeb/box64/releases/tag/v0.4.4)（`2f130fab1d6e1a4ee8a71dc60cfdfcc839ad192a`）；`@guest_glibc` 固定 Debian ARM64 `glibc 2.44-2`、`libgcc-s1 16.2.0-3`（SHA-256 均锁定在 `MODULE.bazel.lock`） |
| 打包位置 | `//guest/xta64:payload` → `/mnt/asl/opt/xta64/`（`boot`、`etc/box64rc`、`licenses/box64`、`wine/asl.xtajit64.dll`、`wine/asl.xtajit.dll`、`SHA256SUMS`）；`@guest_glibc` → `/mnt/asl/opt/glibc/lib/`，见[运行期资产](../kernel/assets-and-rootfs.md) |
| 跨语言生成 | `/dev/xta64` ABI 单源位于 [`contracts/abi/rust/shim/src/lib.rs`](../../../contracts/abi/rust/shim/src/lib.rs)（`asl-abi-shim`），C 头文件由 `//tools/xta64-bindings` 派生、Go 常量由 `//tools/abi-codegen` 派生并在 Bazel 输出树生成；Box64/Box32 与 Wine `ntdll`/`wow64` 导入签名均由 `bindgen` 生成，Rust 导出符号由 `cbindgen` / 单源 `.def` 双向核对 |
| 产物审计 | `boot` 经 `guest_elf_audit` 硬断言 `PT_INTERP`、零 `DT_RUNPATH` 与零 `libc++.so*`/`libc++abi.so*` 依赖；`asl.xtajit64.dll` 与 `asl.xtajit.dll` 复用既有 NDK `lld-link`/`llvm-dlltool`/`llvm-readobj` 与 `rustc` Windows 目标交叉构建，经 `pe_audit` 校验 PE 头、LoadConfig/CHPE v2、`RedirectionMetadata`、严格 `ntdll.dll`/`wow64.dll` 导入白名单与 `.def` 1:1 导出 |

---

## `/dev/xta64` 执行接口

普通 A64 Linux 程序通过 `open`、`ioctl` 与 `mmap` 从 `/dev/xta64` 取得可直接调用的 `enter(state)` 函数。准备阶段走一次 `ioctl` 和一次 `mmap`；之后进入、返回都是普通函数调用，不经过 Sentry 或 Binder。映像通过现有[映射文件通道](../ipc/executor-channel.md#映射文件协议与闲置缓存)以 `DESCRIPTOR_KIND_EXECUTION_IMAGE` 资源种类交付给 executor。

```mermaid
sequenceDiagram
    participant P as A64 程序（如 xta64）
    participant D as Sentry 的 /dev/xta64
    participant E as executor 的 shim
    P->>D: open + SHIM_PREPARE_EXECUTION(ExecutionConfig)
    D-->>P: 执行映像 FD（一页只读 memfd）
    P->>D: mmap(PROT_READ | PROT_EXEC)
    D->>E: IExecutor.filesUpdated + mmap（DESCRIPTOR_KIND_EXECUTION_IMAGE）
    loop 运行
        P->>E: 调用映像中 EXECUTION_ENTER 处的 enter(state)
        E->>E: 按 view.flags 执行 x86 或 x64，跨块衔接
        E-->>P: ExecutionEvent + 写回的 x86/x64 状态
    end
```

### `ioctl`、配置与状态视图

| 接口 / 结构 | 契约 |
|---|---|
| `SHIM_PREPARE_EXECUTION` | 返回 `O_CLOEXEC` 映像 FD；未知命令 `ENOTTY`，非法配置 `EINVAL`。`mmap` 仅允许 `PROT_READ \| PROT_EXEC`（禁止可写）；映像含 7 个固定偏移入口：`EXECUTION_ENTER`（+0，A64 常规入场）、`EXECUTION_RETURN`（+4，A64 bridge 返回点）、`EXECUTION_SYSCALL_RESTART`（+8，A64 直通 syscall 重启点）、`EXECUTION_SYSCALL_RESUME`（+12，A64 直通 syscall 恢复点）、`EXECUTION_CALL`（+16，A64 反向回调快入场）、`EXECUTION_CALLBACK_RETURN`（+20，x64 反向回调哨兵返回点）与 `EXECUTION_ENTER_PACKED`（+24，x64 寄存器直通快入场）；拷贝字节到普通内存仅得 `UDF`（`SIGILL`）。同一地址空间只允许一组配置（冲突 `EINVAL`），`fork` 继承，`exec` 后可重设 |
| `ExecutionConfig` | `isa` 位掩码（`EXECUTION_ISA_X64` / `EXECUTION_ISA_X86` 或二者组合 `EXECUTION_ISA_X64 \| EXECUTION_ISA_X86`，同一映像可按次切换 32/64 位）；`nan_mode`（0 精确 / 1 原生）；`round_mode`（0 精确 / 1 原生 / 2 仅整数转浮点原生）；`bridge_cache`（0 或 `ExecutionBridgeCache` 地址）；`native_code_bitmap`（0 或按 4 KiB 页对齐的客体原生 A64 代码位图，每 4 KiB 页 1 bit，仅配合 `EXECUTION_ISA_X64`）；`syscall_map`（512 项 `u16`，`0` 表示禁用、`a64_nr + 1` 表示直通目标 A64 系统调用号，由 Sentry `validConfig` 逐项校验） |
| `ExecutionStateView` | 三段独立地址（`ExecutionRegisters`、`ExecutionSegments`（含 `fs`/`gs` 基址与 6 个段选择子 `ES..GS`）、`ExecutionFloatingPoint`）、`flags`（`EXECUTION_VIEW_MODE_X86`、`EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL`、`EXECUTION_VIEW_ZERO_YMM`、`EXECUTION_VIEW_ZERO_X87`）及 `doorbell`（0 或 4 字节对齐的客体 `u32` 协作打断门铃，入场前 Acquire 读非零即返 `Retry`）。读入缺页保留 A64 参数重试；写回缺页暂存现场经 Sentry 建映射后再完成写回 |
| `ExecutionEvent` | `Retry`（缺页/异步信号/门铃已触发）、`Syscall`（已越过 `SYSCALL`，RCX/R11 更新）、`Breakpoint`（已越过 `INT3`）、`Interrupt`（指向 `INT n`）、`SegmentLoad`（x86 `MOV sreg, r/m16` / `POP sreg` 写回新选择子后请求解析段基址，低 8 位段号、位 16..31 选择子）、`NativeTarget`（x64 转移至 `native_code_bitmap` 置位页，`detail` 为目标 A64 PC）、`GeneralProtection`/`DivideError`/`FloatingPoint`（指向故障指令）、`Unsupported`（未实现指令，无回退）、`Returned`（反向回调命中 `EXECUTION_CALLBACK_RETURN`，`detail` 携带 `RAX`） |

**调用方的 A64 信号处理器开始运行前，公开状态必然已写回。**

### 直接调用缓存（`ExecutionBridgeCache`）

调用方可在 `bridge_cache` 中登记“x64 单字节 `INT3` 地址 → A64 目标函数 → x64 续点（必须为 near `RET` `C3`）”：

- `EXECUTION_BRIDGE_SLOTS`（4096）个 32 B `ExecutionBridge` 槽（共 128 KiB），自 `(pc >> 2) & (SLOTS - 1)` 线性探测至多 `EXECUTION_BRIDGE_PROBES` 项（`pc = 0` 为空槽）。无锁并发采用 **`seq` seqlock 协议**：写者先 CAS `pc` `0 → u64::MAX` 占位、将 `seq` 增至奇数，写入 `target`/`continuation` 后以 Release 将 `seq` 增至偶数并发布 `pc`（卸载库时 `FreeBridge` 仅清理对应地址区间的槽位）；shim 读者 Acquire 匹配 `pc`、Acquire 读偶数 `seq`、加载 `target`/`continuation`、执行 `dmb ishld` 后复核 `pc` 与 `seq`。
- 仅登记全寄存器传参（`RDI..R9 → x0..x5`、`XMM0..7 → V0..V7`）且返回在 `RAX/RDX` 或 `XMM0` 的函数；可变参数、栈参数、结构体与 x87 返回值走常规 `Breakpoint`。
- 缓存按 `EXECUTION_BRIDGE_CACHE_ALIGN = 16 KiB` 对齐并独占所在页，避免 shim 编译期[折叠缓存槽](cache-and-coherence.md#折叠的-guest-数据)时因无关写入触发页写保护故障。

实现位置：设备与映像在 `runtime/sentry/go/pkg/sentry/extensions/shim/`，执行端导入在 `runtime/executor/rust/src/runtime/files/execution.rs`，统一纯汇编原生互调层在 `runtime/executor/rust/src/runtime/asm/{interwork.S,interwork_entry.S,interwork_callback.S,interwork_packed.S}`，缺页/DIT/非空 x87 栈冷回退在 `runtime/executor/rust/src/runtime/gate.rs`。

---

## xta64 执行循环、原生切换与 bridge 直接调用

### xta64 执行循环与信号同步

Box64 唯一执行入口 `Run(emu)` 由 `guest/xta64/linux/src/run.rs` 实现：

```mermaid
flowchart TB
    A["Run(emu) 入口"] --> B["首次：open /dev/xta64<br/>ioctl + mmap 执行映像"]
    B --> C["同步段选择子/基址与 x87/MMX/MXCSR"]
    C --> D["按 CS/box64_is32bits 置位 MODE_X86<br/>调用 enter(state) 执行 x86/x64"]
    D --> E["导出段状态与 x87/MMX/MXCSR"]
    E --> F{"ExecutionEvent"}
    F -->|"Syscall / INT 0x80"| G["EmuX64Syscall / EmuX86Syscall"]
    F -->|"Breakpoint"| H["EmuInt3 → x64Int3 / x86Int3"]
    F -->|"SegmentLoad"| S["GetSegmentBaseEmu 刷新 TLS 基址"]
    F -->|"异常 / 未实现"| I["EmitSignal / UnimpOpcode"]
    G & H & S & I --> C
```

- 首次调用 `Run` 时以 `EXECUTION_ISA_X64 | EXECUTION_ISA_X86` 把 Box64 已解析的 `BOX64_DYNAREC_FASTNAN`/`FASTROUND`、直接调用缓存与 77 项经 `x64syscall.c` 核实的无对齐/无标志转换 64 位直通系统调用表（`guest/xta64/linux/src/syscalls.rs`，调试日志或 Wine 模式下全空）传给 `/dev/xta64`；公开寄存器视图直接指向 `x64emu_t.regs`（编译期 `offset_of!` 断言布局一致），每轮按 `CS == 0x23`（或 `box64_is32bits`）同步 `EXECUTION_VIEW_MODE_X86`、`running32bits` 锁存、段基址/选择子与 `emu->sud_enabled`（32 位固定关闭 64 位直通 syscall 并经 `x86Int3`/`EmuX86Syscall` 走 `wrapper32`），x87/MMX/MXCSR 以纯整数就近偶数舍入导入导出（不触碰 guest FPCR/FPSR）。
- `guest/xta64/linux/interop/` 通过强制包含改名头文件零侵入包装 `@box64_src` 下 `src/` 中的 `libtools/signals.c`、`libtools/signal32.c`（`my32_sigactionhandler`）、`tools/bridge.c`、`os/sysinfo.c` 与 `dynarec/dynarec.c`（不改只读上游源码）：信号处理器在“导入完成至导出完成”窗口触发时先幂等导出公开段状态与浮点状态再交 Box64/Box32；`FreeBridge` 卸载库前先清缓存；`DynaCall`（`guest/xta64/linux/src/callback.rs`）在 64 位常规回调前提下跳过 `EmuRun`/`SigSetJmp`/`PushExit`，直接调用映像的 `EXECUTION_CALL`（32 位回调与 `quitonlongjmp`/`need_jmpbuf`/非空 x87 栈等特殊情形原样委托 `xta64_dyna_call`）。

### 统一纯汇编互调层（`interwork`）、直通系统调用与反向回调

全部跨 ISA 原生互调统一经 `Frame.interwork` 首部 10 槽 4 字节分支表进入 `interwork.S` / `interwork_entry.S` / `interwork_callback.S` / `interwork_packed.S`（DIT 下经 `shim_interwork_dit` 退回 Rust 冷路径 `Gate`），零 Rust 往返：

| 路径 | 机制与优化要点 |
|---|---|
| 常规入场与离场（`enter` / `leave`） | `EXECUTION_ENTER` 与未命中简单缓存（或带前缀）的 `INT3`、状态型 `SYSCALL` 在纯汇编内完成读写探测、按需内联停放外层 bridge、**8 指令纯整数 `shim_interwork_fpcr_from_mxcsr`**（替代串行 `MRS FPCR`）、8/16/32/64 位算术逻辑无分支延迟标志物化并直跳 `LookupCache`。当调用方置位 `ZERO_YMM` / `ZERO_X87` 且 `Code.x64_features`（随 `SHC3` 持久化单调锁存）未编译 256 位 VEX/x87 且 `Frame.x64_dirty` 干净时，跳过 256 B `YMM` 高半部与 128 B `x87/MMX` 搬运。罕见延迟标志、缺页或暂存 IC 非空时无副作用退回 `Gate` |
| 高频 x64 `SYSCALL` 直达 Sentry | `shim_interwork_syscall` 用 8 条指令核对 `!(view.flags & DISABLE)` 与 `syscall_map[RAX]`（含 `call != 0` 守卫共 10 条）；命中白名单的 77 项直接离场至 `State::run()`，L1 预写 `ExecutionStateView` 与 288 B A64 栈 `ExecutionCall` 后保持 `Isa::X64`，经 `platform/asl` `DOORBELL_RUN_AFFINE_RET` 零 `xta64` 往返直接回传 `ret_val`。阻塞迁移/Checkpoint 恢复至 `EXECUTION_SYSCALL_RESUME`，`SA_RESTART` 恢复至 `EXECUTION_SYSCALL_RESTART`（强制重载 A64 浮点寄存器防 `D8..D15` 污染，推进 `PC += 4` 重发） |
| 反向回调直通（`EXECUTION_CALL` / `EXECUTION_CALLBACK_RETURN`） | `xta64::callback::dyna_call` 经 `EXECUTION_CALL(target_pc, &view)` 在纯汇编内校验 `FTW == 0xffff` 并压入 `EXECUTION_CALLBACK_RETURN` 哨兵后直跳 x64；x64 `RET` 命中哨兵写回 `RAX`/`RDX`/`R12..R15`/`XMM0`/`XMM1`/`x87_status`/`mxcsr` 并恢复 A64 现场返回 `Returned`。非空 x87 栈自动退回 `Gate::leave` 完整导出，回调中途遇 `INT3`/状态型 syscall/缺页无缝衔接共享 `Run` 循环 |
| ARM64EC 寄存器直通与原生位图（`EXECUTION_ENTER_PACKED` / `INTERWORK_NATIVE_CHECK`） | `asl.xtajit64.dll` 借 `EXECUTION_ENTER_PACKED` 将 x64 `RAX..R15`/`XMM0..15` 原地传入 `x0..x15`/`q0..q15`（零 384 B 内存拷贝）；x64 跳转表未命中时经 3 指令共享桩查 `PEB->EcCodeBitMap`（稀疏缺页由 `source_read_fixup` 视为 `0`），命中即纯汇编零拷贝返 `ExecutionExit::NativeTarget`；协作门铃（`view.doorbell`）在入场提交点前 Acquire 拦截，冷退与异常前确保完整落盘 `ExecutionStateView` |

---

## 原生 ARM64 Wine 10/11 仿真器（`guest/xta64/wine/`）

容器内运行原生 ARM64 Wine 10/11 时，将 `/mnt/asl/opt/xta64/wine/{asl.xtajit64.dll,asl.xtajit.dll}` 软链至 `$WINEPREFIX/drive_c/windows/system32/`，并在注册表配置 `HKLM\Software\Microsoft\Wow64\amd64 = "asl.xtajit64.dll"`、`HKLM\Software\Microsoft\Wow64\x86 = "asl.xtajit.dll"`：

- **64 位 ARM64EC（`asl.xtajit64.dll`，20 导出）**：`ProcessInit` 经原始 `svc #0` 将 `PEB->EcCodeBitMap` 传给 `/dev/xta64` 并分配非 EC 页 1 字节 x64 `RET` 桩；`ExitToX64` / `RetToEntryThunk` / `DispatchJump` 与 `ExitFunctionEC` 在纯汇编内完成 ARM64EC ↔ x64 零拷贝互调（含 ≥5 参 `$ientry_thunk` 的 `x9`/`x4` 设值与非对齐栈保护），`SuspendDoorbell` 经 `NtContinue` 协作挂起，原始 x64 `SYSCALL` / `INT 0x2E` 构造 `KiExceptionFrame` 交付 `KiUserExceptionDispatcher`（`STATUS_EMULATION_SYSCALL`），硬件异常经 `ResetToConsistentState` 还原精确 `CONTEXT`（含 XSTATE YMM）与 `ARM64_NT_CONTEXT` 供 SEH 展开。
- **32 位 WoW64（`asl.xtajit.dll`，22 导出）**：`BTCpuProcessInit` 在 `<4 GiB` 分配 `bopcode`/`unxcode`（`CD 2E C3`）并打开 `EXECUTION_ISA_X86` 映像；私有 `Wow64ThreadState` 存于 `WOW64_TLS_EMU`（绝不覆盖 Wine `WOW64_TLS_CPURESERVED`）；`BTCpuSimulate` 处理 `bopcode`（`Wow64SystemServiceEx(eax, esp+4)`）、`unxcode`（解引用 `ntdll.dll` `DATA` 导出 `__wine_unix_call_dispatcher`）、`WOW64_CPURESERVED_FLAG_RESET_STATE`、`SegmentLoad` 与 `BTCpuResetToConsistentState` 异常展开。
- **SMC 一致性**：全部 `FlushInstructionCache*` / `NotifyMemory*` 回调统一按 `CTR_EL0` 发射 `DC CVAU` + `IC IVAU`，直通 `shim` 全 ISA 代码缓存失效。

### bridge 直接调用

xta64 在 `INT3` 慢路径首次遇到 `isSimpleWrapper(w) != 0` 的 bridge 时（日志未打开）将其登记到 `bridge_cache`。此后 x64 执行到该单字节 `INT3` 时不经过 Box64 wrapper，直接经 `interwork.S` 中的 `shim_bridge` 切换至 A64 目标函数并返回：

```mermaid
sequenceDiagram
    participant X as x64 生成码
    participant C as shim_bridge（调用）
    participant F as A64 目标（生成码）
    participant R as shim_bridge（返回）
    X->>C: CALL bridge，INT3 经 Frame.interwork 进入
    C->>C: 查缓存（已折叠则跳至 INTERWORK_BRIDGE_DIRECT），保存 544 B 记录到 A64 栈
    C->>F: 转换参数、LR 指向 EXECUTION_RETURN、直取预载出口槽或查 A64 查找缓存
    F->>R: RET 到映像返回点，进入 INTERWORK_BRIDGE_RETURN
    R->>R: 恢复 x64 现场，x0/x1 → RAX/RDX
    R->>X: 直接弹出 x64 栈顶返回地址并跳回调用方
```

- **低开销现场保存与热路径**：在调用方 A64 SP 下保存 544 B `ExecutionBridgeRecord`（SysV callee-saved GPR、RFLAGS、FPCR、FS/GS；XMM/YMM 由调用方保存）；A64 `x19–x22` 即 x64 延迟标志记录自然保持；外层 `Frame.execution` 仅在交回 Sentry 或嵌套回调前才停放。未停放返回路径首探测收窄为 96 B 热头部（`+88 B`），借助 `EXECUTION_RETURN` 直跳与 16 项 L1D 返回缓存绕开 256 KiB `LookupCache`（跳转表准入、返回缓存与 PLT 穿透折叠机制见[缓存与代码一致性](cache-and-coherence.md#折叠的-guest-数据)）；本线程私有的 `slot.pending` 检查使用普通 `LDR`。
- **浮点环境优化**：`bridge_direct` 用 `Frame.mxcsr` 纯整数换算 FPCR，`bridge_return` 未停放热路径直接与 `Frame.execution.resume.fpcr` 比对，免除串行 `MRS FPCR`（停放/嵌套冷路径保留 `MRS FPCR`）；FPSR 两侧共用不保存不切换。
- **跨 ISA 出口槽与恢复边界**：已折叠 `INT3` / `[ENDBR64;] JMP [got]` 附带跨 ISA A64 数据出口槽直落 `shim_bridge_call_window` 跳过 A64 `LookupCache`；外层离开 `Frame` 后返回（含 checkpoint 恢复）先触及三段公开状态首尾页确认可写再切回 x64，缺页保留 A64 返回点走常规 Sentry 缺页。

---

## 已知上游边界与失败归属

| 范围 | 当前边界 |
|---|---|
| x64 `clone3` | 固定 Box64 v0.4.4 分派返回 `ENOSYS`，不能用 A64 `clone3` 替代 |
| 32 位 `fork_32bits`（`tests32/test09`） | 上游 32 位源码调用 `usleep(20000)` 而非 64 位版的 `wait(NULL)`，Android 下 `fork` 派生新 Executor 进程常超过 20 ms 导致父进程先打印（退出码 0，功能正常） |
| 32 位 far 跳转与 `SYSENTER` | 覆盖 Linux `i386` ELF 与 `ARPL`；far `CALL`/`JMP`/`RETF` 与 `SYSENTER`/`SYSEXIT` 未实现（触发 `SIGILL`） |
| 信号与 YMM 现场 | 尚未获得通过的完整 YMM 信号现场探针，见[验收覆盖边界](../../results/acceptance.md#覆盖边界) |
| 指令与内存序 | 完整 AVX/AVX2 与 x86 普通访存 TSO 顺序见 [x86 / x64 前端](x64-frontend.md) |

失败归属原则：本系统改变了同一 Box64 在普通 ARM64 Linux 上行为的由本系统修复；固定 Box64 兼容层自身缺口只记录边界，不 fork 或修改原版测试；尚未定位的保留失败不计通过。完整程序成本见[执行端实测](../../results/shim.md)。
