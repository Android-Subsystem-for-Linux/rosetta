# Go `asl` 队列与 Rust 执行端互通

测试直接调用当前 `runtime/sentry/go/pkg/sentry/platform/asl` 的 `dispatchQueue`、`ContextSlot` 与 `futexWait`/`waitDetaching` 原语，不复制共享结构、取票协议或门铃等待实现。Bazel 测试目标只在显式构建时向 `asl` 包加入测试驱动源码，不修改 `runtime/sentry` 文件或产品构建链。

```sh
bazel run --config=local //tests/device -- queue --serial SERIAL --reuse released
bazel run --config=local //tests/device -- queue --serial SERIAL --reuse state
bazel run --config=local //tests/device -- queue --serial SERIAL --reuse affine --rounds 1024
bazel run --config=local //tests/device -- queue --serial SERIAL --rounds 64 --event read
bazel run --config=local //tests/device -- queue --serial SERIAL --rounds 64 --event write
bazel run --config=local //tests/device -- queue --serial SERIAL --rounds 64 --event interrupt
```

工具以产品的 CGO=1 构建 Android ARM64 驱动，与 Rust `queue_peer` 一同推到设备运行；报告保存两者的 SHA-256、设备日志与发射物。默认 16390 轮、`released` 与 `syscall`（16390 轮从 `dispatchQueue.init` 的 near-wrap 起点自然跨 `uint32` 票号回绕）。`--reuse=affine` 启用亲和门铃（`FastPathDisabled=0`）并验证 `DONE_*_AFFINE -> RUN_AFFINE_FULL` 与超时脱绑回退 `DispatchQueue`。

## 测试端契约

| 内容 | 契约 |
|---|---|
| 共享文件 | 继承的 FD 3 为唯一 memfd，Go 与 Rust 各自映射，VA 无需相同 |
| CLI | Go 传十进制 `--queue-offset`、`--queue-length`、`--context-offset`、`--context-length`、`--code-offset`、`--file-size` |
| 文件布局 | `DispatchQueue` 起点为 0，按 `ProtocolAlign`（16 KiB）向上步进至 `0xC000`（覆盖 `DispatchQueueBytes = 36 KiB`）；其后 `0xC000` 起为 `ContextSlot[4096]`（`ContextSlotsBytes = 8 MiB`）；`0x80C000` 起为 16 KiB guest 代码区，文件总长 `0x810000` |
| stub 逻辑地址 | queue/slots 为 `(1<<47)+文件偏移`，Rust 经独立地址空间的 stub 投影访问 |
| guest 代码 | 文件代码页映射到 guest `0x10000`，SP=`0x14000`，TLS=`0x18000+(round%16)*8` |
| 执行身份 | 线程 ID 固定为 7；每轮核对 `OwnerTID`/`LastOwnerTID`、`DoneTicks`、全部 GPR/SP/PC/PSTATE/TLS/FPState、故障 `SignalInfo`/`SigError` 与源页完整性 |
| 启动/关闭 | 消费者可运行后 stdout 首行 `READY`；stdin EOF 请求停止，Rust join 全部共享读者后退出 |
