# shim 测试与设备诊断命令卡

本页汇总 `shim`（动态二进制翻译执行端）的宿主机单测和真机诊断命令。架构见[shim 概览](../../docs/subsystems/execution/overview.md)，设备规则见[测试索引](../../docs/testing/overview.md)。所有 `//tests/device` 命令都支持 `--serial` 与 `--mask`，不安装 APK，报告统一写进 `tests/build/reports/`。

```sh
# 宿主 Rust 单测与 Clippy
bazel test //runtime/executor/rust/...

# 设备库测试（默认捕获发射物并反汇编核验；--no-emission 仅跑正确性回归；--binary PATH 复用冻结产物）
bazel run --config=local //tests/device -- shim --serial <序列号> --mask <掩码> --no-emission
bazel run --config=local //tests/device -- shim --serial <序列号> --mask <掩码> --binary <冻结路径>

# Hosted 独立诊断 / 协议队列 / 映射通道 / /dev/xta64 执行设备
bazel run --config=local //tests/device -- hosted --serial <序列号> --rootfs <目录> -- <命令>
bazel run --config=local //tests/device -- queue --serial <序列号>
bazel run --config=local //tests/device -- syscall --serial <序列号>
bazel run --config=local //tests/device -- execution --serial <序列号>

# 定点诊断（执行入口切换 / x64 多核内存序 / x64 原子硬件断点竞争；均须串行）
bazel run --config=local //tests/device -- shim --serial <序列号> --mask <掩码> --release --env SHIM_SWITCH_ROUNDS=100000 -- runtime::tests::native::execution::
bazel run --config=local //tests/device -- shim --serial <序列号> --mask <掩码> -- x64_ordering::
bazel run --config=local //tests/device -- shim --serial <序列号> --mask <掩码> -- x64_atomic --include-ignored
```

## 关键前提与 `#[ignore]` 硬件特性测试

- **必须串行执行**：所有设备实验，尤其是 `x64_ordering::` 和 `x64_atomic` 硬件断点竞争测试，都**必须串行**跑，不能并发争抢设备资源。
- **跨掩码复用冻结二进制**：用 `--binary PATH` 可以在多组 CPU 掩码或多个测试集之间复用同一份冻结产物，校验和自动记入 `binaries.sha256`。
- **诊断采样参数不能冒充常规成绩**：`--env SHIM_SWITCH_ROUNDS=100000` 仅用于放大入口切换次数、方便外部采样，不能替代普通程序性能；Hosted `--emission` 会增加冷编译和 I/O 开销，只做热点归属分析，不能当作默认 release 成绩。
- 下面 5 组 `#[ignore]` 测试依赖特定硬件特性或长耗时探测，需在满足条件的真机上显式加 `--include-ignored` 单独跑：

| `#[ignore]` 测试项 | 覆盖范围与硬件前提 |
|---|---|
| `runtime::tests::interrupt::every_reachable_runtime_transition_pc_preserves_supported_state` | 验证入退场每个可达 PC 在真实 pipe 通知下的状态恢复 |
| `runtime::tests::native::control::every_reachable_exit_lookup_and_target_entry_pc_handles_a_real_pipe_notice` | 验证分派器与衔接前缀每个可达 PC 对真实 pipe 通知的处理 |
| `runtime::tests::dit` | 需要宿主 HWCAP 支持 `DIT` |
| `runtime::tests::atomic`、`runtime::tests::rmw` 及各 x64 族 `lse` 项 | 需要真机原生支持 `LSE` |
| `runtime::tests::x64_atomic_interop` | 通过硬件断点控制原子指令与普通 `MOV` 并发竞争（含 CASPAL 对齐检查） |

子套件说明：[hosted-tests](hosted-tests/README.md) · [queue-tests](queue-tests/README.md) · [syscall-tests](syscall-tests/README.md)。
