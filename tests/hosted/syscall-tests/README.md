# Go `asl` `mappingChannel` 与 Rust 互通（`syscall-tests`）

直接调用 `runtime/sentry/go/pkg/sentry/platform/asl` 的 `mappingChannel.call` / `markDead` 与 Rust 侧 `syscall_peer`，在真机上验证 16 KiB 对齐映射、`ProtectIfMapped` 降权以及同机 `membarrier` 对照。协议见[Executor 通道](../../../docs/subsystems/ipc/executor-channel.md)。

```sh
bazel run --config=local //tests/device -- syscall --serial <序列号>
```

测试报告写到 `tests/build/reports/syscall-<时间>/`，保存双端 SHA-256 和设备日志。

## FD 3 `memfd`、`READY`/EOF 与 `SHIMSYNC` 核验契约

- **FD 3 偏移布局**：继承的 **FD 3** 是一块 `64 KiB`（`4 * ProtocolAlign`）的 `memfd`——从 `0x0` 起的 `16 KiB` 放 `MappingRequest`（执行端只读），从 `0x4000` 起的 `16 KiB` 放 `MappingReply`（双方可读写），从 `0x8000` 起的 `32 KiB` 放测试数据。stub 逻辑地址范围是 `1<<47 .. (1<<47)+0x8000`（逻辑容量 `65536`），资源表原 FD 为 `10`、descriptor 为 `1`。
- **启停协议**：服务就绪后在 stdout 首行打印 **`READY`**；收到 **stdin EOF** 后触发本地停止并等待线程 join（严禁用伪造回复的方式停止）。
- **`SHIMSYNC` 退出核验**：停止时保留逻辑地址 `0x4000` 共享页，先校验 4096 B 的 `byte(index*37+11)` 数据模式，再把前 8 字节写成 **`SHIMSYNC`**；Go 侧等 peer 退出后，从原 `memfd` 逐字节核验全部 4096 B。
- **`ProtectIfMapped` 覆盖**：验证 `RW→RO` 返回 `0`、`RO→RW` 返回 `EACCES`、`PROT_NONE` 返回 `EINVAL`、空洞跳过返回 `0` 以及写前 `SYS_MMAP(MAP_FIXED)` 重映 `RW`；同时覆盖部分解除映射、无效原 FD、未实现 syscall 以及与原生 `membarrier` query 的对照。
