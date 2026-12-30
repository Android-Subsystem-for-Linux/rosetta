# Hosted 独立设备诊断（`hosted-tests`）

本套件脱离 Android Zygote，直接把 Go 编写的 Sentry / `decorfs` 和 Rust 编写的 `Executor` 串起来，在设备上运行自备 rootfs。它只用于底层隔离诊断，不能替代完整 APK 的验收或性能结论——独立 peer 只带进程内 Artifact 缓存，跨进程持久缓存只在完整 APK 路径下生效。机制见[Hosted 执行](../../../docs/subsystems/execution/hosted.md)与[Checkpoint](../../../docs/subsystems/kernel/checkpoint.md)。

```sh
bazel run --config=local //tests/device -- hosted \
  --serial <序列号> --mask 80 --rootfs /abs/path/to/a64-rootfs -- /bin/busybox true

# 保存并恢复 checkpoint（在 Start 后等待给定时长）
bazel run --config=local //tests/device -- hosted \
  --serial <序列号> --checkpoint 1500ms --rootfs /abs/path/to/a64-rootfs -- <命令>
```

## 参数与输出口径

- **运行参数**：`--env NAME=VALUE`（可重复）设置客体环境变量；`--timeout <时长>` 默认 `60s`，只约束 child 取消与客体等待（同步的 `Start` / `WaitDone` / `Stop` 和外层 `adb` 没有单独硬超时）；`--remote-dir <路径>` 用于复用并保留设备端的 Sentry 数据目录，需由调用方自行清理。
- **采样参数**：`--emission` 开启发射物捕获，供 `simpleperf` 做热点符号映射（不能当作默认 release 成绩）；在设备端直接运行 `hosted-probe -cpuprofile <路径>` 可采集 Sentry 的 Go CPU profile。
- **`--checkpoint` 恢复输出开头有零字节空洞，这是正常的**：客体文件偏移会随内核状态一起保存，恢复后进程会从原来的偏移继续向新文件写入，因此 **`restore-guest.stdout` 开头会出现与第一阶段 `guest.stdout` 等长的零字节空洞**，并不是文件损坏或截断。两阶段的退出码看 `adb.log` 和 `restore-adb.log` 末尾的 `exit=`。
- **`result.json` 各阶段耗时含义**：`start_ms` 包含 Sentry 实例、文件系统、内核和初始 ELF 装配；`wait_ms` 是 `Start` 返回后等待 guest init 退出的时间（**不等同于生成代码纯执行时间**）；`shutdown_ms` 是 `WaitDone` / `Stop` 的开销；`total_ms` 还包含子进程回收收尾。
