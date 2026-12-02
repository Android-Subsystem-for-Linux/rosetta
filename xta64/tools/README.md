# xta64 构建与设备工具

设计见 [xta64 与跨 ISA 调用](../../docs/x64/xta64.md)。xta64 是顶层 Rust crate，与 shim 同属根 Cargo workspace；Box64 兼容层由 Box64 自己的 CMakeLists 构建，Rust 构建驱动 [xta64-build](xta64-build) 负责复制只读源码、生成绑定和最终链接。设备命令统一经 `./gradlew device --args=...` 运行，通用参数与规则见 [shim/tools](../../shim/tools/README.md)；设备规则（串行、不在容器或 baseline 运行时实验）见[测试](../../docs/testing/overview.md)。

产品构建里由 `:xta64:payload` 构建 `boot`，`:sysroot:payload` 提供公共 AArch64 glibc 闭包，`:core:stageRuntimeAssets` 把两者分别放到 `core/assets/files/mnt/xta64/` 与 `core/assets/files/mnt/sysroot/`，`qualityCheck` 的 `:xta64:clippy` 检查同一 crate。所需 CMake/Ninja、libclang（随 NDK 提供）与 Zig 0.16.0（优先本机，否则由工具链自动缓存）均由 Gradle 提供，不再依赖宿主 `patchelf`。`boot` 由 Rust 静态库（`loader` feature）与 Box64 的 `mainobj` 按 Box64 CMakeLists 导出的链接设置经 Zig 的 clang 驱动链接；Box64 的 C `main` 保持为进程入口，链接后由 `xta64-build` 就地写入 guest 动态链接器与 `DT_RPATH`。`xta64_floating_test` 是普通 Rust bin，只链接转换函数并使用普通 A64 Linux 解释器。

| 命令 | 内容 |
|---|---|
| `./gradlew device --args='floating -serial SERIAL'` | 按 loader 的 glibc 编译条件构建 Rust 探针 `xta64/tests/device/floating_test.rs`，经 Hosted 路径核对 x87/MMX 转换的编码、舍入、80 位缓存与 MMX |
| `./gradlew device --args='x64-inputs -output DIR [-manifest FILE]'` | 构建 `boot` 与原始 x64 测试输入的 rootfs，见下文 |

## 静态与动态启动纵切片

先构建 Box64 兼容层加执行入口的动态 A64 glibc `boot` 与原始 x64 测试输入，再用普通 Hosted rootfs/execve 路径运行。A64 运行库只放在 `/mnt/asl/sysroot/lib/`，不复制 x64 运行库：

```bash
./gradlew device --args='x64-inputs -output tests/build/xta64'
./gradlew device --args='hosted -serial SERIAL -mask MASK -rootfs tests/build/xta64/rootfs -- /boot /dynamic'
```

把最后的 `/dynamic` 依次换成 `/guest`、`/bss`、`/smc`、`/brk`、`/clone-stack`、`/signal-ymm` 运行其余输入。`/boot` 是加载器，`/dynamic` 是 Box64 原版动态 `test01`，预期退出 0 并输出 `Hello x86_64 World!`；`/guest` 预期退出 37 并输出 `xta64 static write: ok`；`/bss` 预期退出 38 并输出 `xta64 bss write: ok`；`/smc` 预期退出 0；`/brk` 用于诊断 program break 与 ELF 尾页的兼容差异，当前不能记为通过；`/clone-stack` 的普通 clone 自定义栈已通过；clone3 当前由 Box64 返回 ENOSYS，不能记为通过。`/signal-ymm` 在 shim 与原版 Box64 解释器对照中均失败，保留为诊断输入，不记为信号验收。

xta64 使用 Box64 的装载、A64 库 wrapping 和 Linux ABI 兼容层，shim 负责全部 x64/A64 指令执行。产品 binfmt 的 `xta64` 规则把 x86_64 ELF 交给它执行（`core/pkg/sentry/boot/system_formats_arm64.go`），资源随 APK 发布在 `core/assets/files/mnt/xta64/`。官方测试的产物与结果见[验收结果](../../docs/results/acceptance.md#box64-官方测试)；完整普通软件、信号、回调、线程和生命周期仍未验收。

## Box64 官方测试

原版 CTest 的清单由 CMake 直接从 Box64 的 CMakeLists 求值得出（`box64 -list` 只写清单、不连设备），suite 命令按同一清单和参考输出经 Hosted 路径串行执行：

```bash
./gradlew device --args='box64 -list -report tests/build/box64-manifest'
./gradlew device --args='x64-inputs -output tests/build/xta64-suite -manifest tests/build/box64-manifest/manifest.json'
./gradlew device --args='box64-suite -serial SERIAL -manifest tests/build/box64-manifest/manifest.json -rootfs tests/build/xta64-suite/rootfs'
```

经已安装 APK 与 Mac runsc 运行同一套测试用 `./gradlew device --args='box64 -serial SERIAL'`，见 [Box64 官方测试](../../docs/testing/x64-validation.md)。

suite 按清单里每项测试的 `ENVIRONMENT` 属性把上游 CTest 环境变量（如 `BOX64_DYNAREC_FASTNAN=0`）传给 guest；xta64 取得执行映像时把其中的代码生成选项作为配置交给 /dev/shim，shim 不读执行端进程环境。清单中的 `BOX64_LD_LIBRARY_PATH` 是宿主路径，运行器改用 guest 内的 `/box64/x64lib`。

suite 的 `summary.json` 保存每项退出码、参考比较、耗时与环境；测试使用的 `box64/x64lib` 是 Box64 上游自带的未 wrapped 模拟库，不是 x64 glibc 主路径。
