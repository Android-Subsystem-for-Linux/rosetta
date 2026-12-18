# 网络子系统性能与开销

[文档目录](../README.md) · [容器网络](../subsystems/kernel/network.md) · [容器引擎网络](../subsystems/engine/overview.md#容器网络) · [性能测量方法](../testing/performance.md) · [术语表](../guide/glossary.md)

**真机实测表明：`--network host`（`hostinet` 宿主直通）单流 TCP 吞吐达 7.27–13.07 Gbps、4 流 14.10 Gbps、`TCP_RR` 延迟 142–155 µs；采用 2 MiB `netring` 共享内存网卡 + 64 KiB `HostGSO` + 扁平化 L2 交换织网 + 单一外部 `gateway` 栈与 UDP `recvmmsg`/`sendmmsg` 批处理后，Docker `bridge_to_host` 单流 TCP 吞吐达到 2.82–3.01 Gbps（4 流 3.57 Gbps）、UDP 1400B 达到 364 Mbps / 32.5k PPS、UDP 64B 达到 46.4k PPS，`sandbox_to_host` 单流 TCP 达 2.69–3.22 Gbps（4 流 7.13 Gbps）、UDP 1400B 达 358 Mbps / 32.1k PPS、UDP 64B 达 40.0k PPS，`bridge_c2c` 容器间达到 2.31–2.34 Gbps（4 流 3.83 Gbps），`host_to_bridge_pub` 端口发布达到 2.88–3.02 Gbps。**

核心指标（Redmi `22101317C`，Snapdragon 695，Android 14 / API 34，`rosetta-debug.apk`，ARM64 8 核，完整口径见下节）：

- **宿主直通（`host_to_host`，`hostinet`）**：单流 TX/RX **7,269 / 13,070 Mbps**、4 流 **14,098 Mbps**，`TCP_RR` **6,413–7,006 TPS（142–155 µs）**，`UDP_RR` **5,411 TPS（184 µs）**；单位 CPU 吞吐效率 **43.7 Mbps / 1% CPU**（6,229 Mbps @ `runsc-sandbox` 70.3% + executor 72.2%）。
- **默认 NAT 沙盒（`sandbox_to_host`，`memLinkPair` + UDP `mmsg`）**：单流 TX/RX **2,693 / 3,224 Mbps**、4 流 **7,128 Mbps**，UDP 1400B **358 Mbps / 32.1k PPS**、UDP 64B **40.0k PPS**，`UDP_RR` **2,801 TPS（355 µs）**。
- **Docker 网桥出网（`bridge_to_host`）**：单流 TX/RX **2,818 / 3,013 Mbps**、4 流 **3,570 Mbps**，UDP 1400B **364 Mbps / 32.5k PPS**、UDP 64B **46.4k PPS**，`TCP_RR` **1,665 TPS（598 µs）**、`UDP_RR` **1,610 TPS（618 µs）**；CPU 归因采样下 **2,891 Mbps** 耗 `dockerd` 133.8% + `runsc-sandbox` 115.0% + executor 51.6%（**9.6 Mbps / 1% CPU**）。
- **同网桥容器互联（`bridge_c2c`）**：单流 TX/RX **2,308 / 2,338 Mbps**（0 重传）、4 流 **3,829 Mbps**（2 重传）；`dockerd` 仅执行 L2 FDB `memfd → memfd` 帧直拷，用户态 CPU 占 **32.8%**（总 94.7%）。
- **端口发布（`host_to_bridge_pub`）**：宿主机通过 `-p 127.0.0.1:15231:15231` 访问桥接容器，单流 TX/RX 达 **3,024 / 2,882 Mbps**（RX 0 重传），UDP 1400B **257 Mbps / 22.9k PPS**。

---

## 1. 全路径真机吞吐、包率与延迟对照

条件：Redmi `22101317C`（Snapdragon 695，Android 14 / API 34，内核 `5.4.289`，8 核），`rosetta-debug.apk`（`debuggable=true`，Go `fastbuild`），工具为 `//tools/device -- netbench`，同一份预编译 ARM64 `iperf3 3.20` + `netperf 2.7.0`（`@bench_net_bins` + `@guest_glibc`），测试时长 `duration=5s`、`crr_duration=3s`；`native_lo` 在 Android 宿主侧原生直接运行同一二进制作基准。

| 指标 | `native_lo`（原生基准） | `guest_lo`（netstack lo） | `host_to_host`（`hostinet`） | `sandbox_to_host`（`memLinkPair`） | `bridge_to_host`（`netring` + 扁平网关） | `bridge_c2c`（`netring` L2 直拷） | `host_to_bridge_pub`（`-p` 发布） |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| TCP 1s TX（Mbps / retx） | 8,949（5） | 4,266（0） | **7,269**（144） | **2,693**（0） | **2,818**（1） | **2,308**（0） | **3,024**（169） |
| TCP 1s RX（Mbps / retx） | 8,495（4） | 3,780（0） | **13,070**（206） | **3,224**（229） | **3,013**（164） | **2,338**（0） | **2,882**（0） |
| TCP 4s TX（Mbps / retx） | 22,818（296） | 11,602（0） | **14,098**（325） | **7,128**（35） | **3,570**（45） | **3,829**（2） | — |
| UDP 1400B RX（Mbps / PPS / 丢包） | 491 / 43.8k / 0.9% | 254 / 22.7k / 75.3% | 260 / 23.2k / 4.9% | **358 / 32.1k** / 63.1% | **364 / 32.5k** / 61.4% | 233 / 20.8k / 69.5% | **257 / 22.9k** / 74.7% |
| UDP 64B RX（PPS / 丢包） | 45.3k / 1.7% | 45.8k / 44.5% | 26.7k / 5.7% | **40.0k** / 60.0% | **46.4k** / 62.8% | 29.5k / 67.0% | — |
| `TCP_RR`（TPS / 均值 / P99） | 19,330 / 51.5 µs / 137 µs | 5,691 / 175 µs / 896 µs | **6,413 / 155 µs / 422 µs** | 2,413 / 410 µs / 1,039 µs | **1,665 / 598 µs / 1,247 µs** | 1,027 / 970 µs / 1,900 µs | — |
| `UDP_RR`（TPS / 均值 / P99） | 20,228 / 49.2 µs / 130 µs | 4,775 / 209 µs / 968 µs | **5,411 / 184 µs / 532 µs** | 2,801 / 355 µs / 828 µs | **1,610 / 618 µs / 1,273 µs** | 951 / 1,048 µs / 2,450 µs | — |
| `TCP_CRR`（TPS / 均值） | 1,207 / 827 µs | 1,095 / 911 µs | 669 / 1,491 µs | 459 / 2,173 µs | 326 / 3,065 µs | 357 / 2,797 µs | — |

[^1]: `iperf3 -u -b 0` 以无限速空转方式持续灌包（发端速率 ~950–1,014 Mbps），表中丢包率反映超出接收端处理上限的尾丢弃比例，而带速率控制与拥塞控制的 QUIC/HTTP/3 流在 4 MiB 宿主 UDP 缓冲与 32 包 `recvmmsg`/`sendmmsg` 批处理下可达 358–364 Mbps（1400B）/ 40.0k–46.4k PPS（64B）量级。

---

## 2. 分进程 CPU 归因（TCP 1s TX 持续 6 秒）

条件：同设备 Redmi `22101317C`、同 `rosetta-debug.apk`、`//tools/device -- netbench` 独立单路径 `TCP 1s TX` 6 秒 `/proc/<pid>/stat` 采样（`100% = 1 物理核`）。

| 路径 | 采样吞吐 | `dockerd`（user / sys） | 容器 `runsc-sandbox`（user / sys） | 客体执行端（user / sys） | 主要进程总 CPU | 单位 CPU 吞吐 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `host_to_host`（`hostinet`） | **6,229 Mbps** | 3.2%（2.0 / 1.2） | **70.3%**（21.3 / 49.1） | 72.2%（54.0 / 18.2） | **142.5%** | **43.7 Mbps / 1%** |
| `sandbox_to_host`（`memLinkPair`） | **3,345 Mbps** | 2.4%（1.9 / 0.5） | **174.7%**（96.9 / 77.8） | 54.5%（43.4 / 11.1） | **229.2%** | **14.6 Mbps / 1%** |
| `bridge_to_host`（`netring` + 扁平网关） | **2,891 Mbps** | **133.8%**（62.9 / 70.9） | **115.0%**（74.8 / 40.2） | 51.6%（39.9 / 11.8） | **300.4%** | **9.6 Mbps / 1%** |
| `bridge_c2c`（`netring` L2 直拷） | **2,385 Mbps** | **94.7%**（32.8 / 61.9） | **242.8%**（双容器合计 152.3 / 90.4） | 72.0%（51.1 / 20.9） | **409.5%** | **5.8 Mbps / 1%** |

### 成本构成说明

1. **`host_to_host` 消除用户态协议栈，逼近原生**：数据面仅剩一次 Sentry 系统调用交接加宿主内核 socket I/O（`runsc-sandbox` 仅 70.3% 且多为宿主内核态 `sys=49.1%`），单流 RX（13.07 Gbps）已持平原生回环，4 流达 14.10 Gbps；`TCP_RR` 与原生的差值（142–155 µs vs 51.5 µs，约 +90–100 µs）对应 `platform/asl` 跨进程系统调用往返成本。
2. **`netring` + `HostGSO 64 KiB` + 扁平化网关消除 `dockerd` 瓶颈**：将旧版 1500 B `AF_UNIX SOCK_DGRAM` + `fdbased` 与中间层 netstack/veth/iptables 替换为 2 MiB `memfd` 共享环（单槽 64 KiB 超级帧）和树外 L2 `virtualBridge` 直连单一 `gateway` 栈后，`bridge_to_host` 与 `bridge_c2c` 的单流吞吐均跃升至 **2.3–3.9 Gbps**，重传归近于零，`bridge_c2c` 中 `dockerd` 用户态 CPU 仅占 **32.8%**。
3. **UDP 突发经 4 MiB 缓冲与 `recvmmsg`/`sendmmsg` 合批大幅提速，单包 RTT 仍受逐次系统调用约束**：通过将宿主 UDP 收发缓冲调至 4 MiB、入向池化 `recvmmsg`（32 包/批）、出向自适应 `sendmmsg` 突发合批及 `memLink` 1024 槽有界背压，`sandbox_to_host` 与 `bridge_to_host` 的 UDP 1400B 接收吞吐跃升至 **358–364 Mbps（32.1k–32.5k PPS）**、UDP 64B 达 **40.0k–46.4k PPS**（其中 `bridge_to_host` 64B 包率已持平乃至小幅超过逐包 `sendto` 的原生回环 45.3k PPS），而 `UDP_RR` 经单包直发快路径未引入额外协程交接延迟（`sandbox_to_host` 355 µs、`bridge_to_host` 618 µs）。`TCP_RR`/`UDP_RR` 单次往返仍必须穿越 `platform/asl` 系统调用交接（`bridge` 路径额外穿越 1–2 次跨进程 `netring` 唤醒与用户态协议解析）。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
| --- | --- |
| Release APK 真机数据 | 上表全部为 `rosetta-debug.apk`（`debuggable=true`）结果；Release APK 的吞吐与 CPU 归因尚未单独补采 |
| 外部物理无线/以太网链路与多机互测 | `host_to_host` / `sandbox_to_host` / `bridge_to_host` 均以设备本地 `wlan0` IP 作同机对端以剥离无线信道波动，未覆盖外网 Wi-Fi/蜂窝吞吐与高 BDP 丢包场景 |
| IPv6 端到端吞吐基准与高并发连接压测 | IPv6 已在 `netring_test` 验证 4 MiB `HostGSO` 流并在 `gateway_test` 验证 DNS/ICMPv6/NAT 语义（`gateway_test` 4 MiB `memLink` 流覆盖 IPv4），`netbench` 真机端到端仅测 IPv4；千级并发长连接与多容器同桥拥塞尚未压测 |
| `debuggable` 下 MIUI/Android Cached App Freezer 干扰 | 测试设备在非活跃屏状态下可能对长时间无 Binder 往来的容器 Sentry 触发 10 秒冻结（属宿主进程管理行为，不影响网络数据面本身）；实测需在设备前台唤醒状态下执行 |
