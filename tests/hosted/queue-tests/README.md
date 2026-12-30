# Go `asl` 队列与 Rust 执行端互通（`queue-tests`）

直接调用 `runtime/sentry/go/pkg/sentry/platform/asl` 的 `dispatchQueue`/`ContextSlot` 与 Rust `queue_peer` 在设备真机验证回绕、故障与亲和门铃互通。协议设计见[asl 执行平台](../../../docs/subsystems/kernel/asl-platform.md)。

```sh
bazel run --config=local //tests/device -- queue --serial <序列号> --reuse released
bazel run --config=local //tests/device -- queue --serial <序列号> --reuse state
bazel run --config=local //tests/device -- queue --serial <序列号> --reuse affine --rounds 1024
bazel run --config=local //tests/device -- queue --serial <序列号> --rounds 64 --event read
bazel run --config=local //tests/device -- queue --serial <序列号> --rounds 64 --event write
bazel run --config=local //tests/device -- queue --serial <序列号> --rounds 64 --event interrupt
```

默认参数：`16390` 轮（跨 `uint32` 票号回绕）、`--reuse released`、`--event syscall`。报告保存双端 SHA-256、设备日志与发射物。
