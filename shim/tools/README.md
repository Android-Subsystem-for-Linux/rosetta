# shim 测试与诊断工具

设计见 [shim 概览](../../docs/shim/overview.md)。设备工具都不安装 APK；设备规则（串行、不在容器或 baseline 运行时实验）见[测试](../../docs/development/testing.md)。

| 命令 | 内容 |
|---|---|
| `source shim/tools/android-toolchain.sh`、`import android_toolchain` | Android SDK/NDK 定位的唯一实现：`ANDROID_SDK_ROOT`/`ANDROID_HOME`、`local.properties` 的 `sdk.dir`、macOS 默认位置依次生效，NDK 版本只取自 `gradle.properties`；仓库脚本不各自复制解析逻辑 |
| `./gradlew :shim:check --warning-mode fail` | 宿主 `cargo test` 与 ABI 一致性检查；根 `qualityCheck` 另含 Android Clippy |
| `bash shim/tools/device-tests.sh SERIAL REPORT MASK [--release \| --binary PATH] [--no-emission] [--env NAME=VALUE] [TEST_ARGS...]` | 构建库测试或复用指定的冻结二进制，在真机执行并取回发射物，用 `inspect-emission.py` 检查全部实际发射字节，完全相同的机器码复用解码结果，原始发射文件全部保留；测试参数原样传给测试二进制。报告保留原始发射物 `emission.tar.gz` 与检查结论 `emission-inspection.json`，反汇编在临时目录展开、检查后删除。`--no-emission` 只跳过文件捕获与反汇编，仍执行全部测试及产物结构断言，用于完整 correctness 回归 |
| `bash shim/tools/hosted-tests.sh SERIAL REPORT ROOTFS [MASK] [--remote-dir PATH] [--timeout DURATION] [--env NAME=VALUE ...] -- PROG ARGS` | Go Sentry/appfs 与 shim Executor 运行调用方提供的普通 rootfs 程序，见 [hosted-tests](hosted-tests/README.md)。`--remote-dir` 复用指定的 `/data/local/tmp/rosetta-shim-hosted.*` 目录并保留其中 dataDir，供跨进程暖缓存验证；调用方负责最终回收 |
| `bash shim/tools/queue-tests.sh`、`syscall-tests.sh`、`control-tests.sh` | 与未修改的 Go contextQueue、syscall 线程、控制驱动真实互通，见 [queue-tests](queue-tests/README.md)、[syscall-tests](syscall-tests/README.md) |
| `python3 shim/tools/abi/generate.py [--check]` | 从 Go systrap 声明重新生成 `runtime::abi` 共享布局 |

Hosted 需要逐产物分析热点时，用 `cargo build --release --example hosted_peer --features emission` 构建诊断 peer，并在执行环境设置 `SHIM_EMIT_DIR`；默认构建和 `hosted-tests.sh` 不启用该 feature。捕获实现位于测试目录，不进入生产编译指纹，也不会把整棵测试树或第三方测试依赖带入诊断二进制。性能结论必须绑定同轮 maps、发射物和输入 SHA，不能把诊断构建的时间直接当作默认 release 成绩。

库测试中显式忽略（`#[ignore]`）的项需在具备对应特性的设备上单独执行，每项的 `#[ignore]` 原因里写有命令：

| 测试 | 内容 |
|---|---|
| `runtime::tests::interrupt::every_reachable_runtime_transition_pc_preserves_supported_state` | 入退场每个 PC 的真实 pipe 通知 |
| `runtime::tests::native::control::every_reachable_native_dispatch_and_target_prefix_pc_handles_a_real_pipe_notice` | 分派器与衔接前缀每个 PC 的真实 pipe 通知 |
| `runtime::tests::dit` | 需要 HWCAP 提供 DIT |
| `runtime::tests::atomic`、`runtime::tests::rmw` 及各 x64 族的 `lse` 项 | 需要真实 LSE |
| `runtime::tests::x64_atomic_interop` | 硬件断点控制的原子与普通 MOV 竞争，见下文 |

各指令族的逐词恢复由默认测试覆盖：每个可达原生 PC 注入 BRK 后核对恢复的完整现场，不可达注入点单独计数，不算通过。控制通知与 BRK 使用同一份恢复记录，通知的交付路径只由上表前两项逐 PC 检查。

执行映像入口（[/dev/shim](../../docs/shim/execution-device.md)）的原生切换验证：

```bash
bash shim/tools/device-tests.sh SERIAL REPORT MASK --release \
  runtime::tests::native::execution::
```

覆盖重复进入与返回（核对 A64 栈和被调用方保存寄存器）、完整架构状态往返、入口每个可达 PC 的恢复、目标未准入时交回 Rust，以及直接调用缓存的命中、未命中、嵌套回调和跨 Sentry 往返的外层调用恢复。`--env SHIM_SWITCH_ROUNDS=100000` 可增加重复进入的工作量供外部采样；用例本身不计时，结果只用于定位切换机制，不能代替普通程序性能。该选项放在测试过滤参数之前。

经 Go Sentry 与 Hosted 执行端的端到端验证：

| 命令 | 内容 |
|---|---|
| `bash shim/tools/execution-device-tests.sh SERIAL REPORT MASK` | 静态 A64 客户端 `shim/tests/guest/execution_device.c`：ioctl 校验、enter、直接调用中的系统调用与嵌套回调、fork 继承、关闭 FD 后的映射生命期，以及换成普通字节后入口身份失效 |
| `bash shim/xta64/tools/test-floating.sh SERIAL REPORT MASK` | 按 loader 的 glibc 编译条件构建 `shim/xta64/tests/floating.c`，核对 x87/MMX 转换的编码、舍入、80 位缓存与 MMX |

