# shim 测试与设备诊断命令卡

架构见[shim 概览](../../docs/subsystems/execution/overview.md)，设备规则见[测试索引](../../docs/testing/overview.md)。所有 `//tests/device` 命令均支持 `--serial` 与 `--mask`（不安装 APK，报告写至 `tests/build/reports/`）。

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

- **串行与采样边界**：设备实验及 `x64_ordering::`/`x64_atomic` 硬件断点竞争测试**必须串行**；`--binary PATH` 用于跨掩码/多测试集复用同一冻结二进制（SHA 记入 `binaries.sha256`）；`--env SHIM_SWITCH_ROUNDS=100000` 仅放大入口切换供外部采样，不可代替普通程序性能；Hosted `--emission` 改变冷编译与 I/O 成本，仅作热点归属分析，不可作默认 release 成绩。
- 下列 5 组 `#[ignore]` 测试需在具备对应硬件特性的真机上显式 `--include-ignored` 单独执行：

| `#[ignore]` 测试项 | 覆盖范围与硬件前提 |
|---|---|
| `runtime::tests::interrupt::every_reachable_runtime_transition_pc_preserves_supported_state` | 入退场每个可达 PC 的真实 pipe 通知恢复 |
| `runtime::tests::native::control::every_reachable_exit_lookup_and_target_entry_pc_handles_a_real_pipe_notice` | 分派器与衔接前缀每个可达 PC 的真实 pipe 通知 |
| `runtime::tests::dit` | 需宿主 HWCAP 提供 `DIT` |
| `runtime::tests::atomic`、`runtime::tests::rmw` 及各 x64 族 `lse` 项 | 需真机原生 `LSE` |
| `runtime::tests::x64_atomic_interop` | 硬件断点控制的原子与普通 `MOV` 竞争（含 CASPAL 对齐检查） |

子套件说明：[hosted-tests](hosted-tests/README.md) · [queue-tests](queue-tests/README.md) · [syscall-tests](syscall-tests/README.md)。
