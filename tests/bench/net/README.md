# 公开网络基准（`netbench`）

基于预编译 ARM64 `iperf3` 与 `netperf` 对照 Android 宿主原生与容器 7 条网络路径（`native_lo`、`guest_lo`、`host_to_host`、`sandbox_to_host`、`bridge_to_host`、`bridge_c2c`、`host_to_bridge_pub`）。架构与最新结果见[容器网络](../../../docs/subsystems/kernel/network.md)与[网络实测](../../../docs/results/network.md)。

```sh
bazel run --config=local //tests/device -- netbench --serial <真机序列号>
```

常用参数：

- `--paths LIST`：逗号分隔的路径子集（默认 `all`）。
- `--duration N` / `--crr-duration N`：单项秒数（默认 `5` / `3`）；`--rounds N`：重复轮数（默认 `1`，多轮取中位数）。
- `--cpu-profile` / `--no-cpu-profile`：是否采集分进程 `user%`/`sys%` CPU 占比（默认开启）。

报告输出至 `tests/build/reports/netbench-<时间>/`，退出自动清理临时容器。