x64 多核内存序（策略见 [x64 内存序](../../docs/shim/x64/memory.md#x64-内存序)）的默认用例检查 fence 与 LOCK 序列禁止的 MP、LB、SB 结果：

```bash
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_ordering::
```

`--release` 或 `--binary PATH` 放在测试过滤参数前。这些命令必须串行；硬件执行断点只定位原代码 PC，再送达真实 pipe 通知，不修改通用寄存器或指令。`--binary` 用于让多核与不同测试集复用同一个已保存产物，报告仍记录实际二进制 SHA。

x64 原子操作的完整设备诊断：

```bash
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_atomic --include-ignored
```

包括 `x64_atomic_interop` 的原生 CASPAL 对齐检查，以及硬件断点控制的普通 MOV 竞争：在实际提交词前暂停原子线程，让另一个执行线程完成字段内或邻接字节的普通写入，再检查两种合法串行顺序与完整 Frame。同一原生原子范围内，普通写者先完成；跨范围时，确认普通写者已经等待运行时发布的排他状态，再恢复原子线程，普通写者随后完成。等待超时不能当作原子语义通过。跨 16 字节的已知限制见[原子访存](../../docs/shim/x64/memory.md#x64-原子访存)。

性能结论只来自完整普通程序（[分层成本](../../docs/results/shim.md)）与真机 `simpleperf`，库测试中不放计时探针。

## xta64 静态与动态启动纵切片

先构建 Box64 兼容层加执行入口的动态 A64 glibc `loader` 与原始 x64 测试输入，再用普通 Hosted rootfs/execve 路径运行。A64 运行库只放在 `/sys/kernel/xta64/lib/`，不复制 x64 运行库：

```bash
python3 shim/xta64/tools/build-test-input.py tests/build/xta64
bash shim/tools/hosted-tests.sh SERIAL REPORT_D tests/build/xta64/rootfs MASK -- /loader /dynamic
bash shim/tools/hosted-tests.sh SERIAL REPORT_A tests/build/xta64/rootfs MASK -- /loader /guest
bash shim/tools/hosted-tests.sh SERIAL REPORT_B tests/build/xta64/rootfs MASK -- /loader /bss
bash shim/tools/hosted-tests.sh SERIAL REPORT_BRK tests/build/xta64/rootfs MASK -- /loader /brk
bash shim/tools/hosted-tests.sh SERIAL REPORT_CLONE tests/build/xta64/rootfs MASK -- /loader /clone-stack
bash shim/tools/hosted-tests.sh SERIAL REPORT_YMM tests/build/xta64/rootfs MASK -- /loader /signal-ymm
```

`/loader` 是加载器，`/dynamic` 是 Box64 原版动态 `test01`，预期退出 0 并输出 `Hello x86_64 World!`；`/guest` 预期退出 37 并输出 `xta64 static write: ok`；`/bss` 预期退出 38 并输出 `xta64 bss write: ok`；`/brk` 用于诊断 program break 与 ELF 尾页的兼容差异，当前不能记为通过；`/clone-stack` 的普通 clone 自定义栈已通过；clone3 当前由 Box64 返回 ENOSYS，不能记为通过。`/signal-ymm` 在 shim 与原版 Box64 解释器对照中均失败，保留为诊断输入，不记为信号验收。

xta64 使用 Box64 的装载、A64 库 wrapping 和 Linux ABI 兼容层，shim 负责全部 x64/A64 指令执行。产品 binfmt 的 `xta64` 规则把 x86_64 ELF 交给它执行（`core/pkg/sentry/boot/system_formats_arm64.go`），资源随 APK 发布在 `core/assets/files/xta64/`。官方测试的产物与结果见[验收结果](../../docs/results/acceptance.md#box64-官方测试)；完整普通软件、信号、回调、线程和生命周期仍未验收。

完整原版 CTest 的清单由现有 `tests/box64/runner.py` 冻结，suite 工具按同一清单和参考输出串行执行：

```bash
python3 tests/box64/runner.py --list --result-dir tests/build/box64-gate-manifest
python3 shim/xta64/tools/build-test-input.py tests/build/xta64-suite \
  --manifest tests/build/box64-gate-manifest/manifest.json
python3 shim/xta64/tools/run-box64-suite.py --device SERIAL \
  --manifest tests/build/box64-gate-manifest/manifest.json \
  --rootfs tests/build/xta64-suite/rootfs \
  --output tests/build/reports/box64-official
```

suite 按清单里每项测试的 `ENVIRONMENT` 属性把上游 CTest 环境变量（如 `BOX64_DYNAREC_FASTNAN=0`）传给 guest；xta64 取得执行映像时把其中的代码生成选项作为配置交给 /dev/shim，shim 不读执行端进程环境。清单中的 `BOX64_LD_LIBRARY_PATH` 是宿主路径，运行器改用 guest 内的 `/box64/x64lib`。

suite 的 `summary.json` 保存每项退出码、参考比较、命令和 rootfs SHA-256；测试使用的 `box64/x64lib` 是 Box64 上游自带的未 wrapped 模拟库，不是 x64 glibc 主路径。

`hosted-tests.sh --emission` 额外启用 Artifact 捕获并在报告中保存 `emission.tar.gz`；每份 `.address` 记录入口、实际执行地址和代码长度，用于把 simpleperf 的匿名生成码热点映射回 `.code/.source/.points`。该模式改变冷编译与 I/O 成本，只用于归属分析，不用于性能计时。
