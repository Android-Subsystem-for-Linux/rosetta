# ARM64 ntsync 测试

构建、设备运行、原版 Linux 测试的保留规则、性能口径和输入指纹见 [Linux `ntsync` 设备测试](../../docs/testing/conformance.md#linux-ntsync-设备测试)。设备实现契约见 [NT 同步设备](../../docs/subsystems/kernel/capabilities.md#nt-同步设备)。

三份静态 Linux ARM64 musl ELF（`linux_ntsync_test`、`ntsync_contract_test`、`ntsync_bench_test`）全部由 Bazel（`//tests/ntsync:all_bins`）声明式拉取并交叉编译（零 Docker）；`bazel run --config=local //tests/device -- ntsync --serial <设备>`（或 `--config=rbe_run`）自动构建并通过既有 `runsc` 接入运行，核对完整 TAP 覆盖并保存原始结果。原测试件与性能探针不属于 gVisor syscall baseline。
