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

默认参数：`16390` 轮（跨 `uint32` 票号回绕）、`--reuse released`、`--event syscall`；`--reuse=affine` 启用亲和门铃（`FastPathDisabled=0`）并验证 `DONE_*_AFFINE -> RUN_AFFINE_FULL` 与超时脱绑回退 `DispatchQueue`。报告保存双端 SHA-256、设备日志与发射物。

## FD 3 `memfd` 与测试端契约

| 内容 | 契约 |
|---|---|
| 共享文件与 CLI | 继承的 **FD 3** 为唯一 `memfd`（Go/Rust 各自映射，VA 无需相同）；Go 传十进制 `--queue-offset`、`--queue-length`、`--context-offset`、`--context-length`、`--code-offset`、`--file-size` |
| 偏移布局 | `DispatchQueue` 起点 `0`（按 `ProtocolAlign` 16 KiB 对齐至 `0xC000`，覆盖 `36 KiB`）；`ContextSlot[4096]`（`8 MiB`）起于 `0xC000`；`16 KiB` guest 代码起于 `0x80C000`，总长 `0x810000`；stub 逻辑地址为 `(1<<47)+文件偏移` |
| 执行身份 | guest 代码映至 `0x10000`、`SP=0x14000`、`TLS=0x18000+(round%16)*8`、固定 TID `7`；每轮校验 `OwnerTID`/`LastOwnerTID`、`DoneTicks`、全寄存器/FPState、故障信息与源页完整性 |
| 启停协议 | 消费者就绪后 stdout 首行输出 **`READY`**；**stdin EOF** 请求停止，Rust join 全部共享读者后退出 |
