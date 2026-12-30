# Go `asl` `mappingChannel` 与 Rust 互通（`syscall-tests`）

直接调用 `runtime/sentry/go/pkg/sentry/platform/asl` 的 `mappingChannel.call`/`markDead` 与 Rust `syscall_peer` 验证 16 KiB 对齐映射、`ProtectIfMapped` 降权与同机 `membarrier` 对照。协议见[Executor 通道](../../../docs/subsystems/ipc/executor-channel.md)。

```sh
bazel run --config=local //tests/device -- syscall --serial <序列号>
```

报告写至 `tests/build/reports/syscall-<时间>/`，保存双端 SHA-256 与设备日志。

## FD 3 `memfd`、`READY`/EOF 与 `SHIMSYNC` 核验契约

- **FD 3 偏移布局**：继承的 **FD 3** 为 `64 KiB`（`4 * ProtocolAlign`）`memfd`——`0x0` 起 `16 KiB` 为 `MappingRequest`（执行端 RO）、`0x4000` 起 `16 KiB` 为 `MappingReply`（双方 RW）、`0x8000` 起 `32 KiB` 为测试数据；stub 逻辑范围 `1<<47 .. (1<<47)+0x8000`（逻辑容量 `65536`），资源表原 FD `10`、descriptor `1`。
- **启停协议**：服务就绪后 stdout 首行输出 **`READY`**；**stdin EOF** 触发本地停止并 join（禁止通过伪造回复停止）。
- **`SHIMSYNC` 退出核验**：停止时保留逻辑地址 `0x4000` 共享页，校验 4096 B 的 `byte(index*37+11)` 模式后将前 8 字节写入 **`SHIMSYNC`**；Go 等待 peer 退出后从原 `memfd` 逐字节核验全部 4096 B。
- **`ProtectIfMapped` 覆盖**：校验 `RW→RO` 返回 `0`、`RO→RW` 返回 `EACCES`、`PROT_NONE` 返回 `EINVAL`、空洞跳过返回 `0` 与写前 `SYS_MMAP(MAP_FIXED)` 重映 `RW`，以及部分解除映射、无效原 FD、未实现 syscall 与原生 `membarrier` query 对照。
