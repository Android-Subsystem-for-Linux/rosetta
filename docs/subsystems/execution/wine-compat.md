# 原生 ARM64 Wine 兼容层（ARM64EC 与 WoW64）

[文档目录](../../README.md) · [执行端总览](overview.md) · [x86 / x86_64 兼容层](x64-compat.md) · [x86 / x64 前端](x64-frontend.md) · [Wine 验证](../../testing/conformance.md#wine-arm64ec--wow64-仿真器验证) · [Wine 实测](../../results/wine.md) · [术语表](../../guide/glossary.md)

> 对应代码：`guest/xta64/wine/` · `contracts/abi/rust/shim/` · `bazel/rules/pe.bzl` · `bazel/rules/pe_audit.py` · `tests/wine/` · `tests/images/compat/wine/`

在容器里运行原生 ARM64 Wine 10/11 时，Wine 自身和大部分系统库已经是原生 ARM64 代码，只需要一层“CPU 仿真 DLL”来承接 Windows x86/x64 程序的指令。**`guest/xta64/wine/` 为此提供了两个不依赖 C 运行时库（CRT）、也不带伴生 `.so` 的轻量级 Windows PE 仿真器 DLL**：64 位 ARM64EC 载荷由 `asl.xtajit64.dll` 负责，32 位 WoW64 载荷由 `asl.xtajit.dll` 负责。两者都不依赖 Wine unixlib，只在进程初始化与终止期通过原始 Linux AArch64 `svc #0` 对接 [`/dev/xta64`](x64-compat.md#devxta64-执行接口)，将全部 x86 与 x64 指令交由同一个 `shim` 引擎执行——热路径零 `svc #0`、零双重翻译。

```mermaid
flowchart TB
    W64["Windows x64 PE · ARM64EC"] --> EC["asl.xtajit64.dll（20 导出 · CHPE v2）"]
    EC -->|"ExitToX64 / DispatchJump / RetToEntryThunk"| PACK["EXECUTION_ENTER_PACKED（零拷贝 · EcCodeBitMap · SuspendDoorbell）"]
    W32["Windows x86 PE · WoW64"] --> WOW["asl.xtajit.dll（23 导出 · ARM64）"]
    WOW -->|"BTCpuSimulate · bopcode / unxcode"| ENT["EXECUTION_ENTER（MODE_X86 · 禁直通 syscall）"]
    PACK --> DEV["/dev/xta64 执行映像与 shim 单一执行引擎"]
    ENT --> DEV
    DEV <--> SENTRY["gVisor Sentry（platform/asl 与 /dev/ntsync）"]
```

---

## 双 PE DLL 接口与契约

为了把体积和依赖压到最低，两个 DLL 均使用 `#![no_std]`、`-Cpanic=abort` 与 `/NOENTRY` 构建，不链接任何 CRT 或第三方运行库。源码按单 crate 单目录拆成三个平级子包：`core/`（`xta64_wine`）、`xtajit64/`（`asl_xtajit64`）与 `xtajit/`（`asl_xtajit`）。Windows/Wine 导入函数签名由 `bindgen` 从 `core/interop/wine_imports.h` 自动生成，所有 POD 结构体大小和字段偏移都在 `core/src/abi.rs` 里用编译期 `size_of!`/`offset_of!` 断言锁死。

| 维度 | `asl.xtajit64.dll`（64 位 ARM64EC） | `asl.xtajit.dll`（32 位 WoW64） |
|---|---|---|
| 目标架构 | ARM64EC（CHPE v2 混合二进制镜像） | ARM64（`IMAGE_FILE_MACHINE_ARM64`） |
| 导出数量 | 20 项：3 个 `DATA` 汇编入口（`ExitToX64`、`DispatchJump`、`RetToEntryThunk`）+ 17 个函数导出 | 23 项：22 个 `BTCpu*` 函数导出（含 `BTCpuSuspendLocalThread`）+ `__wine_get_unix_opcode` |
| 导入白名单 | 仅 `ntdll.dll` | 仅 `ntdll.dll` 与 `wow64.dll` |
| PE 元数据 | 328 B `LoadConfig`（`_load_config_used`）、116 B CHPE v2（`__chpe_metadata`，29 个字段）、`.00cfg` 分派指针与 `RedirectionMetadata` | 标准 ARM64 PE32+（含栈探测 `xtajit/asm/chkstk_arm64.S`） |
| 线程私有状态 | `Arm64EcThreadState` 存在 `TEB->ChpeV2CpuAreaInfo->emulator_data[0]` | `Wow64ThreadState` 存在 `TEB->TlsSlots[WOW64_TLS_EMU]`（slot 17），绝不覆写 Wine 的 `WOW64_TLS_CPURESERVED`（slot 1） |
| `/dev/xta64` 模式 | `EXECUTION_ISA_X64` + `PEB->EcCodeBitMap` + 4 KiB 对齐 `native_code_va_limit`，默认 `Native` NaN/Round 命中 L2 `SHC3` 缓存池，走 `EXECUTION_ENTER_PACKED` 零拷贝入场（附 `VOLATILE_YMM`） | `EXECUTION_ISA_X86`，默认 `Native` NaN/Round 命中 L2 `SHC3` 缓存池，走 `EXECUTION_ENTER` 并携带 `MODE_X86 \| DISABLE_DIRECT_SYSCALL` 入场 |

`core/src/xta64.rs` 只在进程初始化和终止期用原始 `svc #0`（`openat`/`ioctl`/`mmap`/`close`/`munmap`）管理只读执行映像，映射完立刻关闭 FD。辅助读写页与桩代码页（`alloc_rw_page`、`alloc_rx_stub_page`）统一按 16 KiB 提交，保证在 4 KiB 与 16 KiB 宿主上都保持 `Uniform` 直映（见[双宿主页虚拟化](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复)）。

---

## ARM64EC 热路径、协作挂起与异常恢复

ARM64EC 的核心难点在于：原生 ARM64EC 代码与模拟的 x64 代码要在同一个进程里频繁无缝互调，同时 Windows 线程随时可能被远端挂起、插入 APC，或触发结构化异常处理（SEH）。`xtajit64/src/lib.rs` 与 `xtajit64/asm/arm64ec_entry.S` 实现了零寄存器拷贝的跨界调度以及不占客体栈空间的协作挂起：

```mermaid
flowchart TB
    IN["ExitToX64 / DispatchJump / RetToEntryThunk"] -->|"x0..x15 与 q0..q15 原地传参 · 保留 x18 TEB"| RUN["EXECUTION_ENTER_PACKED"]
    RUN -->|"NativeTarget（EcCodeBitMap 置位）"| EXIT["ExitFunctionEC：恢复 NZCV · stlrb InSimulation=0 · dmb ish · ldar SuspendDoorbell"]
    EXIT -->|"门铃 = 0"| THUNK["直跳 ARM64EC 目标或 $ientry_thunk"]
    EXIT -->|"门铃 != 0"| SUSP["切回 EmulatorStackBase · 写状态 · NtContinue 交付挂起或 APC"]
    RUN -->|"Syscall / INT 0x2E"| KIE["清 InSimulation=0 · 构造 16 B 对齐 KiExceptionFrame · 尾跳 KiUserExceptionDispatcher"]
    RUN -->|"硬件故障 / 受保护加载窗内异常"| SEH["ResetToConsistentState：还原 Arm64EcThreadState 并导出 ContextAmd64 与 ARM64_NT_CONTEXT"]
```

| 机制 | 设计契约与不变量 |
|---|---|
| 零拷贝寄存器直通 | `ExitToX64`、`RetToEntryThunk`、`DispatchJump` 与 `ExitFunctionEC` 通过 `EXECUTION_ENTER_PACKED` 互调，按 ARM64EC ABI 直接把 GPR 放进 `x0..x15`、`XMM0..15` 留在 `q0..q15`，同时保留 TEB 寄存器 `x18`，每次切换省掉 384 B 寄存器拷贝。`ExitToX64` 与 `RetToEntryThunk` 在 `ExecutionStateView.flags` 中置位 `EXECUTION_VIEW_VOLATILE_YMM` 跳过函数跨界入口与正常 `NativeTarget` 退场的 256 B YMM 高半部搬运（任何冷退仍完整写回），配合 `interwork_packed.S` 始终同步 32 B 浮点头（含 `FCW`/`FSW`/`FTW`/`MXCSR`）、凭 `FTW == 0xffff` 跳过 128 B x87 槽位搬运 |
| EntryThunk 栈对齐与多参 | 返回 ARM64EC 时，如果 `[x9 - 4] & 3 == 1` 就走 `$ientry_thunk` 分支，用 `x9` 传目标地址、`x4` 传栈参数基址以支持 5 个以上参数调用。对于标准 Win64 调用（`RSP % 16 == 8`），把返回地址弹出到 `lr` 以保持 `sp` 16 B 对齐；对于非对齐调用（`RSP % 16 == 0`），把返回地址留在栈上，设 `x4 = RSP + 8`，并把 `lr` 指向 `ProcessInit` 在非 EC 页分配的 1 B x64 `RET` 桩（`0xC3`） |
| 用户 VA 上界与位图查验 | `ProcessInit` 通过 `NtQuerySystemInformation(SystemBasicInformation)` 取得 `MaximumUserModeAddress`（按 4 KiB 对齐并封顶 `1 << 47`），与 `PEB->EcCodeBitMap`（`TEB + 0x60 → +0x368`）一同经 `ExecutionConfig.native_code_va_limit` 与 `native_code_bitmap` 提交 `/dev/xta64`。`DispatchJump` 先查上界再查位图；`shim` 出口通过 `INTERWORK_NATIVE_CHECK` 核对同一上界与位图，并对 16 B 对齐的 14 B ARM64EC Fast-Forward 导出跳板经 `INTERWORK_NATIVE_TRAMPOLINE` 在命中原生目标时跳过 `[rsp+0x20]` 写入直达 `NativeTarget`（详见 [x64 兼容层](x64-compat.md#跨-isa-纯汇编快切interworks) 与 [双宿主页虚拟化](subpage-virtualization.md#layer-2-executor-子页内存与别名池)） |
| 运行时环境与默认 TSO | `core/src/env.rs` 通过纯 `no_std` UTF-16LE 解析器直接读取 64 位 `TEB(x18) -> PEB(+0x60) -> ProcessParameters(+0x20) -> Environment(+0x80)` / `EnvironmentSize(+0x3f0)`，识别 `ASL_XTA64_TSO=0..3` 与 `ASL_XTA64_DISABLE_AVX=0\|1`（键名 ASCII 大小写不敏感、重复键取首次；**显式非法值直接返回 `STATUS_INVALID_PARAMETER` 终止初始化，零静默回退**）。未设置 `ASL_XTA64_TSO` 时读取 Wine 11.16 映射在 `KUSER_SHARED_DATA(0x7ffe0000)+0x274+45` 的 `PF_ARM_V83_LRCPC_INSTRUCTIONS_AVAILABLE`：宿主支持 `FEAT_LRCPC` 时默认 `ScalarTso(2)`，否则默认 `StoreRelease(1)`；两份 DLL 共用默认 `Native` NaN/Round 经 [`CachePool`](cache-and-coherence.md#持久缓存的文件) 命中 L2 `SHC3` |
| 协作挂起（Dekker 序列） | 如果 Wine 没有分配 `ChpeV2CpuAreaInfo.SuspendDoorbell`，`ThreadInit` 就把它指向 `Arm64EcThreadState.doorbell`（`ThreadTerm` 清零）。`ExitFunctionEC` 退场时先恢复硬件 `NZCV`，再按 `SeqCst` 顺序执行 `stlrb InSimulation = 0 → dmb ish → ldar SuspendDoorbell`，杜绝丢失挂起信号的竞态。若门铃非零，切回 `EmulatorStackBase` 并调 `NtContinue` 交付挂起或 APC（不占用客体栈）；EntryThunk 被唤醒后由 `arm64ec_suspend_resume_trampoline` 还原 `x9`/`x17`/`x30`/`x4` |
| 原始 `SYSCALL` / `INT` 与异常投递 | 收到 `Syscall` 或 `INT 0x2E` 时先清 `InSimulation = 0`（防止客体栈守卫页扩展时误走模拟异常恢复），在客体栈上构造 16 B 对齐的 `KiExceptionFrame`（包含 `ARM64_NT_CONTEXT` 与 `STATUS_EMULATION_SYSCALL`），再通过 `AuxiliaryIAT` 尾跳原生 `ntdll!KiUserExceptionDispatcher`。其余软件中断与异常由 `core/src/exception.rs` 与 `core/src/convert.rs` 对齐 Wine 11.16 约定：`INT 0x2D` 在 `RAX ∈ {1,3,4,5}` 时静默跳过 3 字节重入，其余值区分调试器 `debug_pc = pc + 3` 与 VEH/SEH `seh_pc = pc + 2` 并以 `NumberParameters = 1`/`ExceptionInformation[0] = RAX` 投递 `STATUS_BREAKPOINT`；`0xCC` / `CD 03` 断点同样区分调试器 `debug_pc`（指令末尾）与 VEH/SEH `seh_pc`（末尾 `- 1`）；`INT 0x29`（`__fastfail`）以 `EXCEPTION_NONCONTINUABLE`、`NumberParameters = 1`/`ExceptionInformation[0] = RCX`、`first_chance = 0` 投递；浮点 `FPE_FLTINV` 在未屏蔽 `FCW.IM` 且 `FSW.IE | FSW.SF` 置位时映射为 `STATUS_FLOAT_STACK_CHECK`（对齐 `signal_i386.c:1782-1790` / `signal_x86_64.c:2450`）；全部 `first_chance` 异常保持 `InSimulation = 1` 进入 `NtRaiseException`（调试器 `DBG_CONTINUE` 经 `NtContinue -> usr2_handler -> BeginSimulation` 从 `debug_pc` 续跑；`DBG_EXCEPTION_NOT_HANDLED` 或无调试器由 `prepare_exception_arm64ec -> ResetToConsistentState` 无损导出 `seh_pc`、`EFLAGS.DF (0x400)`、x87 与 YMM 高半部并清零 `InSimulation`） |
| 受保护加载窗与 SEH | 当 `InSimulation != 0` 时，`ResetToConsistentState` 从 `Arm64EcThreadState` 导出 `ContextAmd64`（带合法 `CONTEXT_EX` + AVX `XSTATE` 时对称同步 YMM 高 128 位）与 `ARM64_NT_CONTEXT`。如果故障恰好落在 `ExitFunctionEC` 读取客体指令或栈的受保护窗口（`arm64ec_exit_load_start..end`），就先从实时 `native_ctx`（`x16=RSP`、`x9=RIP`、`x6=NZCV`）还原状态后再导出 |
| 处理器特性回报 | `BTCpu64IsProcessorFeaturePresent` 与 `UpdateProcessorInformation` 对齐 Wine 11.16 `winnt.h`/`dlls/ntdll/unix/system.c` 精确位定义：常开 `SSE..SSE4.2`、`NX`、`FASTFAIL(23)`、`RDTSCP(32)`、`BMI2(60)` 与 64 位 `CMPXCHG16B(14)`，保留 Wine 预填的 `maximum_processors`；`PF_XSAVE_ENABLED(17)`、`PF_AVX(39)`、`PF_AVX2(40)` 与 `SYSTEM_CPU_INFORMATION.ProcessorFeatureBits` 中的 `CPU_FEATURE_XSAVE`（`0x0080_0000` / `KF_XSTATE`）统一受 `!ASL_XTA64_DISABLE_AVX` 门控（可通过 `ASL_XTA64_DISABLE_AVX=1` 主动关闭；`shim` 底层 `CPUID` 能力边界见 [x86 / x64 前端](x64-frontend.md#系统与-x87fp-状态指令)） |

---

## WoW64 32 位执行与上下文同步

32 位 Windows 程序跑在 64 位 Wine 进程内，通过两个位于 4 GiB 以下的桩入口（`bopcode` 与 `unxcode`）把系统调用和 Unix 调用转交给 `wow64.dll` 与 `ntdll.dll`。`xtajit/src/lib.rs` 实现 Wine 10/11 的 32 位 WoW64 CPU 仿真接口：

| 机制 | 设计契约与不变量 |
|---|---|
| `bopcode` 与 `unxcode` 桩 | `BTCpuProcessInit` 在 4 GiB 以下按 16 KiB 粒度分配 `PAGE_EXECUTE_READ` 桩页，在 `+0x00`（`BTCpuGetBopCode`）与 `+0x10`（`__wine_get_unix_opcode`）写入 3 B `CD 2E C3`（`INT 0x2E; RET`），打开 `EXECUTION_ISA_X86` 执行映像，并在 `TlsSlots[WOW64_TLS_WOW64INFO]` 置位 `WOW64INFO.CpuFlags |= WOW64_CPUFLAGS_SOFTWARE`（启用 Wine 断点 `Eip--` 校正与跨进程 SMC 工作队列） |
| 执行循环与分派 | `BTCpuSimulate` 置位 `state.in_simulation` 后调用 `EXECUTION_ENTER`。收到 `INT 0x2E` 时按 `PC` 分派：命中 `bopcode` 就弹出返回地址并调 `Wow64SystemServiceEx(eax, esp + 4)`；命中 `unxcode` 则依次弹出返回地址、`handle`、`code`、`args`，再解引用 `ntdll.dll` 的 `DATA` 导出 `__wine_unix_call_dispatcher`。其余中断与异常经 `core/src/exception.rs` 构造计划后按 Wine 11.16 `Wow64RaiseException(code, rec)` 协议传 x86 中断向量号（或 `-1` 搭配预填 `EXCEPTION_RECORD`，如浮点异常与 `INT 0x2C`）交付 |
| 嵌套回调 TLS 保护与 SEH | `BTCpuSimulate` 入口先调 `RtlCaptureContext` 把 ARM64 入口帧保存到 `WOW64_TLS_ENTRY_CONTEXT`（slot 18），每次系统调用、Unix 调用或异常返回后都显式回写本帧指针，防止嵌套 APC 或回调把它覆写；硬件故障进入 `BTCpuResetToConsistentState` 时同步 x86 现场到 `WOW64_CONTEXT` 并恢复入口 ARM64 帧 |
| 上下文读写与远端挂起 | `BTCpuGetContext` 与 `BTCpuSetContext` 统一委托给 `ntdll!NtQueryInformationThread` / `NtSetInformationThread(ThreadWow64Context)`（同时兼容伪句柄与真实句柄）。`BTCpuSuspendLocalThread` 委托给 `NtSuspendThread`，首次从运行转为挂起（`prev == 0`）且远端正好停在 `shim` 中断返回点时，通过 `NtReadVirtualMemory` 读 `WOW64_TLS_EMU` 并回写 `wineserver`，同时经 `NtWriteVirtualMemory` 给目标 `WOW64_CPURESERVED.flags` 置位 `WOW64_CPURESERVED_FLAG_RESET_STATE` |
| 状态同步与特性回报 | `BTCpuSimulate` 入场前及 `Retry` 退场后通过 `core/src/exception.rs::reconcile_wow64_retry_context` 协调状态：响应显式 `WOW64_CPURESERVED_FLAG_RESET_STATE`，同时按寄存器组比对 `*ctx` 与本线程上次提交快照以识别 Wine ARM64 `usr1_handler -> contexts_from_server` 无 `RESET_STATE` 的远端 `SetThreadContext` 改写（仅合入变更组并刷新 `FS` 基址，未改动时刷回实时 `state` 供后续 `GetThreadContext` 读取）；`SegmentLoad` 为预提交出口（`pc`/`ESP`/`selectors` 保持故障前原值），拒绝向 `SS` 加载空选择子或当前 `CS` 时直接以当前现场经 `Wow64RaiseException(-1, rec)` 抛 `STATUS_ACCESS_VIOLATION`，合法加载则提交选择子、按 32 位推进 `EIP += length` / `ESP += pop_bytes` 并在目标为 `FS` 时同步刷新 TEB32 基址。`BTCpuProcessInit` 同样通过 `core/src/env.rs` 解析 `ASL_XTA64_TSO`/`ASL_XTA64_DISABLE_AVX`（非法值返回 `STATUS_INVALID_PARAMETER`）；32 位特性回报清除 `SEP` 与 `CMPXCHG16B`，`PF_XSAVE_ENABLED`/`PF_AVX`/`PF_AVX2` 与 `CPU_FEATURE_XSAVE` 受 `!ASL_XTA64_DISABLE_AVX` 门控 |

---

## SMC 与内存通知矩阵

Windows 程序（例如 JIT 引擎或加壳程序）在动态改写代码后会调通知回调要求仿真器刷新指令缓存。两个 DLL 统一通过 `xta64::flush_icache_range` 按 `CTR_EL0` 缓存行宽发射 `DC CVAU → DSB ISH → IC IVAU → DSB ISH + ISB`，直接触发 `shim` 的全 ISA 代码缓存失效。但回调必须严格区分两类场景——对可读可执行页主动发失效指令，而对释放或解映射的页则有意留空（对未映射或不可读页执行 `DC CVAU` 会触发 `SIGSEGV`，它们的缓存回收由 Sentry 的 `HostMemory` 自动驱动）：

| ARM64EC 回调 | WoW64 回调 | 行为与前提条件 |
|---|---|---|
| `BTCpu64FlushInstructionCache`、`FlushInstructionCacheHeavy` | `BTCpuFlushInstructionCache2`、`BTCpuFlushInstructionCacheHeavy` | 始终按 `CTR_EL0` 发射 `DC CVAU + IC IVAU` |
| `BTCpu64NotifyMemoryDirty` | `BTCpuNotifyMemoryDirty` | 始终发射 `DC CVAU + IC IVAU` |
| `BTCpu64NotifyReadFile` | `BTCpuNotifyReadFile` | 仅当 `after != 0 && status >= 0` 时发射 |
| `NotifyMapViewOfSection` | `BTCpuNotifyMapViewOfSection` | 仅当 `is_readable_exec_protect(protect)` 为真时发射 |
| `NotifyMemoryAlloc` | `BTCpuNotifyMemoryAlloc` | 仅当 `after != 0 && status >= 0 && (alloc_type & MEM_COMMIT) != 0 && is_readable_exec_protect(protect)` 时发射 |
| `NotifyMemoryProtect` | `BTCpuNotifyMemoryProtect` | 仅当 `after != 0 && status >= 0 && is_readable_exec_protect(new_protect)` 时发射 |
| `NotifyMemoryFree`、`NotifyUnmapViewOfSection` | `BTCpuNotifyMemoryFree`、`BTCpuNotifyUnmapViewOfSection`、`BTCpuNotifyProcessExecuteFlagsChange` | **有意空操作（no-op）**：释放、`DECOMMIT`（`PROT_NONE`）或解除映射由 Sentry 的 `HostMemory` 自动通知 `shim` 回收缓存；对未映射或不可读页执行 `DC CVAU` 会引发 `SIGSEGV` |

`is_readable_exec_protect(protect)` 只对可读可执行且不带 `PAGE_GUARD`（`0x100`）的保护位返回真，包括 `PAGE_EXECUTE_READ`（`0x20`）、`PAGE_EXECUTE_READWRITE`（`0x40`）与 `PAGE_EXECUTE_WRITECOPY`（`0x80`），并显式排除只执行不可读的 `PAGE_EXECUTE`（`0x10`）。

---

## 零补丁 PE 工具链、`pe_audit` 与容器部署

### 构建与 `pe_audit` 门禁

无需安装 MinGW 或额外的 Windows SDK，两个 Windows PE DLL 直接复用现有 NDK 工具链和 `rustc` 交叉编译，并由二进制审计脚本守住 ABI 契约：

- **复用现有工具链**：`bazel/rules/pe.bzl` 提供 `pe_import_lib`、`pe_dll` 与 `pe_c_exe`，直接复用 NDK 内置 LLVM（`llvm-dlltool`、`lld-link`、`clang`）与官方 `rustc` Windows 目标（`arm64ec-pc-windows-msvc` / `aarch64-pc-windows-msvc`），零 MinGW 与额外 Windows SDK 依赖。
- **`pe_audit` 强制校验（`bazel/rules/pe_audit.py`）**：结合 NDK `llvm-readobj` 与二进制 PE 解析执行断言——校验有效 `MZ`/`PE32+`（`0x20b`）、`IMAGE_FILE_DLL` 置位、`AddressOfEntryPoint == 0`、目标机架构匹配（ARM64 `0xaa64`；ARM64EC `0x8664` 或 `0xa641`）、导出表与唯一来源 `.def` 文件 1:1 一致、导入表严守白名单；针对 ARM64EC 还会额外校验 `LoadConfig`（`≥ 0x148`）、CHPE v2 元数据（`Version == 2`、非空 `CodeMap` 与分派指针）以及 `RedirectionMetadata` 覆盖全部 17 个函数导出且严禁混入 3 个 `DATA` 入口。

### 容器接入与参考 Wine 11 镜像分档

两个 DLL 随 `//guest/xta64:payload` 通过 `lib/arm64-v8a/libasl.erofs.core.so` 挂到容器的 `/mnt/asl/opt/xta64/wine/` 下（原生 ARM64 Wine、DXVK 与 VKD3D-Proton 属于上层容器镜像，不进 `framework/`、`runtime/` 或 `core.erofs`）。在原生 ARM64 Wine 10/11 前缀中启用它们只需要两步：
1. 把 `/mnt/asl/opt/xta64/wine/asl.xtajit64.dll` 与 `asl.xtajit.dll` 软链到 `$WINEPREFIX/drive_c/windows/system32/`。
2. 在注册表中配置 `HKLM\Software\Microsoft\Wow64\amd64 = "asl.xtajit64.dll"` 与 `HKLM\Software\Microsoft\Wow64\x86 = "asl.xtajit.dll"`。

参考容器镜像与前缀初始化脚本位于 `tests/images/compat/wine/`（详见 [tests/images/compat/wine/README.md](../../../tests/images/compat/wine/README.md)）：基于 Ubuntu 26.04 ARM64 安装 `hangover-wine_11.16~resolute_arm64.deb`（剔除 FEX/Box64，配合 `HODLL64`/`HODLL` 与 `WINENTSYNC=1` 接入 `/dev/ntsync`），并预置 Wine Mono `11.3.0` 与 Wine Gecko `2.47.4`（同时含 `x86_64` 与 `x86`）。初始化脚本 `asl-wine-prefix-init` 会根据 `vulkaninfo` 输出自动选择 Direct3D → Vulkan 转换档位：

| 档位（`ASL_WINE_DXVK`） | 宿主 Vulkan 条件 | 启用组件 |
|---|---|---|
| `3`（默认首选） | Vulkan 1.3+ 且满足 `VK_KHR_maintenance5`/`6`、`VK_KHR_load_store_op_none`、`VK_EXT_robustness2`、`VK_EXT_depth_clip_enable`、`storageBuffer{8,16}BitAccess`、`scalarBlockLayout`、`inlineUniformBlock`、`subgroupSizeControl`、`computeFullSubgroups`、`fragmentStoresAndAtomics`、`shaderInt16`/`8`、`maxPushConstantsSize >= 256` | DXVK `3.2.1`（含并入上游的 D8VK `d3d8.dll`）+ VKD3D-Proton `3.2`（D3D12） |
| `2`（兼容降档） | Vulkan 1.3+ 但缺少上述 DXVK 3.x 必选特征（例如 Adreno 619 + Turnip 缺 `storageBuffer{8,16}BitAccess`） | DXVK `2.7.1`（含 D8VK）+ VKD3D-Proton `3.2` |
| `1`（旧版降档） | Vulkan 1.1–1.2 | DXVK `1.10.3`（关闭 VKD3D-Proton） |
| `off` | 无 Vulkan 或显式关闭图形 | 关闭 DXVK 与 VKD3D-Proton |

老游戏的 `ddraw.dll` 替代组件（D7VK 与 `cnc-ddraw` 互斥）不做全局预装，而是通过 `ASL_WINE_OVERLAY_DIR` 按游戏前缀按需叠加。完整验证套件（宿主单测 `xta64_wine_test`、`wine_probe`、`smoke_{x64,x86}` 与 `wine_stack_probe_{x64,x86}`）及执行命令见[一致性测试 — Wine 验证](../../testing/conformance.md#wine-arm64ec--wow64-仿真器验证)。
