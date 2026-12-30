# 网络子系统性能与开销

[文档目录](../README.md) · [容器网络](../subsystems/kernel/network.md) · [容器引擎网络](../subsystems/engine/overview.md#容器网络) · [测量方法](../testing/performance.md) · [术语表](../guide/glossary.md)

**真机 Release（全量 `opt`）实测：直通宿主网络（`--network host`）的单流 TCP RX 达到 12.60 Gbps、4 流 TX 达到 13.59 Gbps；默认 NAT 沙盒 4 流达到 7.12 Gbps。** Docker 网桥启用 `netring`（2 MiB 共享内存环 + 64 KiB `HostGSO` + 扁平化 L2 网桥 + `drainBatch` 增量刷新）后，4 流 TX 达到 3.85–3.95 Gbps 且 0 重传，同网桥容器间 `TCP_RR` 延迟为 616 µs。

---

## 现行条件与对比

### 1. 7 路径吞吐、包率与延迟对照（Release APK）

**本节用 `iperf3` 和 `netperf` 一次性测完从原生回环到 Docker 网桥、端口发布共 7 条路径的吞吐与延迟。** 结论：大流量吞吐按“宿主直通 > 默认 NAT 沙盒 > Docker 网桥”依次递减，`netring` 4 流零重传，且批量 UDP 64B 收发（51.2k PPS）反超逐包 `sendto` 的原生回环（44.6k PPS）；短板在于请求-响应延迟（`TCP_RR` / `UDP_RR`）比原生高出 3–12 倍，由系统调用跨进程往返与用户态协议栈叠加造成。

条件：Redmi `22101317C`（SM4375 / Snapdragon 4 Gen 1，Android 14 / API 34，内核 5.4.289，8 核），`rosetta-release.apk`（全量 `opt`，`debuggable=false`，最终 APK SHA-256 `1dcb970d…`；未走 `netring` 的 `sandbox_to_host` 采自同机基线 `e15be4a4` `0ed3b1cd…`，并在最终 APK 上抽检无回退）。测试入口为 `//tests/device -- netbench`（预编译 ARM64 `iperf3 3.20` + `netperf 2.7.0`，`duration=5s`、`crr_duration=3s`，3 轮取中位数）；`native_lo` 在宿主侧原生直跑同一二进制作为对照。

| 指标 | `native_lo`（原生基准） | `guest_lo`（netstack lo） | `host_to_host`（`hostinet`） | `sandbox_to_host`（`memLinkPair`） | `bridge_to_host`（`netring` + 网关） | `bridge_c2c`（`netring` L2 直拷） | `host_to_bridge_pub`（`-p` 发布） |
|---|---:|---:|---:|---:|---:|---:|---:|
| TCP 1s TX（Mbps / retx） | 10,224（9） | 4,219（0） | **5,173**（50） | **3,527**（0） | **2,501**（0） | **2,740**（1） | **3,255**（213） |
| TCP 1s RX（Mbps / retx） | 9,710（8） | 4,348（0） | **12,602**（214） | **4,593**（145） | **3,057**（224） | **2,203**（0） | **2,941**（0） |
| TCP 4s TX（Mbps / retx） | 23,841（295） | 12,072（0） | **13,587**（380） | **7,117**（59） | **3,845**（0） | **3,952**（0） | — |
| UDP 1400B RX（Mbps / PPS / 丢包）[^1] | 491 / 43.9k / 0.7% | 266 / 23.7k / 73.6% | 249 / 22.2k / 2.2% | **389 / 34.8k** / 60.7% | **390 / 35.0k** / 62.2% | **259 / 23.1k** / 69.8% | **239 / 21.9k** / 79.2% |
| UDP 64B RX（PPS / 丢包） | 44.6k / 0.3% | 44.3k / 48.1% | 23.5k / 2.5% | **42.9k** / 57.6% | **51.2k** / 60.6% | **36.7k** / 63.9% | — |
| `TCP_RR`（TPS / 均值 / P99） | 19,025 / 52.2 / 143 µs | 5,828 / 170.9 / 836 µs | **5,577 / 178.2 / 489 µs** | 2,814 / 352.2 / 751 µs | **1,771 / 562.0 / 1,181 µs** | **1,613 / 616.3 / 1,289 µs** | — |
| `UDP_RR`（TPS / 均值 / P99） | 20,200 / 49.2 / 131 µs | 4,898 / 203.4 / 971 µs | **5,460 / 182.2 / 512 µs** | 2,867 / 346.7 / 960 µs | **1,947 / 510.9 / 1,136 µs** | **1,290 / 772.4 / 1,575 µs** | — |
| `TCP_CRR`（TPS / 均值） | 1,191 / 838.7 µs | 1,104 / 903.1 µs | 694 / 1,438 µs | 472 / 2,114 µs | 322 / 3,102 µs | **388 / 2,575 µs** | — |

[^1]: `iperf3 -u -b 0` 以无限速空转持续灌包（发端 ~950–1,014 Mbps），表中的丢包率反映超出接收上限后的尾丢弃比例；受控速率流在 4 MiB 宿主 UDP 缓冲和 32 包 `recvmmsg` / `sendmmsg` 批处理下可达 389–390 Mbps（1400B）和 42.9k–51.2k PPS（64B）。

### 2. 分进程 CPU 归因（Release，TCP 1s TX 5 秒）

**本节统计单流 TCP 发送 5 秒期间各进程的 CPU 消耗，回答“每条网络路径的算力到底花在谁身上”。** 结论：`host_to_host` 单位 CPU 效率最高（40.7 Mbps / 1% CPU），约为默认 NAT 沙盒的 2 倍、Docker 网桥的 5 倍；网桥路径多出来的 CPU 主要花在 `dockerd` 转发和双端用户态协议栈上。

条件：同设备、同 `rosetta-release.apk`，运行 `//tests/device -- netbench --cpu-profile` 对单路径独立采集 `/proc/<pid>/stat`（`100% = 1 物理核`；总 CPU 计入 `dockerd`、容器 `runsc-sandbox` 和执行端，不含宿主机对端 `iperf3`）。

| 路径 | 采样吞吐 | `dockerd`（user / sys） | `runsc-sandbox`（user / sys） | 客体执行端（user / sys） | 总 CPU | 单位 CPU 吞吐 |
|---|---:|---:|---:|---:|---:|---:|
| `host_to_host`（`hostinet`） | **4,337 Mbps** | 3.0%（1.9 / 1.1） | **73.1%**（14.5 / 58.6） | 33.4%（25.9 / 7.5） | **106.5%** | **40.7 Mbps / 1%** |
| `sandbox_to_host`（`memLinkPair`） | **4,599 Mbps** | 2.6%（1.5 / 1.1） | **191.1%**（103.5 / 87.7） | 32.3%（24.0 / 8.3） | **223.4%** | **20.6 Mbps / 1%** |
| `bridge_to_host`（`netring` + 网关） | **2,577 Mbps** | **134.1%**（60.8 / 73.3） | **139.0%**（90.2 / 48.7） | 27.3%（19.7 / 7.6） | **300.4%** | **8.6 Mbps / 1%** |
| `bridge_c2c`（`netring` L2 直拷） | **2,555 Mbps** | **63.6%**（20.4 / 43.2） | **243.5%**（双容器 152.6 / 91.0） | 49.6%（双端 32.4 / 17.3） | **356.7%** | **7.2 Mbps / 1%** |

---

## 成本归因

- **宿主直通（`hostinet`，40.7 Mbps / 1% CPU）**：完全跳过用户态协议栈，数据面只剩一次 Sentry 系统调用交接和宿主内核 socket I/O（因此 `runsc-sandbox` 内核态占 58.6%）。`TCP_RR` 比原生多出的时间（178 µs vs 52 µs）正是 `platform/asl` 跨进程系统调用往返的成本。
- **默认 NAT 沙盒（`memLinkPair`，20.6 Mbps / 1% CPU）**：同进程内存链路省掉了跨进程拷贝，开销主要集中在单容器 gVisor TCP/IP 协议栈与宿主 socket 转发（`runsc-sandbox` 占 191.1%）。
- **Docker 网桥（`netring` + 扁平网关，7.2–8.6 Mbps / 1% CPU）**：
  - `RecvBatch` 直接使用 Dekker 内存屏障加 `eventfd`（不做 `runtime.Gosched()` 忙等），把控制面和低并发请求延迟压到了 562–616 µs；
  - 单方向 1 MiB 环（每容器 2 MiB，贴合手机末级缓存大小）配合每消费 48 KiB 或 8 帧即触发的 `drainBatch` 增量 `Flush()`，让 4 流 64 KiB `HostGSO` 超级帧保持 0 重传；
  - `virtualBridge` 用值类型 `[6]byte` 实现零分配 FDB 查表（真机 `opt` 微基准 79.0 ns/op、0 allocs），加上 32 包 `recvmmsg` / `sendmmsg` UDP 批处理，使 `bridge_to_host` 的 UDP 64B 跑到 51.2k PPS（高于逐包 `sendto` 原生回环的 44.6k PPS）；容器间 `bridge_c2c` 通信时，`dockerd` 只负责 `memfd → memfd` 帧直拷（63.6% CPU）。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
|---|---|
| 外部物理无线/以太网链路 | 实测以本机 `wlan0` IP 作为同机对端来剥离无线波动，尚未覆盖外网 Wi-Fi/蜂窝吞吐与高 BDP 丢包 |
| IPv6 端到端与高并发长连接 | IPv6 已在 `netring_test` 和 `gateway_test` 通过单元测试，`netbench` 真机端到端目前只测了 IPv4；千级并发连接与多容器同桥拥塞尚未压测 |
| 非 root 内核符号拆分 | 非 root 设备受 `kptr_restrict` 限制，无法按 `[kernel.kallsyms]` 函数名进一步拆分 `futex`、`epoll_pwait` 与 `eventfd` |
| Cached App Freezer 影响 | Android 14 / MIUI 长时间没有前台交互时，可能会把超 ~10 s 无新 Binder 往来的容器进程降级冻结；因此实测期间必须保持前台交互或配置电量白名单 |
