# ARM64 `/dev/ntsync` 设备测试

契约见[NT 同步设备](../../docs/subsystems/kernel/capabilities.md#nt-同步设备)，接入与 TAP 覆盖协议见[Linux `ntsync` 设备测试](../../docs/testing/conformance.md#linux-ntsync-设备测试)。

```sh
# 声明式交叉编译三份静态 Linux ARM64 musl ELF（官方测试 + 契约 + 基准）
bazel build //tests/ntsync:all_bins

# 自动构建并经 runsc 在设备执行完整 TAP 覆盖校验
bazel run --config=local //tests/device -- ntsync --serial <序列号>
```

报告输出至 `tests/build/reports/ntsync-<时间>/`（不计入 gVisor syscall baseline）。
