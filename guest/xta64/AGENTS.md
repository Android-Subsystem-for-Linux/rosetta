# xta64 的约定

本文件是 x86/x64 兼容层 `guest/xta64/`（`xta64` 意为 **X86/X64 to A64**）的模块规则，与[仓库约定](../../AGENTS.md)和 [runtime/executor 的约定](../../runtime/executor/AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

- **xta64 的兼容层可以且应当由启用 `BOX32` 的 Box64 源码构建**：保留其 ELF32/ELF64 装载器、动态符号解析、A64 库 wrapping（`wrapped` 与 `wrapped32`）、ABI、回调、信号（`signals.c` 与 `signal32.c`）和线程实现；不构建或链接 Box64 的解释器、dynarec 或私有执行入口。xta64 自己的逻辑用 Rust 实现，由 `bazel/overlays/box64.BUILD.bazel` 与 `guest/xta64/BUILD.bazel` 直接编排只读 `@box64_src` 归档源码与宏定义（不依赖或修改上游 `CMakeLists.txt`）。
- xta64 经 `/dev/xta64` 的执行映像入口把所有 x86/x64 执行交给 shim，Box64 的 `Run` 只在这个入口上实现，不作为 shim 的回退。shim 只认识公开的执行接口，不识别 `x64emu_t`、Box64 的 bridge 布局或程序名。
- 原版 Box64 源码由 `@box64_src`（`MODULE.bazel` 的 `remote_deps.archive`）零补丁只读提供，完整原版仍用于功能与性能对照，不得关闭功能、缩减输入或静默回退。
- 跨语言接口由生成器从契约源派生：`/dev/xta64` 的执行接口只在 `contracts/abi/rust/shim/src/lib.rs`（`asl-abi-shim`）定义，C 头文件由 `//tools/xta64-bindings` 派生、Go 常量由 `//tools/abi-codegen` 派生并在 Bazel 输出树中消费；兼容层私有结构与公开状态的对应由 xta64 的 Rust 编译期断言保证；Box64/Box32 的类型与函数由 bindgen 从真实头文件和翻译单元生成，Rust 导出给 Box64 的 C 符号由 cbindgen 生成并在 Box64 的编译单元里核对；信号包装（含 `my32_sigactionhandler`）的签名由 interop 头与 bindgen 从定义生成的同名 C 函数共同约束；不手写第二份 FFI 结构或导入表。
- 最终 `boot` ELF 由链接器直接写入 `PT_INTERP=/mnt/asl/opt/glibc/lib/ld-linux-aarch64.so.1` 与 `DT_RPATH`，经 `guest_elf_audit` 硬断言无 `DT_RUNPATH` 且零 `libc++.so*`/`libc++abi.so*` 依赖，由 `//guest/xta64:payload` 打包至 APK `assets/core.erofs` 的 `opt/xta64/boot`。
- 验收使用与当前 Box64 成品对应的官方 64 位（34 项）与 32 位（24 项）测试集（`bazel run --config=local //tests/device -- box64 --arch all --serial <序列号>`），见[仓库约定的测试与验收](../../AGENTS.md#5-测试与验收)。
