# xta64 的约定

本文件是 x64 兼容层 `xta64/` 的模块规则，与[仓库约定](../AGENTS.md)和 [shim 的约定](../shim/AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

- **xta64 的兼容层可以且应当由 Box64 源码构建**：保留其 ELF 装载器、动态符号解析、A64 库 wrapping、ABI、回调、信号和线程实现；不构建或链接 Box64 的解释器、dynarec 或私有执行入口。xta64 自己的逻辑用 Rust 实现，Box64 的源码清单、宏与链接设置仍只由它的 CMakeLists 维护。
- xta64 经 `/dev/shim` 的执行映像入口把所有 x64 执行交给 shim，Box64 的 `Run` 只在这个入口上实现，不作为 shim 的回退。shim 只认识公开的执行接口，不识别 `x64emu_t`、Box64 的 bridge 布局或程序名。
- 原版 Box64 子模块保持只读，完整原版仍用于功能与性能对照，不得关闭功能、缩减输入或静默回退。
- 跨语言接口由生成器从契约源派生：`/dev/shim` 的执行接口只在 `shim/abi/src/lib.rs` 定义，C 头文件与 Go 常量由它生成；兼容层私有结构与公开状态的对应由 xta64 的 Rust 编译期断言保证；Box64 的类型与函数由 bindgen 从真实头文件和翻译单元生成，Rust 导出给 Box64 的 C 符号由 cbindgen 生成并在 Box64 的编译单元里核对；信号包装的签名由 interop 头与 bindgen 从定义生成的同名 C 函数共同约束；不手写第二份 FFI 结构或导入表。
- 验收使用与当前 Box64 成品对应的官方测试集，见[仓库约定的测试与验收](../AGENTS.md#5-测试与验收)。
