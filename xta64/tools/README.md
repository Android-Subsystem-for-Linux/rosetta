# xta64 构建与设备工具

设计见 [xta64 与跨 ISA 调用](../../docs/shim/xta64.md)。xta64 是顶层 Rust crate，与 shim 同属根 Cargo workspace；Box64 兼容层由 Box64 自己的 CMakeLists 构建，Rust 构建驱动负责复制只读源码、生成绑定和最终链接。设备规则（串行、不在容器或 baseline 运行时实验）见[测试](../../docs/development/testing.md)。

构建入口（`:xta64:check` 执行同一命令）：

```bash
cargo run --quiet --locked --manifest-path xta64/tools/xta64-build/Cargo.toml -- loader tests/build/xta64-load
cargo run --quiet --locked --manifest-path xta64/tools/xta64-build/Cargo.toml -- floating-test tests/build/xta64-floating
```

需要 CMake/Ninja、Zig（CI 固定 0.16.0）、patchelf 与 libclang（bindgen）。`loader` 由 Rust 静态库（`loader` feature）与 Box64 的 `mainobj` 按 Box64 CMakeLists 导出的链接设置经 Zig 的 clang 驱动链接；Box64 的 C `main` 保持为进程入口，链接后写入 guest 动态链接器与 RPATH。`xta64_floating_test` 是普通 Rust bin，只链接转换函数并使用普通 A64 Linux 解释器。

Hosted 执行与根文件系统工具在 [shim/tools](../../shim/tools/README.md)。

| 命令 | 内容 |
|---|---|
| `bash xta64/tools/test-floating.sh SERIAL REPORT MASK` | 按 loader 的 glibc 编译条件构建 Rust 探针 `xta64/tests/device/floating_test.rs`，核对 x87/MMX 转换的编码、舍入、80 位缓存与 MMX |

## 静态与动态启动纵切片

先构建 Box64 兼容层加执行入口的动态 A64 glibc `loader` 与原始 x64 测试输入，再用普通 Hosted rootfs/execve 路径运行。A64 运行库只放在 `/sys/kernel/xta64/lib/`，不复制 x64 运行库：

```bash
python3 xta64/tools/build-test-input.py tests/build/xta64
bash shim/tools/hosted-tests.sh SERIAL REPORT_D tests/build/xta64/rootfs MASK -- /loader /dynamic
bash shim/tools/hosted-tests.sh SERIAL REPORT_A tests/build/xta64/rootfs MASK -- /loader /guest
bash shim/tools/hosted-tests.sh SERIAL REPORT_B tests/build/xta64/rootfs MASK -- /loader /bss
bash shim/tools/hosted-tests.sh SERIAL REPORT_BRK tests/build/xta64/rootfs MASK -- /loader /brk
bash shim/tools/hosted-tests.sh SERIAL REPORT_CLONE tests/build/xta64/rootfs MASK -- /loader /clone-stack
bash shim/tools/hosted-tests.sh SERIAL REPORT_YMM tests/build/xta64/rootfs MASK -- /loader /signal-ymm
```

`/loader` 是加载器，`/dynamic` 是 Box64 原版动态 `test01`，预期退出 0 并输出 `Hello x86_64 World!`；`/guest` 预期退出 37 并输出 `xta64 static write: ok`；`/bss` 预期退出 38 并输出 `xta64 bss write: ok`；`/brk` 用于诊断 program break 与 ELF 尾页的兼容差异，当前不能记为通过；`/clone-stack` 的普通 clone 自定义栈已通过；clone3 当前由 Box64 返回 ENOSYS，不能记为通过。`/signal-ymm` 在 shim 与原版 Box64 解释器对照中均失败，保留为诊断输入，不记为信号验收。

xta64 使用 Box64 的装载、A64 库 wrapping 和 Linux ABI 兼容层，shim 负责全部 x64/A64 指令执行。产品 binfmt 的 `xta64` 规则把 x86_64 ELF 交给它执行（`core/pkg/sentry/boot/system_formats_arm64.go`），资源随 APK 发布在 `core/assets/files/xta64/`。官方测试的产物与结果见[验收结果](../../docs/results/acceptance.md#box64-官方测试)；完整普通软件、信号、回调、线程和生命周期仍未验收。

## Box64 官方测试

完整原版 CTest 的清单由现有 `tests/box64/runner.py` 冻结，suite 工具按同一清单和参考输出串行执行：

```bash
python3 tests/box64/runner.py --list --result-dir tests/build/box64-gate-manifest
python3 xta64/tools/build-test-input.py tests/build/xta64-suite \
  --manifest tests/build/box64-gate-manifest/manifest.json
python3 xta64/tools/run-box64-suite.py --device SERIAL \
  --manifest tests/build/box64-gate-manifest/manifest.json \
  --rootfs tests/build/xta64-suite/rootfs \
  --output tests/build/reports/box64-official
```

suite 按清单里每项测试的 `ENVIRONMENT` 属性把上游 CTest 环境变量（如 `BOX64_DYNAREC_FASTNAN=0`）传给 guest；xta64 取得执行映像时把其中的代码生成选项作为配置交给 /dev/shim，shim 不读执行端进程环境。清单中的 `BOX64_LD_LIBRARY_PATH` 是宿主路径，运行器改用 guest 内的 `/box64/x64lib`。

suite 的 `summary.json` 保存每项退出码、参考比较、命令和 rootfs SHA-256；测试使用的 `box64/x64lib` 是 Box64 上游自带的未 wrapped 模拟库，不是 x64 glibc 主路径。
