# Go `asl` `mappingChannel` 与 Rust 互通（`syscall-tests`）

直接调用 `runtime/sentry/go/pkg/sentry/platform/asl` 的 `mappingChannel.call`/`markDead` 与 Rust `syscall_peer` 验证 16 KiB 对齐映射、`ProtectIfMapped` 降权与同机 `membarrier` 对照。协议见[Executor 通道](../../../docs/subsystems/ipc/executor-channel.md)。

```sh
bazel run --config=local //tests/device -- syscall --serial <序列号>
```

报告写至 `tests/build/reports/syscall-<时间>/`，保存双端 SHA-256 与设备日志。
