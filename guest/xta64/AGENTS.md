# guest/xta64 模块约定

本文件覆盖 x86/x64 兼容层 `guest/xta64/`（Linux ELF `linux/` 与原生 ARM64 Wine PE 仿真器 `wine/`），与[仓库约定](../../AGENTS.md)及[执行端约定](../../runtime/executor/AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 架构边界与单层执行红线

- **统一经 `/dev/xta64` 交 `shim` 单层执行**：不做双重翻译、不留解释器或 dynarec 回退。`shim`、`runtime/` 与 `framework/` 保持平台中立，绝不引入 `x64emu_t`、Box64 或 Wine/Windows 私有概念。
- **Linux ELF 兼容层（`guest/xta64/linux/`）**：基于启用 `BOX32` 的只读 `@box64_src`（仅带最小上游缺陷补丁 `box64_x64_abi_and_xcb.patch`，修两项确定性缺陷：① 64 位 `SetupInitialStack`/`callback.c`/`EmuCall`/`signals.c` System V AMD64 16 B 栈对齐；② `wrappedlibxcb_private.h` `xcb_disconnect` `vFEb`→`vFEp` 双重翻译/UAF），由 `bazel/overlays/box64.BUILD.bazel` 编排，仅保留 ELF32/64 装载器、符号解析、A64 库包装、信号与线程；不构建/链接 Box64 解释器或 dynarec，不改上游 `CMakeLists.txt`。
- **原生 ARM64 Wine PE 仿真器（`guest/xta64/wine/`）**：复用 NDK LLVM（`lld-link`/`llvm-dlltool`/`llvm-readobj`）与 `rustc` Windows 目标交叉构建两份无 CRT 薄 PE DLL——`asl.xtajit64.dll`（ARM64EC，CHPE v2）与 `asl.xtajit.dll`（WoW64），直发 AArch64 `svc #0` 对接 `/dev/xta64`（热路径零 `svc #0`）。

## 契约生成与产物门禁

- `/dev/xta64` ABI 单源位于 `contracts/abi/rust/shim`（`//tools/xta64-bindings` 派生 C 头、`//tools/abi-codegen` 派生 Go 常量）；Box64/Wine 导入由 `bindgen` 生成（禁 `windows-sys` `raw-dylib` 与手写 `extern`），POD 布局由 `offset_of!`/`size_of!` 静态锁死，导出给 Box64 的 C 符号经 `cbindgen` 核对。
- `boot` 须过 `guest_elf_audit`（`PT_INTERP=/mnt/asl/opt/glibc/lib/ld-linux-aarch64.so.1`、零 `DT_RUNPATH`/`libc++`）；两份 DLL 须过 `pe_audit`（严格 `ntdll.dll`/`wow64.dll` 白名单与 `.def` 1:1 导出）；随 `//guest:core_erofs` 打入 `libasl.erofs.core.so`。

## 验证命令

```sh
bazel run --config=local //tests/device -- box64 --arch all --serial <序列号>
```
