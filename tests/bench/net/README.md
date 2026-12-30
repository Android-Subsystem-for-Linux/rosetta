# 公开网络基准（`netbench`）

用预编译的 ARM64 `iperf3` 和 `netperf`，在真机上对比 Android 宿主原生与容器的 7 条网络路径（`native_lo`、`guest_lo`、`host_to_host`、`sandbox_to_host`、`bridge_to_host`、`bridge_c2c`、`host_to_bridge_pub`）。架构与最新实测见[容器网络](../../../docs/subsystems/kernel/network.md)和[网络实测](../../../docs/results/network.md)。

```sh
bazel run --config=local //tests/device -- netbench --serial <真机序列号>
```

常用参数：

- `--paths LIST`：用逗号分隔指定只跑哪几条路径（默认 `all`）。
- `--duration N` / `--crr-duration N`：每项测试时长（秒），默认为 `5` 和 `3`；`--rounds N` 指定重复轮数（默认 `1`，多轮取中位数）。
- `--cpu-profile` / `--no-cpu-profile`：是否同时采集各进程的 `user%` / `sys%` CPU 占比（默认开启）。

测试报告自动输出到 `tests/build/reports/netbench-<时间>/`，退出时自动清理临时容器。
