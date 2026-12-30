# Hosted 独立设备诊断（`hosted-tests`）

脱离 Android Zygote 直接串联 Go Sentry/`decorfs` 与 Rust `Executor` 运行自备 rootfs（仅用于诊断，不替代 APK 验收或性能结论）。机制见[Hosted 执行](../../../docs/subsystems/execution/hosted.md)与[Checkpoint](../../../docs/subsystems/kernel/checkpoint.md)。

```sh
bazel run --config=local //tests/device -- hosted \
  --serial <序列号> --mask 80 --rootfs /abs/path/to/a64-rootfs -- /bin/busybox true

# 保存并恢复 checkpoint（在 Start 后等待给定时长）
bazel run --config=local //tests/device -- hosted \
  --serial <序列号> --checkpoint 1500ms --rootfs /abs/path/to/a64-rootfs -- <命令>
```

常用参数：

- `--env NAME=VALUE`（可重复）：设置 guest 环境变量。
- `--timeout <时长>`：默认 `60s`；`--remote-dir <路径>`：复用并保留设备端 Sentry 数据目录。
- `--emission`：启用发射物捕获供 `simpleperf` 热点映射（不作默认 release 成绩）。
- 设备端直接运行 `hosted-probe -cpuprofile <路径>` 可采集 Sentry Go CPU profile。
