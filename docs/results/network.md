# 网络子系统性能与开销

[文档目录](../README.md) · [容器网络](../subsystems/kernel/network.md) · [容器引擎网络](../subsystems/engine/overview.md#容器网络) · [性能测量方法](../testing/performance.md) · [术语表](../guide/glossary.md)

**真机 Release（全量 `opt`）实测表明：`--network host`（`hostinet` 宿主直通）单流 TCP RX 达 12.60 Gbps、4 流 TX 达 13.59 Gbps、`TCP_RR` 178 µs；默认 NAT 沙盒（`sandbox_to_host`）单流 TCP 达 3.53–4.59 Gbps、4 流 7.12 Gbps；采用每方向 1 MiB（单容器 2 MiB）`netring` 共享内存环 + 64 KiB `HostGSO` + 扁平化 L2 交换织网 + 单一外部 `gateway` 栈、并移除 `netring` `runtime.Gosched()` 忙等与启用 `drainBatch` 增量 `Flush()` 后，Docker `bridge_to_host` 单流 TCP TX/RX 达 2.50 / 3.06 Gbps、4 流 TX 达 3.85 Gbps（0 重传）、UDP 64B 达 51.2k PPS、`TCP_RR` 562 µs、`UDP_RR` 511 µs，`bridge_c2c` 容器间单流 TX 达 2.74 Gbps、4 流 TX 达 3.95 Gbps（0 重传）、`TCP_RR` 616 µs（较优化前降 33.1%）、`dockerd` CPU 降至 63.6%（较优化前降 37.8%），`host_to_bridge_pub` 端口发布达 3.25 / 2.94 Gbps。**

核心指标（Redmi `22101317C`，Snapdragon 695 / SM4375，Android 14 / API 34，`rosetta-release.apk` 全量 `opt`，ARM64 8 核，3 轮中位数，完整口径见下节）：

- **宿主直通（`host_to_host`，`hostinet`）**：单流 TX/RX **5,173 / 12,602 Mbps**、4 流 **13,587 Mbps**，`TCP_RR` **5,577 TPS（178.2 µs）**，`UDP_RR` **5,460 TPS（182.2 µs）**；CPU 归因采样下 **4,337 Mbps** 耗 `runsc-sandbox` 73.1% + 执行端 33.4%（**40.7 Mbps / 1% CPU**）。
- **默认 NAT 沙盒（`sandbox_to_host`，`memLinkPair` + UDP `mmsg`）**：单流 TX/RX **3,527 / 4,593 Mbps**、4 流 **7,117 Mbps**，UDP 1400B **389 Mbps / 34.8k PPS**、UDP 64B **42.9k PPS**，`TCP_RR` **2,814 TPS（352.2 µs）**、`UDP_RR` **2,867 TPS（346.7 µs）**；CPU 归因下 **4,599 Mbps** 耗 `runsc-sandbox` 191.1% + 执行端 32.3%（**20.6 Mbps / 1% CPU**）。
- **Docker 网桥出网（`bridge_to_host`）**：单流 TX/RX **2,501 / 3,057 Mbps**、4 流 **3,845 Mbps**（0 重传），UDP 1400B **390 Mbps / 35.0k PPS**、UDP 64B **51.2k PPS**，`TCP_RR` **1,771 TPS（562.0 µs）**、`UDP_RR` **1,947 TPS（510.9 µs）**；CPU 归因采样下 **2,577 Mbps** 耗 `dockerd` 134.1% + `runsc-sandbox` 139.0% + 执行端 27.3%（**8.6 Mbps / 1% CPU**）。
- **同网桥容器互联（`bridge_c2c`）**：单流 TX/RX **2,740 / 2,203 Mbps**、4 流 **3,952 Mbps**（0 重传），`TCP_RR` **1,613 TPS（616.3 µs）**、`UDP_RR` **1,290 TPS（772.4 µs）**、`TCP_CRR` **388 TPS（2,575 µs）**；`dockerd` 仅执行 L2 FDB `memfd → memfd` 帧直拷，总 CPU **63.6%**（user 20.4% / sys 43.2%），整体单位 CPU 吞吐 **7.2 Mbps / 1% CPU**。
- **端口发布（`host_to_bridge_pub`）**：宿主机通过 `-p 127.0.0.1:15231:15231` 访问桥接容器，单流 TX/RX 达 **3,255 / 2,941 Mbps**（RX 0 重传），UDP 1400B **239 Mbps / 21.9k PPS**。

---

## 1. 全路径真机吞吐、包率与延迟对照（Release）

条件：Redmi `22101317C`（Snapdragon 695 / SM4375，Android 14 / API 34，内核 `5.4.289`，8 核：2×Cortex-A78 + 6×Cortex-A55），`rosetta-release.apk`（全量 `opt`，`debuggable=false`，分支 `feat/bt-idle-isolation-netring-opt`，最终 APK SHA-256 `1dcb970d...`），工具为 `//tools/device -- netbench`，预编译 ARM64 `iperf3 3.20` + `netperf 2.7.0`（`@bench_net_bins` + `@guest_glibc`），`duration=5s`、`crr_duration=3s`、3 轮中位数；`native_lo` 在 Android 宿主侧原生直接运行同一二进制作基准。`sandbox_to_host` 路径不经 `netring` / `virtualBridge`，表中采用同机同分支 Stage 0 基线 `rosetta-release.apk`（`e15be4a4`，SHA-256 `0ed3b1cd...`）的 3 轮中位数（在最终 APK 上抽检单流/4 流无回退）。

| 指标 | `native_lo`（原生基准） | `guest_lo`（netstack lo） | `host_to_host`（`hostinet`） | `sandbox_to_host`（`memLinkPair`） | `bridge_to_host`（`netring` + 扁平网关） | `bridge_c2c`（`netring` L2 直拷） | `host_to_bridge_pub`（`-p` 发布） |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| TCP 1s TX（Mbps / retx） | 10,224（9） | 4,219（0） | **5,173**（50） | **3,527**（0） | **2,501**（0） | **2,740**（1） | **3,255**（213） |
| TCP 1s RX（Mbps / retx） | 9,710（8） | 4,348（0） | **12,602**（214） | **4,593**（145） | **3,057**（224） | **2,203**（0） | **2,941**（0） |
| TCP 4s TX（Mbps / retx） | 23,841（295） | 12,072（0） | **13,587**（380） | **7,117**（59） | **3,845**（0） | **3,952**（0） | — |
| UDP 1400B RX（Mbps / PPS / 丢包）[^1] | 491 / 43.9k / 0.7% | 266 / 23.7k / 73.6% | 249 / 22.2k / 2.2% | **389 / 34.8k** / 60.7% | **390 / 35.0k** / 62.2% | **259 / 23.1k** / 69.8% | **239 / 21.9k** / 79.2% |
| UDP 64B RX（PPS / 丢包） | 44.6k / 0.3% | 44.3k / 48.1% | 23.5k / 2.5% | **42.9k** / 57.6% | **51.2k** / 60.6% | **36.7k** / 63.9% | — |
| `TCP_RR`（TPS / 均值 / P99） | 19,025 / 52.2 µs / 143 µs | 5,828 / 170.9 µs / 836 µs | **5,577 / 178.2 µs / 489 µs** | 2,814 / 352.2 µs / 751 µs | **1,771 / 562.0 µs / 1,181 µs** | **1,613 / 616.3 µs / 1,289 µs** | — |
| `UDP_RR`（TPS / 均值 / P99） | 20,200 / 49.2 µs / 131 µs | 4,898 / 203.4 µs / 971 µs | **5,460 / 182.2 µs / 512 µs** | 2,867 / 346.7 µs / 960 µs | **1,947 / 510.9 µs / 1,136 µs** | **1,290 / 772.4 µs / 1,575 µs** | — |
| `TCP_CRR`（TPS / 均值） | 1,191 / 838.7 µs | 1,104 / 903.1 µs | 694 / 1,438 µs | 472 / 2,114 µs | 322 / 3,102 µs | **388 / 2,575 µs** | — |

[^1]: `iperf3 -u -b 0` 以无限速空转方式持续灌包（发端速率 ~950–1,014 Mbps），表中丢包率反映超出接收端处理上限的尾丢弃比例，而带速率控制与拥塞控制的 QUIC/HTTP/3 流在 4 MiB 宿主 UDP 缓冲与 32 包 `recvmmsg`/`sendmmsg` 批处理下可达 389–390 Mbps（1400B）/ 42.9k–51.2k PPS（64B）量级。

---

## 2. 分进程 CPU 归因（Release，TCP 1s TX 持续 5 秒）

条件：同设备 Redmi `22101317C`、同 `rosetta-release.apk`（`sandbox_to_host` 取同机 Stage 0 基线 `rosetta-release.apk`）、`//tools/device -- netbench --cpu-profile` 独立单路径 `TCP 1s TX` 5 秒 `/proc/<pid>/stat` 采样（`100% = 1 物理核`；主要进程总 CPU 含 `dockerd`、容器 `runsc-sandbox` 与客体执行端，不含宿主机对端 `iperf3` 服务端进程与常驻内置控制台容器）。

| 路径 | 采样吞吐 | `dockerd`（user / sys） | 容器 `runsc-sandbox`（user / sys） | 客体执行端（user / sys） | 主要进程总 CPU | 单位 CPU 吞吐 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `host_to_host`（`hostinet`） | **4,337 Mbps** | 3.0%（1.9 / 1.1） | **73.1%**（14.5 / 58.6） | 33.4%（25.9 / 7.5） | **106.5%** | **40.7 Mbps / 1%** |
| `sandbox_to_host`（`memLinkPair`） | **4,599 Mbps** | 2.6%（1.5 / 1.1） | **191.1%**（103.5 / 87.7） | 32.3%（24.0 / 8.3） | **223.4%** | **20.6 Mbps / 1%** |
| `bridge_to_host`（`netring` + 扁平网关） | **2,577 Mbps** | **134.1%**（60.8 / 73.3） | **139.0%**（90.2 / 48.7） | 27.3%（19.7 / 7.6） | **300.4%** | **8.6 Mbps / 1%** |
| `bridge_c2c`（`netring` L2 直拷） | **2,555 Mbps** | **63.6%**（20.4 / 43.2） | **243.5%**（双容器合计 152.6 / 91.0） | 49.6%（双端合计 32.4 / 17.3） | **356.7%** | **7.2 Mbps / 1%** |

### 成本构成与 `netring` 数据面优化

1. **`host_to_host` 消除用户态协议栈，逼近原生**：数据面仅剩一次 Sentry 系统调用交接加宿主内核 socket I/O（`runsc-sandbox` 仅 73.1% 且以宿主内核态 `sys=58.6%` 为主），单流 RX（12.60 Gbps）持平原生回环，4 流达 13.59 Gbps；`TCP_RR` 与原生的差值（178 µs vs 52 µs，约 +126 µs）对应 `platform/asl` 跨进程系统调用往返成本。
2. **消除 `netring` `runtime.Gosched()` 调度风暴（`RecvBatch` 直走 Dekker + `eventfd`，满环退避改 `50 µs` 休眠）**：
   - 归因显示，旧实现在 `spinForFrames`（50 µs 预算内逐次 `runtime.Gosched()`）中于 `TCP_RR` 命中率近乎 0%（`bridge_to_host` host `0/7,136`、`bridge_c2c` 四端合计 `3/18,952`），却空转触发近百万次 `Gosched`；`bridge_c2c` 1 流 TX 下仅 `dockerd` 两端 5 秒内就触发 147.6 万次 `rxSpinIters`，`simpleperf` 证实 `dockerd` 有效 `runtime.memmove` 仅占 4.77%，调度器锁（`runtime.lock2`/`unlock2`/`casgstatus`）、`[vdso] __kernel_clock_gettime` 与内核态主导其余 CPU。
   - 移除 `spinForFrames` 与 `backoffPush` 的 32 次 `Gosched` 后，真机 3 轮交替 A/B 下 `bridge_c2c` `dockerd` 1s TX CPU 由 93.4% 降至 59.4%（**-36.4%**；完整回归由基线 102.2% 降至 **63.6%，-37.8%**），`bridge_c2c` `TCP_RR` 由 921 µs 降至 **616 µs（-33.1%）**、`UDP_RR` 由 1,032 µs 降至 **772 µs（-25.1%）**，`bridge_to_host` `TCP_RR`/`UDP_RR` 亦分别降低 7.4% 与 17.8%。
3. **`drainBatch` 增量 `c.rx.Flush()` 消除 1 MiB 环停等乒乓**：
   - 单方向 1 MiB 环仅能容纳 15 个 65,014 B GSO 超级帧；旧实现等到整批（最多 32 帧或环空）处理完才统一 `c.rx.Flush()`，导致 4 流 TX 隔离计数下出现 `txPushFull=101,180`（`bridge_to_host`）与 `204,784`（`bridge_c2c`）并伴随丢帧重传。
   - 改为每消费累计 `48 KiB` 或 `8` 帧即刻 `c.rx.Flush()` 后，隔离计数 `txPushFull` 骤降 95%–99.5%（`txDrops` 归零），3 轮交替 A/B 下 `bridge_to_host` 4 流 TX 提升 **+7.5%**（重传 45 → 1）、1 流 RX 提升 **+41.9%**（最终回归 4 流 TX 达 **3,845 Mbps / 0 重传**），`bridge_c2c` 4 流 TX 提升 **+7.2%**（最终回归 **3,952 Mbps / 0 重传**）。
   - 条件评估 `DefaultRingSize` 翻倍（`1 MiB → 2 MiB`）的 3 轮交替 A/B 仅使 4 流 TX 再增 +0.9%–+1.2%（未达 10% 门禁），反而因超出 Snapdragon 695 末级缓存使 `bridge_to_host` 1 流 RX 劣化 -25.8% 且增加每容器 2 MiB 共享内存占用，已回滚保留每方向 1 MiB（单容器 2 MiB）默认环容量。
4. **`virtualBridge` 零分配 FDB 与 UDP 批处理**：
   - 将 `virtualBridge.fdb` 键由 `tcpip.LinkAddress`（`string`）改为值类型 `[6]byte` 并在 `bridgeGateLink.deliverFrame` 合并单次 `RLock` 后，真机 ARM64 `opt` 微基准中 `BenchmarkVirtualBridgeFDBLookup`（138.6 → **79.0 ns/op**）与 `BenchmarkVirtualBridgeHandlePortFrameGateway`（398.8 → **306.2 ns/op**）均由 `1 allocs/op` 降至 **`0 allocs/op`**。
   - UDP 突发经 4 MiB 宿主收发缓冲、32 包 `recvmmsg` 与自适应 `sendmmsg` 批处理，使 `bridge_to_host` UDP 64B 包率达 **51.2k PPS**（超过逐包 `sendto` 的原生回环 44.6k PPS），`bridge_c2c` UDP 64B 提升至 **36.7k PPS**。

---

## 3. Debug APK 历史参考边界

同设备 Redmi `22101317C` 下 `rosetta-debug.apk`（`debuggable=true`，Go `fastbuild`，优化前）的实测作为构建模式差异参考：由于 `debuggable` 下 ART/Employee 进程启动与 Go `fastbuild` 非优化代码开销更高，此前 `rosetta-debug.apk` 的 `sandbox_to_host` 单流 TX/RX 为 2,693 / 3,224 Mbps（Release 为 3,527 / 4,593 Mbps），`bridge_to_host` 4 流 TX 为 3,570 Mbps（45 重传；优化后 Release 为 3,845 Mbps / 0 重传），`bridge_c2c` `TCP_RR` 为 970 µs、`dockerd` CPU 为 94.7%（优化后 Release 分别改善至 616 µs 与 63.6%）。两套构建模式数据不混表对比。

---

## 4. 覆盖缺口

| 未覆盖项 | 当前边界 |
| --- | --- |
| 外部物理无线/以太网链路与多机互测 | `host_to_host` / `sandbox_to_host` / `bridge_to_host` 均以设备本地 `wlan0` IP 作同机对端以剥离无线信道波动，未覆盖外网 Wi-Fi/蜂窝吞吐与高 BDP 丢包场景 |
| IPv6 端到端吞吐基准与高并发连接压测 | IPv6 已在 `netring_test` 验证 4 MiB `HostGSO` 流并在 `gateway_test` 验证 DNS/ICMPv6/NAT 语义（`gateway_test` 4 MiB `memLink` 流覆盖 IPv4），`netbench` 真机端到端仅测 IPv4；千级并发长连接与多容器同桥拥塞尚未压测 |
| 非 root 设备 `simpleperf` 内核符号解析 | Redmi `22101317C` 非 root 环境下 `/proc/sys/kernel/kptr_restrict` 屏蔽 `[kernel.kallsyms]` 函数名，内核侧只能给出总占比与地址热点，无法逐符号拆分 `futex`/`epoll_pwait`/`eventfd`（用户态 `libgojni.so` 已通过 `.gopclntab` 完成符号化） |
| MIUI / Android 14 Cached App Freezer 干扰 | 测试设备在长时间无前台触摸交互或卸载重装未加入电量白名单时，系统可能将无新 Binder 往来超 ~10 秒的容器 `runsc-sandbox` 降级至 `bg` 并触发冻结（`host_to_host`、`guest_lo`、`sandbox_to_host` 与 `bridge_to_host` 均会受影响，属宿主进程管理行为，不影响网络数据面本身）；实测需保持屏幕前台交互并配置 `deviceidle whitelist` |
