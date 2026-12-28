# Go `asl` `mappingChannel` 与 Rust 服务互通

这里的测试驱动直接调用当前 `runtime/sentry/go/pkg/sentry/platform/asl` 中的 `mappingChannel.call` 与 `markDead`，不复制消息布局或 futex 等待实现。Bazel 测试目标只在显式构建时向该包加入测试入口，不修改仓库中的 `runtime/sentry` 文件，也不改变产品构建链。

```sh
bazel run --config=local //tests/device -- syscall --serial SERIAL
```

工具以产品的 CGO=1 构建 Android ARM64 驱动，与 Rust `syscall_peer` 一同推到设备运行；驱动与 peer 的 SHA-256 和设备日志保存到报告目录。

Rust 测试 peer 满足以下契约：

- 继承的 FD 3 是 64 KiB（`4 * ProtocolAlign`）memfd；前两段各 16 KiB 为 `MappingRequest`（执行端 RO，偏移 `0x0`）与 `MappingReply`（双方 RW，偏移 `0x4000`），Go 侧以 `mappingChannel.init` 初始化。
- 逻辑容量为 65536；stub 范围为 `1<<47 .. (1<<47)+0x8000`（`2 * ProtocolAlign`），消息位于 stub 起点、文件偏移为 0。资源表的原 FD 编号为 10、descriptor 为 1；32 KiB 测试数据在同一 memfd 的偏移 `0x8000`。
- 真实服务可接受请求后，stdout 第一行输出 `READY`。stdin EOF 请求本地停止并 join；不能通过伪造回复停止。
- 停止时保留逻辑地址 `0x4000` 的共享页，读取并核验 4096 字节的 `byte(index*37+11)` 模式，再把前 8 字节写为 `SHIMSYNC`。Go 等到 peer 退出后从原 memfd 核验全部 4096 字节。

驱动逐次输出真实请求参数、结果和 errno，覆盖 16 KiB 对齐匿名/文件共享映射、`ProtectIfMapped` 契约（`RW→RO` 降权返回 `0`、`RO→RW` 提权返回 `EACCES`、`PROT_NONE` 返回 `EINVAL`、空洞跳过返回 `0` 及写前经 `SYS_MMAP(MAP_FIXED)` 重映 `RW`）、部分解除映射、无效原 FD、未实现 syscall，以及同机原生 `membarrier` query 的结果对照。
