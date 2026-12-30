# Hosted 独立设备诊断（`hosted-tests`）

脱离 Android Zygote 直接串联 Go Sentry/`decorfs` 与 Rust `Executor` 运行自备 rootfs（仅用于诊断，不替代 APK 验收或性能结论；独立 peer 仅含进程内 Artifact 缓存，跨进程持久缓存走 APK）。机制见[Hosted 执行](../../../docs/subsystems/execution/hosted.md)与[Checkpoint](../../../docs/subsystems/kernel/checkpoint.md)。

```sh
bazel run --config=local //tests/device -- hosted \
  --serial <序列号> --mask 80 --rootfs /abs/path/to/a64-rootfs -- /bin/busybox true

# 保存并恢复 checkpoint（在 Start 后等待给定时长）
bazel run --config=local //tests/device -- hosted \
  --serial <序列号> --checkpoint 1500ms --rootfs /abs/path/to/a64-rootfs -- <命令>
```

## 参数与输出口径

- `--env NAME=VALUE`（可重复）：设置 guest 环境变量；`--timeout <时长>`：默认 `60s`（仅约束 child 取消与 guest 等待，同步 `Start`/`WaitDone`/`Stop` 与外层 adb 无单独硬期限）；`--remote-dir <路径>`：复用并保留设备端 Sentry 数据目录（由调用方回收）。
- `--emission`：启用发射物捕获供 `simpleperf` 热点映射（不作默认 release 成绩）；设备端直跑 `hosted-probe -cpuprofile <路径>` 可采集 Sentry Go CPU profile。
- **`--checkpoint` 输出头部零字节空洞属预期**：guest 文件偏移随内核状态保存，恢复后向新文件从原偏移续写，因此 **`restore-guest.stdout` 开头会出现与第一阶段 `guest.stdout` 等长的零字节空洞**，并非损坏或截断；两阶段退出码见 `adb.log` 与 `restore-adb.log` 末尾 `exit=`。
- **`result.json` 阶段时间口径**：`start_ms` 含角色、文件系统、内核与初始 ELF 装配；`wait_ms` 为 `Start` 返回后等待 guest init 退出耗时（**不可等同于生成代码执行时间**）；`shutdown_ms` 为 `WaitDone/Stop` 成本；`total_ms` 含子进程回收收尾。
