# 公开网络基准

使用预编译的 ARM64 公开网络基准程序 `iperf3 3.20` 与 `netperf 2.7.0`，在 Android 宿主原生路径与 Rosetta 容器各网络模式之间执行同源对照：

| 工具 | 来源（`MODULE.bazel` `@bench_net_bins`） | 覆盖维度 |
|---|---|---|
| `iperf3` | Debian `20260929T000000Z` 快照 `iperf3_3.20-2.1_arm64.deb` | TCP 单流 TX/RX、TCP 4 流并发 TX、UDP 1400B/64B 吞吐与 PPS/丢包/抖动 |
| `netperf` / `netserver` | Debian `20260929T000000Z` 快照 `netperf_2.7.0-0.1_arm64.deb` | `TCP_RR`、`UDP_RR`（同步乒乓 TPS 与均值/P50/P90/P99 微秒延迟）、`TCP_CRR`（短连接建连/拆连速率） |

两个基准程序与所需运行库均由根 [MODULE.bazel](../../../MODULE.bazel) 的 `deb_packages.members(name = "bench_net_bins")` 按不可变 Debian 快照惰性拉取并在 `MODULE.bazel.lock` 锁定 SHA-256，复用 `@guest_glibc` 运行库。Android 原生端与容器端运行**完全相同的二进制**，无构建期交叉编译开销。

## 测量路径

| 路径 | 端点 | 隔离的层次 |
|---|---|---|
| `native_lo` | Android 宿主 `127.0.0.1` 对打 | Android Linux 内核 TCP/IP 原生基准 |
| `guest_lo` | 容器内部 `127.0.0.1` 对打 | ASL syscall + 单层 guest netstack |
| `host_to_host` | `--network host` 容器（`hostinet`）↔ 宿主非回环本机 IP | ASL syscall + `hostinet` 宿主内核直通 |
| `sandbox_to_host` | `dev.gvisor.flag.network=sandbox` 容器 ↔ 宿主非回环本机 IP | 容器内网栈 + `memLinkPair`/网关栈 + 宿主内核 |
| `bridge_to_host` | Docker 缺省 `bridge` 容器 ↔ 宿主非回环本机 IP | `netring` 跨进程共享环 + 扁平化 L2/单一网关栈 + 宿主内核 |
| `bridge_c2c` | Docker 缺省 `bridge` 容器 B ↔ 容器 A | `netring` 跨进程共享环 + `engine` L2 FDB 直拷 |
| `host_to_bridge_pub` | Android 宿主 ↔ `-p` 发布端口 → `bridge` 容器 | 单一网关栈端口代理入站与 `netring` 共享环 |

## 运行方式

仅需连接已安装 Rosetta APK 的 Android 真机（`netbench` 自动经 Bazel 取预编译产物、推送宿主端、构建并缓存精简 `rosetta-netbench:latest` 镜像）：

```sh
bazel run --config=local //tools/device -- netbench --serial <真机序列号>
```

常用参数：

- `--paths LIST`：逗号分隔的路径子集，缺省 `all`（按上述 7 条路径依次运行）。
- `--duration N`：单项持续秒数，缺省 `5`；`--crr-duration N`：`TCP_CRR` 持续秒数，缺省 `3`。
- `--rounds N`：重复轮数，缺省 `1`；多轮时汇总取中位数。
- `--cpu-profile` / `--no-cpu-profile`：是否在 `host_to_host`、`sandbox_to_host`、`bridge_to_host`、`bridge_c2c` 的 TCP TX 期间采集 `dockerd` / `runsc-sandbox` / `executor` 的分进程 `user%` / `sys%` CPU 占比，缺省启用（`--cpu-profile`）。

报告输出到 `tests/build/reports/netbench-<时间>/`（包含 `identity.json`、每项原始日志、`results.json` 与 `summary.md`）；退出时自动清理所有临时容器与设备临时目录。
