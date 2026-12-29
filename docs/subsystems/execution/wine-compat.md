# 原生 ARM64 Wine 兼容层（ARM64EC 与 WoW64）

[文档目录](../../README.md) · [执行端总览](overview.md) · [x86 / x86_64 兼容层](x64-compat.md) · [x86 / x64 前端](x64-frontend.md) · [Wine 验证](../../testing/conformance.md#wine-arm64ec--wow64-仿真器验证) · [术语表](../../guide/glossary.md)

> 对应代码：`guest/xta64/wine/` · `contracts/abi/rust/shim/` · `bazel/rules/pe.bzl` · `bazel/rules/pe_audit.py` · `tests/wine/`

`guest/xta64/wine/` 为容器内的原生 ARM64 Wine 10/11 提供两个无 CRT、无伴生 `.so` 的薄 Windows PE 仿真器 DLL：64 位 ARM64EC 载荷由 `asl.xtajit64.dll` 承接，32 位 WoW64 载荷由 `asl.xtajit.dll` 承接。两者不依赖 Wine unixlib，仅在进程初始化与终止期经 Linux AArch64 `svc #0` 对接 [`/dev/xta64`](x64-compat.md#devxta64-执行接口) 将全部 x86 与 x64 指令交由单一 `shim` 执行引擎，热路径零 `svc #0`、零双重翻译。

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

两个 DLL 均以 `#![no_std]`、`-Cpanic=abort` 与 `/NOENTRY` 构建，不链接任何 CRT 或第三方运行库；源码按单 crate 单目录拆为平级子包 `core/`（`xta64_wine`）、`xtajit64/`（`asl_xtajit64`）与 `xtajit/`（`asl_xtajit`）；Windows/Wine 导入签名由 `bindgen` 从 `core/interop/wine_imports.h` 生成，全部 POD 结构体尺寸与偏移由 `core/src/abi.rs` 编译期 `size_of!`/`offset_of!` 断言锁死。

| 维度 | `asl.xtajit64.dll`（64 位 ARM64EC） | `asl.xtajit.dll`（32 位 WoW64） |
|---|---|---|
| 目标架构 | ARM64EC（CHPE v2 混合镜像） | ARM64（`IMAGE_FILE_MACHINE_ARM64`） |
| 导出数量 | 20 项：3 个 `DATA` 汇编入口（`ExitToX64`、`DispatchJump`、`RetToEntryThunk`）+ 17 个函数导出 | 23 项：22 个 `BTCpu*` 函数导出（含 `BTCpuSuspendLocalThread`）+ `__wine_get_unix_opcode` |
| 导入白名单 | 仅 `ntdll.dll` | 仅 `ntdll.dll` 与 `wow64.dll` |
| PE 元数据 | 328 B `LoadConfig`（`_load_config_used`）、116 B CHPE v2（`__chpe_metadata`，29 字段）、`.00cfg` 分派指针与 `RedirectionMetadata` | 标准 ARM64 PE32+（含栈探测 `xtajit/asm/chkstk_arm64.S`） |
| 线程私有状态 | `Arm64EcThreadState` 存于 `TEB->ChpeV2CpuAreaInfo->emulator_data[0]` | `Wow64ThreadState` 存于 `TEB->TlsSlots[WOW64_TLS_EMU]`（slot 17），不覆写 Wine 的 `WOW64_TLS_CPURESERVED`（slot 1） |
| `/dev/xta64` 模式 | `EXECUTION_ISA_X64` + `PEB->EcCodeBitMap`，经 `EXECUTION_ENTER_PACKED` 零拷贝入场 | `EXECUTION_ISA_X86`，经 `EXECUTION_ENTER` 带 `MODE_X86 \| DISABLE_DIRECT_SYSCALL` 入场 |

`core/src/xta64.rs` 仅在进程初始化与终止期使用原始 `svc #0`（`openat`/`ioctl`/`mmap`/`close`/`munmap`）管理只读执行映像并立即关闭 FD。辅助读写内存与桩代码页（`alloc_rw_page`、`alloc_rx_stub_page`）统一按 16 KiB 提交，在 4 KiB 与 16 KiB 宿主上均保持 `Uniform` 直映（见[双宿主页虚拟化](subpage-virtualization.md#layer-3-dbt-soft-mmu-与故障恢复)）。

---

## ARM64EC 热路径、协作挂起与异常恢复

`xtajit64/src/lib.rs` 与 `xtajit64/asm/arm64ec_entry.S` 实现 ARM64EC 原生代码与 x64 模拟代码之间的零拷贝跨界调度与零客体栈占用挂起：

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
| 零拷贝寄存器直通 | `ExitToX64`、`RetToEntryThunk`、`DispatchJump` 与 `ExitFunctionEC` 经 `EXECUTION_ENTER_PACKED` 互调，按 ARM64EC ABI 将 GPR 换入 `x0..x15`、`XMM0..15` 留在 `q0..q15`，保留 TEB 寄存器 `x18`，省去 384 B 寄存器拷贝 |
| EntryThunk 栈对齐与多参 | 返回 ARM64EC 且 `[x9 - 4] & 3 == 1` 时进入 `$ientry_thunk` 分支，向 `x9` 传目标地址、向 `x4` 传栈参数基址支持 5+ 参调用。标准 Win64 调用（`RSP % 16 == 8`）弹出返回地址至 `lr` 保 `sp` 16 B 对齐；非对齐调用（`RSP % 16 == 0`）留返回地址在栈上，设 `x4 = RSP + 8` 并将 `lr` 指向 `ProcessInit` 在非 EC 页分配的 1 B x64 `RET` 桩（`0xC3`） |
| 用户 VA 上界与位图查验 | `ProcessInit` 经 `NtQuerySystemInformation(SystemBasicInformation)` 获取 `MaximumUserModeAddress`（封顶 `1 << 47`）并读取 `PEB->EcCodeBitMap`（`TEB + 0x60 → +0x368`）传给 `/dev/xta64`。`DispatchJump` 先核对上界再查位图；`shim` 出口经 `INTERWORK_NATIVE_CHECK` 查同一位图（16 KiB M2 穿透见[双宿主页虚拟化](subpage-virtualization.md#layer-2-executor-子页内存与别名池)） |
| 协作挂起（Dekker 序列） | `ThreadInit` 在 Wine 未分配 `ChpeV2CpuAreaInfo.SuspendDoorbell` 时指向 `Arm64EcThreadState.doorbell`（`ThreadTerm` 清零）。`ExitFunctionEC` 退场先恢复硬件 `NZCV`，再以 `SeqCst` 顺序执行 `stlrb InSimulation = 0 → dmb ish → ldar SuspendDoorbell` 消除丢挂起竞态；门铃非零时切回 `EmulatorStackBase` 经 `NtContinue` 交付挂起或 APC（不占客体栈），EntryThunk 唤醒经 `arm64ec_suspend_resume_trampoline` 还原 `x9`/`x17`/`x30`/`x4` |
| 原始 `SYSCALL` / `INT 0x2E` | 收到 `Syscall` 或 `INT 0x2E` 时先清 `InSimulation = 0`（防客体栈守卫页扩展误入异常恢复），在客体栈构造 16 B 对齐 `KiExceptionFrame`（含 `ARM64_NT_CONTEXT` 与 `STATUS_EMULATION_SYSCALL`），经 `AuxiliaryIAT` 尾跳原生 `ntdll!KiUserExceptionDispatcher` |
| 受保护加载窗与 SEH | `ResetToConsistentState` 在 `InSimulation != 0` 时从 `Arm64EcThreadState` 导出 `ContextAmd64`（带合法 `CONTEXT_EX` + AVX `XSTATE` 时对称同步 YMM 高 128 位）与 `ARM64_NT_CONTEXT`。若故障落在 `ExitFunctionEC` 读客体指令/栈的受保护窗口（`arm64ec_exit_load_start..end`），先从实时 `native_ctx`（`x16=RSP`、`x9=RIP`、`x6=NZCV`）还原状态再导出 |
| 处理器特性回报 | `UpdateProcessorInformation` 与 `BTCpu64IsProcessorFeaturePresent` 对齐 `shim` [`CPUID` 模型](x64-frontend.md#系统与-x87fp-状态指令)：报告 `SSE..SSE4.2`、`SEP`、`CMPXCHG16B`、`NX`，保留 Wine 预填的 `maximum_processors`，不虚报 `AVX`/`XSAVE` |

---

## WoW64 32 位执行与上下文同步

`xtajit/src/lib.rs` 承接 Wine 10/11 32 位 WoW64 CPU 仿真接口：

| 机制 | 设计契约与不变量 |
|---|---|
| `bopcode` 与 `unxcode` 桩 | `BTCpuProcessInit` 在 4 GiB 以下按 16 KiB 粒度分配 `PAGE_EXECUTE_READ` 桩页，于 `+0x00`（`BTCpuGetBopCode`）与 `+0x10`（`__wine_get_unix_opcode`）写入 3 B `CD 2E C3`（`INT 0x2E; RET`），打开 `EXECUTION_ISA_X86` 执行映像 |
| 执行循环与分派 | `BTCpuSimulate` 置位 `state.in_simulation` 并调用 `EXECUTION_ENTER`。收到 `INT 0x2E` 按 `PC` 分派：`bopcode` 弹出返回地址并调 `Wow64SystemServiceEx(eax, esp + 4)`；`unxcode` 依次弹出返回地址、`handle`、`code`、`args` 并解引用 `ntdll.dll` 的 `DATA` 导出 `__wine_unix_call_dispatcher`。其余中断与异常映射为 NTSTATUS 经 `Wow64RaiseException` 交付 |
| 嵌套回调 TLS 保护与 SEH | `BTCpuSimulate` 入口调用 `RtlCaptureContext` 保存 ARM64 入口帧至 `WOW64_TLS_ENTRY_CONTEXT`（slot 18），每次系统调用、Unix 调用或异常返回后显式回写本帧指针防嵌套 APC/回调覆写；硬件故障进入 `BTCpuResetToConsistentState` 时同步 x86 现场至 `WOW64_CONTEXT` 并恢复入口 ARM64 帧 |
| 上下文读写与远端挂起 | `BTCpuGetContext` / `BTCpuSetContext` 统一委托 `ntdll!NtQueryInformationThread` / `NtSetInformationThread(ThreadWow64Context)`（兼顾伪句柄与真实句柄）。`BTCpuSuspendLocalThread` 委托 `NtSuspendThread`，首次运行转挂起（`prev == 0`）且远端停在 `shim` 中断返回点时经 `NtReadVirtualMemory` 读 `WOW64_TLS_EMU` 回写 `wineserver` |
| 状态同步与特性回报 | `Retry` 或系统调用返回时检查 `WOW64_CPURESERVED_FLAG_RESET_STATE`：置位则重载 `WOW64_CONTEXT` 并按 `TEB + WowTebOffset` 刷新 `FS` 基址，清零则在 `Retry` 时刷回最新现场；`SegmentLoad` 目标为 `FS` 时同步刷新 TEB32 基址。32 位特性回报清除 `SEP` 与 `CMPXCHG16B`，不虚报 `AVX`/`XSAVE` |

---

## SMC 与内存通知矩阵

两个 DLL 统一经 `xta64::flush_icache_range` 按 `CTR_EL0` 缓存行宽发射 `DC CVAU → DSB ISH → IC IVAU → DSB ISH + ISB`，直通 `shim` 全 ISA 代码缓存失效。回调严格区分“可读可执行页主动失效”与“释放/解映射交由 Sentry 自动失效”：

| ARM64EC 回调 | WoW64 回调 | 行为与前提条件 |
|---|---|---|
| `BTCpu64FlushInstructionCache`、`FlushInstructionCacheHeavy` | `BTCpuFlushInstructionCache2`、`BTCpuFlushInstructionCacheHeavy` | 始终按 `CTR_EL0` 发射 `DC CVAU + IC IVAU` |
| `BTCpu64NotifyMemoryDirty` | `BTCpuNotifyMemoryDirty` | 始终发射 `DC CVAU + IC IVAU` |
| `BTCpu64NotifyReadFile` | `BTCpuNotifyReadFile` | 仅 `after != 0 && status >= 0` 时发射 |
| `NotifyMapViewOfSection` | `BTCpuNotifyMapViewOfSection` | 仅 `is_readable_exec_protect(protect)` 为真时发射 |
| `NotifyMemoryAlloc` | `BTCpuNotifyMemoryAlloc` | 仅 `after != 0 && status >= 0 && (alloc_type & MEM_COMMIT) != 0 && is_readable_exec_protect(protect)` 时发射 |
| `NotifyMemoryProtect` | `BTCpuNotifyMemoryProtect` | 仅 `after != 0 && status >= 0 && is_readable_exec_protect(new_protect)` 时发射 |
| `NotifyMemoryFree`、`NotifyUnmapViewOfSection` | `BTCpuNotifyMemoryFree`、`BTCpuNotifyUnmapViewOfSection`、`BTCpuNotifyProcessExecuteFlagsChange` | **有意空操作（no-op）**：释放、`DECOMMIT`（`PROT_NONE`）或解除映射由 Sentry `HostMemory` 自动驱动 `shim` 回收缓存；对未映射或不可读页执行 `DC CVAU` 会触发 `SIGSEGV` |

`is_readable_exec_protect(protect)` 仅对可读可执行且无 `PAGE_GUARD`（`0x100`）的保护位返回真：`PAGE_EXECUTE_READ`（`0x20`）、`PAGE_EXECUTE_READWRITE`（`0x40`）与 `PAGE_EXECUTE_WRITECOPY`（`0x80`），显式排除纯执行 `PAGE_EXECUTE`（`0x10`）。

---

## 零补丁 PE 工具链、`pe_audit` 与容器部署

### 构建与 `pe_audit` 门禁

- **复用现有工具链**：`bazel/rules/pe.bzl` 提供 `pe_import_lib`、`pe_dll` 与 `pe_c_exe`，直接复用 NDK 内置 LLVM（`llvm-dlltool`、`lld-link`、`clang`）与官方 `rustc` Windows 目标（`arm64ec-pc-windows-msvc` / `aarch64-pc-windows-msvc`），零 MinGW 与额外 Windows SDK 依赖。
- **`pe_audit` 强制校验（`bazel/rules/pe_audit.py`）**：结合 NDK `llvm-readobj` 与二进制 PE 解析断言——有效 `MZ`/`PE32+`（`0x20b`）、`IMAGE_FILE_DLL` 置位、`AddressOfEntryPoint == 0`、目标机匹配（ARM64 `0xaa64`；ARM64EC `0x8664` 或 `0xa641`）、导出表与单源 `.def` 1:1 一致、导入表严守白名单；ARM64EC 另校验 `LoadConfig`（`≥ 0x148`）、CHPE v2 元数据（`Version == 2`、非空 `CodeMap` 与分派指针）及 `RedirectionMetadata` 覆盖全部 17 个函数导出且严禁含 3 个 `DATA` 入口。

### 容器接入与参考 Wine 11 镜像分档

两个 DLL 随 `//guest/xta64:payload` 经 `lib/arm64-v8a/libasl.erofs.core.so` 挂至 `/mnt/asl/opt/xta64/wine/`（原生 ARM64 Wine、DXVK 与 VKD3D-Proton 属上层容器镜像，不进 `framework/`、`runtime/` 或 `core.erofs`）。在原生 ARM64 Wine 10/11 前缀中启用只需两步：
1. 将 `/mnt/asl/opt/xta64/wine/asl.xtajit64.dll` 与 `asl.xtajit.dll` 软链至 `$WINEPREFIX/drive_c/windows/system32/`。
2. 在注册表配置 `HKLM\Software\Microsoft\Wow64\amd64 = "asl.xtajit64.dll"` 与 `HKLM\Software\Microsoft\Wow64\x86 = "asl.xtajit.dll"`。

参考容器镜像与前缀初始化脚本位于 `tests/wine/`（详见 [tests/wine/README.md](../../../tests/wine/README.md)）：基于 Ubuntu 26.04 ARM64 安装 `hangover-wine_11.16~resolute_arm64.deb`（剔除 FEX/Box64，配合 `HODLL64`/`HODLL` 与 `WINENTSYNC=1` 接入 `/dev/ntsync`），预置 Wine Mono `11.3.0` 与 Wine Gecko `2.47.4`（`x86_64` 与 `x86`）。`asl-wine-prefix-init` 按 `vulkaninfo` 自动选择 Direct3D → Vulkan 档位：

| 档位（`ASL_WINE_DXVK`） | 宿主 Vulkan 条件 | 启用组件 |
|---|---|---|
| `3`（默认首选） | Vulkan 1.3+ 且满足 `VK_KHR_maintenance5`/`6`、`VK_KHR_load_store_op_none`、`VK_EXT_robustness2`、`VK_EXT_depth_clip_enable`、`storageBuffer{8,16}BitAccess`、`scalarBlockLayout`、`inlineUniformBlock`、`subgroupSizeControl`、`computeFullSubgroups`、`fragmentStoresAndAtomics`、`shaderInt16`/`8`、`maxPushConstantsSize >= 256` | DXVK `3.2.1`（含并入上游的 D8VK `d3d8.dll`）+ VKD3D-Proton `3.2`（D3D12） |
| `2`（兼容降档） | Vulkan 1.3+ 但缺少上述 DXVK 3.x 必选特征（如 Adreno 619 + Turnip 缺 `storageBuffer{8,16}BitAccess`） | DXVK `2.7.1`（含 D8VK）+ VKD3D-Proton `3.2` |
| `1`（旧版降档） | Vulkan 1.1–1.2 | DXVK `1.10.3`（关闭 VKD3D-Proton） |
| `off` | 无 Vulkan 或显式关闭图形 | 关闭 DXVK 与 VKD3D-Proton |

老游戏 `ddraw.dll` 替代组件（D7VK 与 `cnc-ddraw` 互斥）不全局预装，改为经 `ASL_WINE_OVERLAY_DIR` 按游戏前缀叠加。完整验证套件（宿主单测 `xta64_wine_test`、`wine_probe`、`smoke_{x64,x86}` 与 `wine_stack_probe_{x64,x86}`）及执行命令见[一致性测试 — Wine 验证](../../testing/conformance.md#wine-arm64ec--wow64-仿真器验证)。
