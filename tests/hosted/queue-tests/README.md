# Go `asl` 队列与 Rust 执行端互通（`queue-tests`）

直接调用 `runtime/sentry/go/pkg/sentry/platform/asl` 中的 `dispatchQueue` / `ContextSlot` 与 Rust 侧 `queue_peer`，在真机上验证票号回绕、故障传递与亲和门铃的跨语言互通。协议设计见[asl 执行平台](../../../docs/subsystems/kernel/asl-platform.md)。

```sh
bazel run --config=local //tests/device -- queue --serial <序列号> --reuse released
bazel run --config=local //tests/device -- queue --serial <序列号> --reuse state
bazel run --config=local //tests/device -- queue --serial <序列号> --reuse affine --rounds 1024
bazel run --config=local //tests/device -- queue --serial <序列号> --rounds 64 --event read
bazel run --config=local //tests/device -- queue --serial <序列号> --rounds 64 --event write
bazel run --config=local //tests/device -- queue --serial <序列号> --rounds 64 --event interrupt
```

默认跑 `16390` 轮（专门跨过 `uint32` 票号回绕），使用 `--reuse released` 和 `--event syscall`。传入 `--reuse=affine` 会开启亲和门铃（`FastPathDisabled=0`），验证 `DONE_*_AFFINE -> RUN_AFFINE_FULL` 流转以及超时脱绑后退回 `DispatchQueue`。报告中保存双端 SHA-256、设备日志和发射物。

## FD 3 `memfd` 与测试端契约

| 内容 | 契约 |
|---|---|
| 共享文件与 CLI | 进程继承的 **FD 3** 是唯一的共享 `memfd`（Go 和 Rust 各自独立映射，虚拟地址无需相同）；Go 侧以十进制传入 `--queue-offset`、`--queue-length`、`--context-offset`、`--context-length`、`--code-offset` 和 `--file-size` |
| 偏移布局 | `DispatchQueue` 起于偏移 `0`（按 `ProtocolAlign` 16 KiB 对齐到 `0xC000`，覆盖 `36 KiB`）；`ContextSlot[4096]`（`8 MiB`）起于 `0xC000`；`16 KiB` 客体代码起于 `0x80C000`，总长 `0x810000`；stub 逻辑地址为 `(1<<47)+文件偏移` |
| 执行身份 | 客体代码映射到 `0x10000`、`SP=0x14000`、`TLS=0x18000+(round%16)*8`、固定 TID `7`；每轮校验 `OwnerTID`/`LastOwnerTID`、`DoneTicks`、全部寄存器与 FPState、故障信息以及源页完整性 |
| 启停协议 | 消费者就绪后，在 stdout 首行输出 **`READY`**；收到 **stdin EOF** 后开始停止，Rust 侧等待所有共享读者线程 join 完毕再退出 |
