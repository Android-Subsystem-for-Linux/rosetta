# shim 测试与诊断工具

设计见 [shim 概览](../../docs/shim/overview.md)。设备工具都不安装 APK；设备规则（串行、不在容器或 baseline 运行时实验）见[测试](../../docs/development/testing.md)。

| 命令 | 内容 |
|---|---|
| `./gradlew :shim:check --warning-mode fail` | 宿主 `cargo test` 与 ABI 一致性检查；根 `qualityCheck` 另含 Android Clippy |
| `bash shim/tools/device-tests.sh SERIAL REPORT [MASK]` | 交叉编译库测试并在真机执行，取回发射物，用 `inspect-emission.py` 逐条反汇编 |
| `bash shim/tools/hosted-tests.sh SERIAL REPORT ROOTFS [MASK] -- PROG ARGS` | 原 Go Sentry/Gofer 与 shim Executor 运行调用方提供的普通 rootfs 程序，见 [hosted-tests](hosted-tests/README.md) |
| `bash shim/tools/queue-tests.sh`、`syscall-tests.sh`、`control-tests.sh` | 与未修改的 Go contextQueue、syscall 线程、控制驱动真实互通，见 [queue-tests](queue-tests/README.md)、[syscall-tests](syscall-tests/README.md) |
| `python3 shim/tools/abi/generate.py [--check]` | 从 Go systrap 声明重新生成 `runtime::abi` 共享布局 |

库测试中显式忽略（`#[ignore]`）的项需在支持的设备上单独执行：

| 测试 | 内容 |
|---|---|
| `runtime::tests::interrupt::every_reachable_runtime_transition_pc_preserves_supported_state` | 入退场每个 PC 的真实 pipe 通知 |
| `runtime::tests::native::control::every_reachable_native_dispatch_and_target_prefix_pc_handles_a_real_pipe_notice` | 分派器与衔接前缀每个 PC |
| `runtime::tests::dit` | 需要 HWCAP 提供 DIT |
| `runtime::tests::atomic`、`runtime::tests::rmw` 中标注的项 | 需要真实 LSE |
| `runtime::tests::hosted::algorithms::actual_engine_algorithm_probe` | DBT 层算法测量，方法见 [a64bench](../../tests/bench/a64bench/README.md#纯-dbt产品-engine-与原生算法) |

默认测试中的逐词 BRK 恢复把不可达注入点单独计数，不算通过。
