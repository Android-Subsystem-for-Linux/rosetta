# guest/xta64 模块约定

本文件覆盖 x86/x64 兼容层 `guest/xta64/`（Linux ELF `linux/` 与原生 ARM64 Wine PE 仿真器 `wine/`），与[仓库约定](../../AGENTS.md)及[执行端约定](../../runtime/executor/AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 架构边界与单层执行红线

- **统一经 `/dev/xta64` 交 `shim` 单层执行**：不做双重翻译、不留解释器或 dynarec 回退。`shim`、`runtime/` 与 `framework/` 保持平台中立，绝不引入 `x64emu_t`、Box64 或 Wine/Windows 私有概念。
- **Linux ELF 兼容层（`guest/xta64/linux/`）**：基于启用 `BOX32` 的只读 `@box64_src`（仅带最小上游缺陷补丁 `box64_x64_abi_and_xcb.patch`，修两项确定性缺陷：① 64 位 `SetupInitialStack`/`callback.c`/`EmuCall`/`signals.c` System V AMD64 16 B 栈对齐；② `wrappedlibxcb_private.h` `xcb_disconnect` `vFEb`→`vFEp` 双重翻译/UAF），由 `bazel/overlays/box64.BUILD.bazel` 编排，仅保留 ELF32/64 装载器、符号解析、A64 库包装、信号与线程；不构建/链接 Box64 解释器或 dynarec，不改上游 `CMakeLists.txt`。通过 6 个强制包含头（`interop/{core,signals,bridge,sysinfo,dynarec,wrappedlibc}.h`）接线：`core.h` 在 `!is_avx_overridden` 时默认置 `box64env.avx = 2`（保留 `box64rc` 按应用覆写），并在 `LoadNeededLibs` 之前将 `/mnt/asl/opt/xta64/{x64lib,x86lib}` 追加到 `box64_ld_lib` 末尾（严格保持 `LD_LIBRARY_PATH` > `BOX64_LD_LIBRARY_PATH` > 容器库 > 兜底库，绝不经 binfmt `EnvAdd` 覆写）；`wrappedlibc.h` 配合 `-Wl,--wrap=CreateCPUInfoFile` 由 `cpuinfo.rs` 接管 `/proc/cpuinfo` 合成，与 `shim` `CPUID` 1:1 对齐（不广告未实现的 `adx`/`vaes`/`randr`，按宿主 `HWCAP` 与 `BOX64_AVX=0|1|2` 门控）；`execution.rs` 映射 `BOX64_DYNAREC_STRONGMEM`（`0..3` → `tso_mode`）与 `BOX64_AVX`（`0` → `EXECUTION_CPU_DISABLE_AVX`，`1` → `EXECUTION_CPU_DISABLE_AVX2`，`2` → 默认）；`run.rs` 在 `(*emu).flags.quitonlongjmp() == 2` 下拦截 64/32 位 `sa_restorer` `sigreturn`/`rt_sigreturn` 置 `emu->quit = 1` 以完整恢复 `xmm`/`ymm`。`core.erofs` 仅随 `@box64_src` 打包 `x64lib/*`（保留 3 条 `libmbed*.so.*` 符号链接）、`x86lib/*` 与 `licenses/box64`，绝不夹带 Box64 之外的第三方运行库。
- **原生 ARM64 Wine PE 仿真器（`guest/xta64/wine/`）**：复用 NDK LLVM（`lld-link`/`llvm-dlltool`/`llvm-readobj`）与 `rustc` Windows 目标交叉构建两份无 CRT 薄 PE DLL——`asl.xtajit64.dll`（ARM64EC，CHPE v2）与 `asl.xtajit.dll`（WoW64），直发 AArch64 `svc #0` 对接 `/dev/xta64`（热路径零 `svc #0`）。两份 DLL 使用默认 `Native` NaN/Round 经 `CachePool` 命中 L2 `SHC3`，通过纯 `no_std` UTF-16LE PEB 环境块解析器（`core/src/env.rs`）读取 `ASL_XTA64_TSO=0..3`（未设置时查 `KUSER_SHARED_DATA+0x274+45` `FEAT_LRCPC` 选 `ScalarTso(2)` 或 `StoreRelease(1)`）与 `ASL_XTA64_DISABLE_AVX=0|1`（非法值返回 `STATUS_INVALID_PARAMETER`，零静默回退）；ARM64EC 传递 4 KiB 对齐 `native_code_va_limit` 与 `EXECUTION_VIEW_VOLATILE_YMM`，两份 DLL 按 Wine 11.16 位定义回报 `PF_*` 与 `CPU_FEATURE_XSAVE`（受 `!disable_avx` 门控）。

## 契约生成与产物门禁

- `/dev/xta64` ABI 单源位于 `contracts/abi/rust/shim`（16 KiB 执行映像、1064 B 零值默认 `ExecutionConfig`、`//tools/xta64-bindings` 派生 C 头、`//tools/abi-codegen` 派生 Go 常量）；Box64/Wine 导入由 `bindgen` 生成（禁 `windows-sys` `raw-dylib` 与手写 `extern`），POD 布局由 `offset_of!`/`size_of!` 静态锁死，导出给 Box64 的 C 符号经 `cbindgen` 核对。
- `boot` 须过 `guest_elf_audit`（`PT_INTERP=/mnt/asl/opt/glibc/lib/ld-linux-aarch64.so.1`、零 `DT_RUNPATH`/`libc++`）；两份 DLL 须过 `pe_audit`（严格 `ntdll.dll`/`wow64.dll` 白名单与 `.def` 1:1 导出）；随 `//guest:core_erofs` 打入 `libasl.erofs.core.so`。

## 验证命令

```sh
bazel test --build_tests_only //guest/xta64/... //tests/fex_asm:inst_count_test //tests/fex_asm:fex_asm_harness
bazel run --config=local //tests/device -- box64 --arch all --serial <序列号>
bazel run --config=local //tests/device -- nodejs-x64 --serial <序列号>
bazel run --config=local //tests/device -- tso-litmus --serial <序列号>
bazel run --config=local //tests/device -- wine --serial <序列号>
```
