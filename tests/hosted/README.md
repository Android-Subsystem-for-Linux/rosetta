# shim 测试与设备诊断命令卡

架构见[shim 概览](../../docs/subsystems/execution/overview.md)，设备规则见[测试索引](../../docs/testing/overview.md)。所有 `//tests/device` 命令均支持 `--serial` 与 `--mask`（不安装 APK，报告写至 `tests/build/reports/`）。

```sh
# 宿主 Rust 单测与 Clippy
bazel test //runtime/executor/rust/...

# 设备库测试（默认捕获发射物；--no-emission 仅跑正确性回归）
bazel run --config=local //tests/device -- shim --serial <序列号> --mask <掩码> --no-emission

# Hosted 独立诊断 / 协议队列 / 映射通道 / /dev/xta64 执行设备
bazel run --config=local //tests/device -- hosted --serial <序列号> --rootfs <目录> -- <命令>
bazel run --config=local //tests/device -- queue --serial <序列号>
bazel run --config=local //tests/device -- syscall --serial <序列号>
bazel run --config=local //tests/device -- execution --serial <序列号>

# 定点诊断（执行入口切换 / x64 多核内存序 / x64 原子硬件断点竞争）
bazel run --config=local //tests/device -- shim --serial <序列号> --mask <掩码> --release -- runtime::tests::native::execution::
bazel run --config=local //tests/device -- shim --serial <序列号> --mask <掩码> -- x64_ordering::
bazel run --config=local //tests/device -- shim --serial <序列号> --mask <掩码> -- x64_atomic --include-ignored
```

子套件说明：[hosted-tests](hosted-tests/README.md) · [queue-tests](queue-tests/README.md) · [syscall-tests](syscall-tests/README.md)。
