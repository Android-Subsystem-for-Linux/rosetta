# 原生 ARM64 Wine 兼容层（ARM64EC 与 WoW64）

[文档目录](../../README.md) · [执行端总览](overview.md) · [x86 / x86_64 Linux 兼容层](x64-compat.md) · [x86 / x64 前端](x64-frontend.md) · [x64 与 Wine 验证](../../testing/x64-validation.md)

> 对应代码：`guest/xta64/wine/` · `contracts/abi/rust/shim/` · `bazel/rules/pe.bzl` · `bazel/rules/pe_audit.py`

`guest/xta64/wine/` 为容器内的原生 ARM64 Wine 10/11 提供两个无 CRT、无伴生 `.so` 的薄 Windows PE 仿真器 DLL：64 位 ARM64EC 载荷由 `asl.xtajit64.dll` 承接，32 位 WoW64 载荷由 `asl.xtajit.dll` 承接。两者不依赖 Wine unixlib，在初始化期直接经 Linux AArch64 `svc #0` 对接 [`/dev/xta64`](x64-compat.md#devxta64-执行接口) 将全部 x86 与 x64 指令交由单一 `shim` 执行引擎，实现零双重翻译。

```mermaid
flowchart TB
    W64["Windows x64 PE"] --> EC["Wine 10/11 ARM64EC"]
    EC --> DLL64["asl.xtajit64.dll（20 导出 · CHPE v2）<br/>PEB->EcCodeBitMap · EXECUTION_ENTER_PACKED"]
    W32["Windows x86 PE"] --> WOW["Wine 10/11 WoW64"]
    WOW --> DLL32["asl.xtajit.dll（23 导出 · ARM64）<br/>bopcode / unxcode · EXECUTION_ENTER"]
    DLL64 -->|"初始化 svc #0 · 热路径零 syscall"| DEV["/dev/xta64 执行映像"]
    DLL32 -->|"初始化 svc #0 · 热路径零 syscall"| DEV
    DEV <--> SHIM["shim 单一执行引擎<br/>A64 · x86 · x64"]
    SHIM <--> SENTRY["gVisor Sentry（platform/asl）"]
```

---

## 双 PE DLL 定位与导出表

两个 DLL 均采用 `#![no_std]`、`-Cpanic=abort` 与 `/NOENTRY` 构建，不链接任何 CRT 或第三方运行库；Windows/Wine 导入签名由 `bindgen` 从 `interop/wine_imports.h` 生成，全部 POD 结构体尺寸与字段偏移由 `src/abi.rs` 中的编译期 `size_of!`/`offset_of!` 断言锁死。

| 维度 | `asl.xtajit64.dll`（64 位 ARM64EC） | `asl.xtajit.dll`（32 位 WoW64） |
|---|---|---|
| 目标架构 | ARM64EC（CHPE v2 混合镜像） | ARM64（`IMAGE_FILE_MACHINE_ARM64`） |
| 导出数量 | 20 项：3 个 `DATA` 汇编入口（`ExitToX64`、`DispatchJump`、`RetToEntryThunk`）+ 17 个函数导出 | 23 项：`BTCpu*` 22 个函数导出（含 `BTCpuSuspendLocalThread`）+ `__wine_get_unix_opcode` |
| 导入白名单 | 仅 `ntdll.dll` | 仅 `ntdll.dll` 与 `wow64.dll` |
| PE 元数据 | 328 B `LoadConfig`（`_load_config_used`）、116 B CHPE v2（`__chpe_metadata`，29 字段）、`.00cfg` 分派指针与 `RedirectionMetadata` | 标准 ARM64 PE32+（含栈探测 `asm/chkstk_arm64.S`） |
| 线程私有状态 | `Arm64EcThreadState` 存于 `TEB->ChpeV2CpuAreaInfo->emulator_data[0]` | `Wow64ThreadState` 存于 `TEB->TlsSlots[WOW64_TLS_EMU]`（slot 17），不覆写 Wine 的 `WOW64_TLS_CPURESERVED`（slot 1） |
| `/dev/xta64` 模式 | `EXECUTION_ISA_X64` + `PEB->EcCodeBitMap`，经 `EXECUTION_ENTER_PACKED` 零拷贝入场 | `EXECUTION_ISA_X86`，经 `EXECUTION_ENTER` 带 `EXECUTION_VIEW_MODE_X86 \| EXECUTION_VIEW_DISABLE_DIRECT_SYSCALL` 入场 |

`src/xta64.rs` 仅在进程初始化与终止阶段使用 Linux AArch64 原始 `svc #0`（`openat`、`ioctl`、`mmap`、`close`、`munmap`）映射与释放只读执行映像，并在映射完成后立即关闭设备与映像 FD；热路径零 `svc #0`。同时，仿真器辅助读写内存与桩代码页（`alloc_rw_page`、`alloc_rx_stub_page`）统一按 16 KiB 粒度提交，在 4 KiB 与 16 KiB 宿主内核上均保持 `Uniform` 硬件直映，避免热控制结构与跳转桩落入 16 KiB 混合子页。

---

## ARM64EC 热路径、协作挂起与异常恢复

`src/arm64ec.rs` 与 `asm/arm64ec_entry.S` 实现 ARM64EC 原生代码与 x64 模拟代码之间的零拷贝跨界调度：

- **零拷贝寄存器直通**：`ExitToX64`、`RetToEntryThunk`、`DispatchJump` 与 `ExitFunctionEC` 经 `EXECUTION_ENTER_PACKED` 互调，按 ARM64EC ABI 映射直接把 GPR 换入 `x0..x15`、`XMM0..15` 原地留在 `q0..q15`，保留 TEB 寄存器 `x18`，省去 384 B 寄存器内存拷贝。
- **EntryThunk 栈对齐与多参调用**：返回 ARM64EC 且 `[x9 - 4] & 3 == 1` 时进入 `$ientry_thunk` 分支，按规范向 `x9` 传递目标地址、向 `x4` 传递栈参数基址以支持 5 参及以上调用。标准 Win64 调用（`RSP % 16 == 8`）弹出返回地址至 `lr` 并保持 `sp` 16 B 对齐；非对齐调用（`RSP % 16 == 0`）将返回地址留在栈上维持 `sp` 对齐，把 `x4` 设为 `RSP + 8`，并将 `lr` 指向 `ProcessInit` 在非 EC 页分配的 1 字节 x64 `RET` 桩（`0xC3`）。
- **用户 VA 上界与位图查验**：`ProcessInit` 经 `NtQuerySystemInformation(SystemBasicInformation)` 获取 `MaximumUserModeAddress`（封顶 `1 << 47`）并读取 `PEB->EcCodeBitMap`（`TEB + 0x60 → +0x368`）传给 `/dev/xta64`。`DispatchJump` 先核对上界再查位图，`shim` 在 x64 出口未命中时经共享桩 `INTERWORK_NATIVE_CHECK` 查同一位图（16 KiB 宿主上支持按平坦 4 KiB PTE 透明穿透落在 M2 页的位图，Uniform 下 `PTE == 0` 零额外访存），命中即零拷贝返回 `ExecutionExit::NativeTarget`。
- **协作挂起（零客体栈占用）**：`ThreadInit` 在 Wine 11.16 未分配 `ChpeV2CpuAreaInfo.SuspendDoorbell` 时将其指向 `Arm64EcThreadState.doorbell`（`ThreadTerm` 释放前清零）。`ExitFunctionEC` 退场提交前先恢复硬件 `NZCV`，再执行 `SeqCst` 序列 `stlrb InSimulation = 0 → dmb ish → ldar SuspendDoorbell`，消除 Dekker 丢挂起竞态。门铃非零时切回 `EmulatorStackBase`，将实时寄存器写入 `Arm64EcThreadState` 并经 `NtContinue` 交付挂起或 APC，不占用客体栈。EntryThunk 边界唤醒经 `arm64ec_suspend_resume_trampoline` 还原 `x9`/`x17`/`x30`/`x4`；入场期门铃由 `ExecutionStateView.doorbell` 在 `shim` 拦截返回 `Retry`。
- **原始 `SYSCALL` / `INT 0x2E` 分发**：冷退收到 `ExecutionExit::Syscall` 或 `INT 0x2E` 时先清 `InSimulation = 0`，避免客体栈守卫页扩展误入异常恢复。随后在客体栈构建 16 B 对齐 `KiExceptionFrame`（含 `ARM64_NT_CONTEXT` 与 `STATUS_EMULATION_SYSCALL` 异常记录），经 `AuxiliaryIAT`（`__imp_KiUserExceptionDispatcher`）取得原生 ARM64 `ntdll!KiUserExceptionDispatcher` 地址后切栈尾跳。
- **受保护加载窗与 SEH 异常恢复**：`ResetToConsistentState` 在 `InSimulation != 0` 时从 `Arm64EcThreadState` 导出 `ContextAmd64`（若附带合法 `CONTEXT_EX` + AVX `XSTATE` 则对称同步 YMM 高 128 位）与 `ARM64_NT_CONTEXT`。若硬件故障恰落在 `ExitFunctionEC` 读客体指令/栈的受保护窗口（`arm64ec_exit_load_start..arm64ec_exit_load_end`）内，先从实时 `native_ctx`（含 `x16 = RSP`、`x9 = RIP`、`x6 = NZCV`）还原 `Arm64EcThreadState` 再导出，确保 SEH 精确展开。
- **处理器特性回报**：`UpdateProcessorInformation` 与 `BTCpu64IsProcessorFeaturePresent` 与 `shim` 的 `CPUID` 模型保持一致：64 位报告 `SSE..SSE4.2`、`SEP`、`CMPXCHG16B` 与 `NX`，保留 Wine 预填的 `maximum_processors`，不虚报 `AVX` 或 `XSAVE`。

---

## WoW64 32 位执行与上下文同步

`src/wow64.rs` 承接 Wine 10/11 32 位 WoW64 CPU 仿真接口：

- **`bopcode` 与 `unxcode` 桩**：`BTCpuProcessInit` 在 4 GiB 以下按 16 KiB 粒度分配 `PAGE_EXECUTE_READ` 桩代码页，分别在 `+0x00`（`BTCpuGetBopCode`）与 `+0x10`（`__wine_get_unix_opcode`）写入 3 字节 `CD 2E C3`（`INT 0x2E; RET`），并打开 `EXECUTION_ISA_X86` 执行映像。
- **执行循环与分派**：`BTCpuSimulate` 在循环中置位 `state.in_simulation` 并调用 `EXECUTION_ENTER`。收到 `INT 0x2E` 时按 `PC` 分派：`bopcode` 弹出返回地址并调用 `Wow64SystemServiceEx(eax, esp + 4)`；`unxcode` 依次弹出返回地址、`handle`、`code`、`args` 并解引用 `ntdll.dll` 的 `DATA` 导出 `__wine_unix_call_dispatcher`。其他软件中断、`Breakpoint`、`DivideError`、`FloatingPoint`、`GeneralProtection` 与 `Unsupported` 映射为对应 NTSTATUS 后经 `Wow64RaiseException` 交付。
- **嵌套回调 TLS 保护与异常恢复**：`BTCpuSimulate` 入口调用 `RtlCaptureContext` 保存 ARM64 入口帧并写入 `WOW64_TLS_ENTRY_CONTEXT`（slot 18）。每次系统调用、Unix 调用或 `Wow64RaiseException` 返回后显式回写本帧指针，避免嵌套 APC 或用户回调覆盖槽位；硬件故障进入 `BTCpuResetToConsistentState` 时同步 x86 现场至 `WOW64_CONTEXT` 并恢复入口 ARM64 帧供 SEH 展开。
- **上下文读写、远端挂起与状态同步**：`BTCpuGetContext` 与 `BTCpuSetContext` 统一委托 `ntdll!NtQueryInformationThread` / `NtSetInformationThread(ThreadWow64Context)`，兼顾伪句柄与 `OpenThread` 真实句柄。`BTCpuSuspendLocalThread` 委托 `ntdll!NtSuspendThread`，并在首次运行到挂起转换（`prev == 0`）且远端线程停在 `shim` 中断返回点时经 `NtReadVirtualMemory` 读取 `WOW64_TLS_EMU` 并回写 `wineserver`。`Retry` 或系统调用返回时检查 `WOW64_CPURESERVED_FLAG_RESET_STATE`：置位则全量重载 `WOW64_CONTEXT` 并按 `TEB + WowTebOffset` 刷新 `FS` 基址，清零则在 `Retry` 时把最新现场刷回 `WOW64_CONTEXT`。收到 `SegmentLoad` 且目标为 `FS` 时同步刷新 TEB32 基址。
- **处理器特性回报**：`BTCpuUpdateProcessorInformation` 与 `BTCpuIsProcessorFeaturePresent` 按 32 位模型回报特性，清除 `SEP` 与 `CMPXCHG16B`，不虚报 `AVX`/`XSAVE`。

---

## SMC 与内存通知矩阵

两个 DLL 统一通过 `xta64::flush_icache_range` 按 `CTR_EL0` 缓存行宽发射 `DC CVAU → DSB ISH → IC IVAU → DSB ISH + ISB`，直通 `shim` 全 ISA 代码缓存失效。各回调触发条件严格区分“可读可执行页主动失效”与“释放/解映射依赖 Sentry 自动失效”：

| ARM64EC 回调 | WoW64 回调 | 行为与前提条件 |
|---|---|---|
| `BTCpu64FlushInstructionCache`、`FlushInstructionCacheHeavy` | `BTCpuFlushInstructionCache2`、`BTCpuFlushInstructionCacheHeavy` | 始终按 `CTR_EL0` 发射 `DC CVAU + IC IVAU` |
| `BTCpu64NotifyMemoryDirty` | `BTCpuNotifyMemoryDirty` | 始终发射 `DC CVAU + IC IVAU` |
| `BTCpu64NotifyReadFile` | `BTCpuNotifyReadFile` | 仅 `after != 0 && status >= 0` 时发射 `DC CVAU + IC IVAU` |
| `NotifyMapViewOfSection` | `BTCpuNotifyMapViewOfSection` | 仅 `is_readable_exec_protect(protect)` 为真时发射 `DC CVAU + IC IVAU` |
| `NotifyMemoryAlloc` | `BTCpuNotifyMemoryAlloc` | 仅 `after != 0 && status >= 0 && (alloc_type & MEM_COMMIT) != 0 && is_readable_exec_protect(protect)` 时发射 `DC CVAU + IC IVAU` |
| `NotifyMemoryProtect` | `BTCpuNotifyMemoryProtect` | 仅 `after != 0 && status >= 0 && is_readable_exec_protect(new_protect)` 时发射 `DC CVAU + IC IVAU` |
| `NotifyMemoryFree` | `BTCpuNotifyMemoryFree` | **有意空操作（no-op）**：释放或 `DECOMMIT`（`PROT_NONE`）由 Sentry `HostMemory` 自动驱动 `shim` 回收代码缓存；对未映射或不可读页执行 `DC CVAU` 会触发 `SIGSEGV` |
| `NotifyUnmapViewOfSection` | `BTCpuNotifyUnmapViewOfSection` | **有意空操作（no-op）**：解除映射由 Sentry `HostMemory` 自动驱动 `shim` 回收代码缓存 |
| — | `BTCpuNotifyProcessExecuteFlagsChange` | **有意空操作（no-op）**：页执行权限变更由 `NotifyMemoryProtect` 与 Sentry 维护 |

`is_readable_exec_protect(protect)` 仅对可读且可执行、未带 `PAGE_GUARD` 的保护位返回真，包括 `PAGE_EXECUTE_READ`（`0x20`）、`PAGE_EXECUTE_READWRITE`（`0x40`）与 `PAGE_EXECUTE_WRITECOPY`（`0x80`）。该函数显式排除纯执行 `PAGE_EXECUTE`（`0x10`）与 `PAGE_GUARD`（`0x100`），防止在不可读页上执行 `DC CVAU` 引发 `SIGSEGV`。

---

## 零补丁 PE 工具链、`pe_audit`、容器部署与验证

### 零补丁交叉构建与 `pe_audit` 门禁

- **复用现有工具链**：`bazel/rules/pe.bzl` 提供 `pe_import_lib`、`pe_dll` 与 `pe_c_exe` 三条规则。它们直接复用 NDK 内置 LLVM（`llvm-dlltool`、`lld-link`、`clang`）与官方 `rustc` Windows 目标（`arm64ec-pc-windows-msvc` 与 `aarch64-pc-windows-msvc`），零 MinGW 与额外 Windows SDK 依赖。
- **`pe_audit` 强制校验**：`bazel/rules/pe_audit.py` 在构建期结合 NDK `llvm-readobj` 与原始二进制 PE 解析，对两个 DLL 断言以下不变量：
  - 有效 `MZ`/`PE` 头、`PE32+`（`0x20b`）、`IMAGE_FILE_DLL` 置位、`AddressOfEntryPoint == 0`。
  - 目标机字段匹配（ARM64 为 `0xaa64`；ARM64EC 为 `0x8664` 或 `0xa641`）。
  - 导出表与单源 `.def` 1:1 严格一致；导入表仅允许白名单 DLL（`asl.xtajit64.dll` 仅限 `ntdll.dll`，`asl.xtajit.dll` 仅限 `ntdll.dll` 与 `wow64.dll`）。
  - ARM64EC 额外校验 `LoadConfig`（尺寸 `≥ 0x148`）、CHPE v2 元数据（`Version == 2`、非空 `CodeMap` 与分派指针）及 `RedirectionMetadata` 覆盖全部 17 个函数导出且严禁包含 3 个 `DATA` 原始入口。

### 容器部署与 Wine 注册表接入

两个通过审计的 DLL 随 `//guest/xta64:payload` 经 `//guest:core_erofs` 与 `erofs_elf_so` 封装进 `lib/arm64-v8a/libasl.erofs.core.so`，并挂至 `/mnt/asl/opt/xta64/wine/`（原生 ARM64 Wine、DXVK 与 VKD3D-Proton 归属上层容器镜像，不进 `framework/`、`runtime/` 或 `core.erofs`）。在原生 ARM64 Wine 10/11 前缀中启用：

1. 将 `/mnt/asl/opt/xta64/wine/asl.xtajit64.dll` 与 `asl.xtajit.dll` 软链至 `$WINEPREFIX/drive_c/windows/system32/`。
2. 在 Wine 注册表中设置仿真器键：
   - `HKLM\Software\Microsoft\Wow64\amd64 = "asl.xtajit64.dll"`
   - `HKLM\Software\Microsoft\Wow64\x86 = "asl.xtajit.dll"`

参考容器镜像与前缀初始化脚本位于 `tests/wine/`（详见 [tests/wine/README.md](../../../tests/wine/README.md)）：

- **Wine 本体与仿真器对接**：基于 Ubuntu 26.04 ARM64 仅安装 `hangover-wine_11.16~resolute_arm64.deb`（原生编译启用 `/dev/ntsync`，剔除 FEX/Box64），通过 `HODLL64=asl.xtajit64.dll`、`HODLL=asl.xtajit.dll`、`WINENTSYNC=1` 与上述注册表键接入 Rosetta `shim` 与 `/dev/ntsync`。
- **.NET 与 MSHTML 运行时**：预置 Wine Mono `11.3.0`（`/usr/share/wine/mono/wine-mono-11.3.0/`）与 Wine Gecko `2.47.4`（`x86_64` 与 `x86`，`/usr/share/wine/gecko/`）。
- **Direct3D → Vulkan 分档**：`asl-wine-prefix-init` 按 `vulkaninfo` 自动三档选择——Vulkan **1.3+** 且满足 `VK_KHR_maintenance5`/`6`、`VK_KHR_load_store_op_none`、`VK_EXT_robustness2`、`VK_EXT_depth_clip_enable`、`storageBuffer{8,16}BitAccess`、`scalarBlockLayout`、`inlineUniformBlock`、`subgroupSizeControl`、`computeFullSubgroups`、`fragmentStoresAndAtomics`、`shaderInt16`/`8` 与 `maxPushConstantsSize >= 256` 时启用 DXVK `3.2.1`（`3`）；Vulkan **1.3+** 但缺少上述 3.x 必选特征（如 Adreno 619 + Turnip 缺少 `storageBuffer{8,16}BitAccess`）时自动降档至 DXVK `2.7.1`（`2`，亦保留 `--dxvk 2` 显式验证），两者均含并入上游的 D8VK `d3d8.dll` 并启用 VKD3D-Proton `3.2`（D3D12）；Vulkan **1.1–1.2** 自动降档至 DXVK `1.10.3`（`1`）并关闭 VKD3D-Proton；无 Vulkan 或显式跳过图形时关闭 DXVK/VKD3D。
- **老游戏可选叠加**：D7VK 与 `cnc-ddraw` 均替换 `ddraw.dll` 且互斥，不全局预装，改为经 `ASL_WINE_OVERLAY_DIR` 按游戏前缀叠加。

### 测试与验证入口

| 目标 / 命令 | 覆盖范围 |
|---|---|
| `//guest/xta64/wine:xta64_wine_test` | 宿主单元测试：RFLAGS/NZCV、x87/FXSAVE、`ContextAmd64`/AVX `XSTATE`、`Wow64Context` 与 CPU 特性表换算 |
| `//guest/xta64/wine:wine_probe` · `bazel run --config=local //tests/device -- wine-probe` | 真机轻量 Linux A64 探针：验证 `svc #0` 挂载 `/dev/xta64`、`x18` TEB 保留、`EXECUTION_ENTER_PACKED` + `native_code_bitmap` 零拷贝 `NativeTarget`、`doorbell` 协作打断、`DC CVAU + IC IVAU` SMC 失效以及 WoW64 `FS:[0x18]`/`INT 0x2E`/`SegmentLoad` |
| `//guest/xta64/wine:smoke_x64` · `//guest/xta64/wine:smoke_x86` | 无 CRT 交叉编译的 Win32 64/32 位冒烟 PE（`guest/xta64/wine/tests/smoke_win.c`）：在原生 ARM64 Wine 容器内端到端验证 5 参 Win32 调用、VEH/SEH 故障恢复、`VirtualProtect` + `FlushInstructionCache` SMC 与 `SuspendThread`/`GetThreadContext` |
| `//tests/wine:wine_stack_probe_{x64,x86}` · `bazel run --config=local //tests/device -- wine` | 参考 Wine 11 容器端到端自检：校验 `asl.xtajit64.dll` / `asl.xtajit.dll` 加载、`/dev/ntsync` FD、`smoke_{x64,x86}.exe`、`mono_smoke_{x64,x86}.exe`、`gecko_mshtml`、`winevulkan`、DXVK（D3D9/D3D11 离屏像素回读）与 VKD3D-Proton（D3D12） |

Linux Box64/Box32 官方验收流程与设备命令见 [Box64 官方测试](../../testing/x64-validation.md)。
