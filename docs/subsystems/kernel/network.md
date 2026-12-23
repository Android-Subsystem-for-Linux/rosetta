# 容器网络

[文档目录](../../README.md) · [内核装配](capabilities.md) · [checkpoint](checkpoint.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/netstack/` · `framework/foundation/kotlin/src/main/kotlin/com/github/asl/foundation/net/` · `contracts/abi/go/netring/` · `runtime/engine/go/` · `runtime/core/go/sentry/pkg/sentry/boot/`

**容器默认有一张 `eth0`，经 Sentry 进程内的用户态 NAT 网关访问外网：guest 的 TCP、UDP 与 ping 由 App UID 的普通 Android socket 发出，DNS 交给 Android 解析器，不需要 root、TUN 或 VpnService。需要接近原生的吞吐与延迟时可选 `host` 模式（经 gVisor `hostinet` 直通 Android 宿主内核网络栈）。IPv4 与 IPv6 同时可用，IPv6 的可达性跟随 Android 当前网络。在 `none` 模式下，容器引擎还可通过 `SentryControl` 动态加入基于共享内存环（`netring`）的虚拟网卡（接入 Docker bridge）或建立宿主与容器之间的连接与转发。**

```mermaid
flowchart TB
    Client["Android 侧客户端"] -->|"如 127.0.0.1:8080"| Publish["发布端口监听器"]
    subgraph Sentry["Sentry 进程"]
        App["容器内 guest 程序"] --> Guest["guest netstack（CUBIC）<br/>eth0 10.0.2.100/24 · fd00::100/64"]
        Guest <-->|"memLinkPair（双协程 · 64 KiB GSO）"| GW["网关 netstack（混杂模式 · CUBIC）<br/>路由 10.0.2.2 / fd00::2<br/>DNS 10.0.2.3 / fd00::3"]
        GW --> NAT["TCP 转发（128 KiB 池化缓冲）· UDP/ping 映射 · DNS 解析"]
    end
    Publish --> GW
    NAT --> Socket["Android 宿主 socket（App UID）"]
    Socket --> Net["Android 网络（Wi-Fi / 蜂窝 / VPN）"]
```

`sandbox` 模式的网关是一个独立的 gVisor netstack，与 guest 的 netstack 同在 Sentry 进程，经一对进程内内存链路 `memLinkPair`（1024 槽独立收发队列、5 ms 有界背压、零 `DeepClone`、`HostGSOSupported` 64 KiB 超级包与收发校验和卸载，双方 TCP 均启用 CUBIC 拥塞控制）相连。它在混杂模式下接收发往任意地址的包，在 Android 上为每条流打开一个 socket，再以原目的地址为源把应答写回 guest。这是 slirp4netns 与 gVisor netstack 转发器的做法：guest 看到的是一台普通路由器后的局域网，Android 看到的是 App 自己发起的连接。

## 网络模式

| 输入 | 取值 |
|---|---|
| OCI annotation `dev.gvisor.flag.network` | `sandbox`（缺省）：lo 加经网关出网的 eth0；`none`：只有 lo，运行时可以再[加入网卡](#加入的网卡)；`host`：直通 Android 宿主内核网络栈（见[宿主直通模式](#宿主直通模式host)） |
| 宿主 CLI 全局 `--network sandbox\|none\|host` | 写入新容器的这个 annotation；与配置中的不同值冲突时报错，见 [DevTools CLI](../devtools/overview.md#runsc-命令参考) |
| `dev.asl.network.extra-nics` | 只能与 `none` 一起使用，`eth0` 的名字归网关，见[额外测试网卡](#额外测试网卡) |
| `dev.asl.network.ports` | 只能与 `sandbox` 一起使用（`host` 模式直接共享宿主端口空间），见[发布端口](#发布端口) |
| `dev.asl.network.bind` / 宿主 CLI `--network-bind` | 按容器将出站流量与 DNS 绑定到指定 Android 网络（`wifi`\|`cellular`\|`ethernet`\|`vpn`\|`bluetooth`\|`usb`\|`iface:<接口名>`），覆盖 `sandbox`、`host` 与 Docker `bridge`，见[多网络路由绑定](#多网络路由绑定devaslnetworkbind) |

只有初始网络命名空间使用上述配置；guest 新建的网络命名空间仍只有 `lo`。[gVisor 上游测试](../../testing/upstream-tests.md)与上游 runner 一样用 `none` 运行。

### 宿主直通模式（`host`）

`dev.gvisor.flag.network=host`（对应 `docker run --network host` 或 `devtools runsc --network=host`）为初始网络命名空间装载 gVisor `hostinet`：guest 的 `socket`/`connect`/`send`/`recv`/`epoll` 直接映射为 App UID 的 Android 宿主内核 socket，不经用户态 netstack 或转发协程，直接利用宿主内核的 TCP/UDP、GSO/GRO 与硬件校验和卸载，吞吐与延迟实测见[网络性能与开销](../../results/network.md)。

| 适配环节 | 实现方式 |
|---|---|
| 网卡与地址查询 | Android SELinux 阻止 App 进程通过 `NETLINK_ROUTE` 查询 `RTM_GETLINK`/`RTM_GETADDR` 与读取 `/proc/net/{dev,if_inet6}`；`boot/hostinet_provider.go` 经 Bionic `getifaddrs(3)`（500 ms 快照缓存）配合无绑定 `RTM_GETROUTE`（受阻时由全局地址自动合成路由）通过 `hostinet.InterfaceProvider` 供给网卡、地址与路由表，并跳过受阻的 `/proc/net/dev` 统计读取；IPv6 可用性在 `/proc/net/if_inet6` 不可读时回落到 `AF_INET6` socket 探测 |
| 透明本地 DNS | Sentry 在 Android `127.0.0.1` / `[::1]` 临时端口启动 `gateway.ServeLocalDNS`（与网关 DNS 共用同一 Android `netd` `android_res_nsend` 全类型解析与网络绑定实现），并通过 `hostinet.AddrRewriter` 在 `Connect`/`SendMsg`/`RecvMsg`/`GetPeerName` 上将客体发往 `10.0.2.3:53`、`127.0.0.53:53` 与 `[fd00::3]:53`（含双栈 IPv4-mapped `::ffff:*`）的 UDP/TCP DNS 流量透明重定向至本地代理并在回包时还原源地址 |
| 多网络出站绑定 | `hostinet.Stack.SetSocketBinder` 装配 `gateway.HostSocketBinder`，在 `Connect` 首次建连与带目的地址的 `SendMsg` 前将非回环、非未指定出站宿主 socket（含 TCP/UDP/ICMP）经 `android_setsocknetwork` 绑定到容器目标网络，并在每条 `hostinet.Socket` 上原子缓存已绑定的 `net_handle_t` 实现稳态零 fwmarkd IPC |
| 控制面与限制 | 不支持 `dev.asl.network.ports`、`dev.asl.network.extra-nics`、动态 `addNetworkInterface`/`addRoute`/`redirect`（返回 `EOPNOTSUPP`）以及 `Checkpoint`/`Restore`（宿主内核 socket 状态不可序列化）；`Connect` 直接拨号宿主地址；容器与 Android 宿主共享端口空间，监听低于 1024 的特权端口受 Android App UID 限制返回 `EACCES` |

## 地址

地址沿用 slirp4netns 的约定，两个地址族各一套，静态配置在 `eth0` 上，不经 DHCP、SLAAC 或路由通告。

| IPv4 | IPv6 | 用途 |
|---|---|---|
| `10.0.2.100/24` | `fd00::100/64` | guest 的 `eth0`；默认路由经网关 |
| `10.0.2.2` | `fd00::2` | 网关自己：回应 ping；`10.0.2.2` 也是发布端口连接在 guest 里的来源 |
| `10.0.2.3` | `fd00::3` | DNS 服务器。rootfs 的 `/etc/resolv.conf` 由调用方提供，写 `nameserver 10.0.2.3`，见 [rootfs](assets-and-rootfs.md) |
| `0/8`、`127/8`、`169.254/16`、`224/4` 及以上、子网内的其他地址 | `::`、`::1`、`fe80::/10`、`ff00::/8`、`::ffff:0:0/96`、子网内的其他地址 | 不转发，像路由器那样静默丢弃 |

`eth0` 的 MTU 是 1500，没有链路本地地址。`10.0.2.2` 与 `fd00::2` 不映射到 Android 的回环地址，guest 访问不到只监听 Android `127.0.0.1` 或 `::1` 的服务；与 Podman 对 slirp4netns 的缺省设置相同。Android 的局域网地址按普通外部地址转发；Android 模拟器的网络也是 `10.0.2.0/24`，与 guest 子网重叠，模拟器自己的 IPv4 地址因此不可达。

guest 的 IPv6 地址是唯一本地地址（ULA）。glibc、musl 按 RFC 6724 选择目的地址，名字同时有 A 与 AAAA 时先连 IPv4；只有 AAAA 的名字走 IPv6。Android 没有 IPv6 网络时，guest 的 IPv6 连接立即以 `ENETUNREACH` 失败，见下文的转发规则。

## 转发规则

| 协议 | 行为 |
|---|---|
| TCP | 收到 SYN 后先用 Android socket 连接目的地址，连上才与 guest 完成握手，再双向转发；半关闭各方向独立传递，一侧复位时另一侧也复位。连接失败时 `ECONNREFUSED` 回 RST，超时不回包，由 guest 按自己的重传超时结束；不可达类错误按下表回 ICMP。正在连接的 SYN 最多 1024 个，与 Linux 的 `tcp_max_syn_backlog` 缺省值相同，超出的丢弃由 guest 重传 |
| UDP | guest 的每个源地址与端口对应一个 Android socket（尽力调大 `SO_RCVBUF`/`SO_SNDBUF` 至 4 MiB，由内核按 `rmem_max`/`wmem_max` 钳制）。映射与目的地址无关，只接收 guest 联系过的对端地址与端口发来的报文（RFC 4787），与 Linux MASQUERADE 的外部行为一致。入向采用池化 `recvmmsg`（32 包/批，空闲等待时不占批量缓冲）保留逐包 TTL/跳数限制（回包减一）；出向对单包请求/应答直发以保持低延迟，对 QUIC/流式突发按需启用 `sendmmsg` 批量发送，发送队列满时按路由器丢包，不可达类错误按下表回 ICMP |
| ping | 经 Android 的 ICMP 与 ICMPv6 数据报 socket 只转发 echo；Android 内核改写的标识符在应答里换回 guest 的值。发往网关与 DNS 地址的 echo 由网关应答 |

Android socket 的不可达错误换成路由器的 ICMP 错误，源地址是同族的网关地址：

| Android 错误 | ICMPv4 | ICMPv6（RFC 4443） | guest 看到 |
|---|---|---|---|
| `ENETUNREACH`、`ENETDOWN` | 网络不可达 | 无路由（代码 0） | `ENETUNREACH` |
| `EHOSTUNREACH`、`EHOSTDOWN` | 主机不可达 | 地址不可达（代码 3） | `EHOSTUNREACH` |
| `EACCES`、`EPERM` | 管理禁止（代码 13） | 管理禁止（代码 1） | `EHOSTUNREACH`，gVisor 对两族的管理禁止都这样报告 |

上游 gVisor 的 IPv6 只处理收到的代码 0 与 4，[gVisor 分支](../../development/forks.md#gvisor-补丁系列)补上代码 1 与 3，guest 的连接才会立即失败，而不是等到重传超时。

UDP 与 ping 的映射按 Linux `nf_conntrack` 的缺省值老化：没有应答的流和 ping 为 30 秒；收到应答 2 秒后仍有往来的 UDP 流视为数据流，为 120 秒。

## DNS

网关在 `10.0.2.3` 与 `fd00::3` 的 53 端口上以 UDP 与 TCP 应答查询（`host` 模式的 `LocalDNS` 与 Docker 自定义网桥 `127.0.0.11` 上游共用同一实现）。Android 端经 NDK `<android/multinetwork.h>` 的 **`android_res_nsend` / `android_res_nresult` / `android_res_cancel`**（配合 `gvisor/pkg/fdnotifier` 异步等待结果 FD）将原始 DNS 报文直交系统 `netd`，Android 的私有 DNS（DoT/DoH）、VPN、分网络 DNS 与缓存设置照常生效。

| 项目 | 行为 |
|---|---|
| 记录类型 | 全 `IN` 类记录（A、AAAA、PTR、MX、SRV、TXT、CNAME、CAA、HTTPS、SVCB、DNSSEC 等）原包透传；非标准 OpCode 或非 `IN` 类回 `NOTIMP` |
| 本机回环（RFC 6761） | `localhost.`、`*.localhost.` 与回环反向 PTR（`127.0.0.0/8`、`::1`）在网关内直接应答（`A` → `127.0.0.1`、`AAAA` → `::1`、其他类型回 `NOERROR` 空答案），不依赖外网，断网 fail-closed 时仍可用 |
| 报文大小与截断 | 上游接收缓冲 8192 字节（对齐 AOSP `MAXPACKET`）；无 EDNS 时 UDP 应答上限 512 字节，有 EDNS 时取对方声明值并钳制在 512–1232 字节；超出时返回标准 `TC=1` 截断包，guest 自动改用 TCP 重查完整响应 |
| 网络绑定与 fail-closed | 启用 `dev.asl.network.bind` 时按容器对应 `net_handle_t` 调用 `android_res_nsend`；目标网络暂不可用（`handle == 0`）直接回 `SERVFAIL`，绝不以 `NETWORK_UNSPECIFIED(0)` 泄漏到系统默认网络 |
| 并发与超时 | 最多 500 个在途查询，单次查询超时 15 秒（取消时先 `fdnotifier.RemoveFD` 再 `android_res_cancel` 释放 FD），超额丢弃由 guest 重发；TCP 连接空闲 10 秒后关闭 |

## 多网络路由绑定（`dev.asl.network.bind`）

容器可通过 OCI annotation `dev.asl.network.bind`（`devtools runsc --network-bind` 或 `docker run --label dev.asl.network.bind=...`）将出站流量与 DNS 绑定到指定 Android 网络，支持 `sandbox`、`host` 与 Docker `bridge`（含默认网桥与自定义网桥 `127.0.0.11` 上游）；共享网络子容器不支持单独覆盖该配置。

| 项目 | 契约与行为 |
|---|---|
| 取值白名单 | 传输类型：`wifi`、`cellular`、`ethernet`、`vpn`、`bluetooth`、`usb`（`usb` 需 Android 12 / API 31+）；或宿主接口名 `iface:<接口名>`（校验 Linux `dev_valid_name`：1–15 字节，不含空白、`/`、`:` 及 `.`/`..`）。非法值启动即报错 |
| 宿主跟踪与权限 | `framework/foundation/kotlin` 声明普通安装期权限 `ACCESS_NETWORK_STATE` 与 `CHANGE_NETWORK_STATE`（无运行时弹窗）；`AndroidNetworkTracker` 按绑定目标引用计数复用 `ConnectivityManager` 回调（物理传输经 `requestNetwork` 主动拉起并保活单条最佳网络，即使 Wi-Fi 在线也可拉起蜂窝数据；`vpn` 与 `iface:<name>` 经 `registerNetworkCallback` 观察，接口名匹配公开 `LinkProperties.interfaceName` 与 `routes` 中的接口名如 `wlan0`/`rmnet_data0`/`tun0`） |
| 启动等待与 fail-closed | 启动阶段最多等待 3 秒（`awaitInitial(3.seconds)`）获取首个可用 `net_handle_t`；若目标网络离线则以 **fail-closed** 状态启动——容器内回环与同网桥通信正常，外部 TCP/UDP/ICMP 返回 `ENETUNREACH`（网关模式回 ICMP 不可达）、外部 DNS 返回 `SERVFAIL` |
| 热切换与断网回收 | 目标网络上下线或切换新 `net_handle_t` 时实时推送至 `Sentry`（`sandbox`/`host`）或 `engine` `Daemon`（`bridgePolicy.ipBindings`）；任意绑定变更立即关闭受影响的活跃 UDP/ICMP NAT 映射（`host` 模式原子比对每 socket 缓存句柄并重新 `android_setsocknetwork`），确保断网零泄漏、重连即刻恢复 |

## 发布端口

`dev.asl.network.ports` 是逗号分隔的 `[IP:]Android端口:guest端口[/tcp|/udp]`，IP 缺省 `127.0.0.1`，IPv6 地址写在方括号内，协议缺省 tcp。例如 `8080:80,15353:53/udp` 让 Android 上 `127.0.0.1:8080` 的连接到达 guest 的 80 端口。

| 项目 | 行为 |
|---|---|
| guest 侧 | 不论 Android 侧监听哪个地址族，都连接 `10.0.2.100:端口`；guest 服务须监听 `0.0.0.0`、不设 `IPV6_V6ONLY` 的 `::` 或 `10.0.2.100`。看到的客户端是 `10.0.2.2` 的临时端口，与 slirp4netns、Docker 的用户态代理相同。guest 没有监听时客户端收到 RST |
| Android 侧 | 由 App 监听；Android 上低于 1024 的端口需要特权，App 不能监听。监听失败时容器创建失败并返回原错误 |
| UDP | 每个 Android 客户端对应网关上一个到 guest 服务的端点，老化规则与 UDP 映射相同（单个转发器受 `DefaultMaxUDPClients = 512` LRU 上限保护）；宿主监听 socket 调大 4 MiB 收发缓冲并采用 `recvmmsg` 批量收包 |
| 从宿主机访问 | 再用 `adb forward tcp:8080 tcp:8080`；只访问 guest 回环端口时用 [port-forward](../devtools/overview.md#port-forward) |

`runsc sandboxexec` 把上游 `networking_options` 换成这两个 annotation：`enable_external_networking` 选择 `sandbox` 或 `none`，`port_mappings` 发布在 Android 的 `127.0.0.1` 上，域名规则报错，见 [sandboxexec](../devtools/overview.md#spec-与-sandboxexec)。

## 额外测试网卡、加入的网卡与连接转发

### 额外测试网卡

| 输入 | 契约 |
|---|---|
| OCI annotation `dev.asl.network.extra-nics` | 非负整数；缺省为 0。大于 0 时要求 `dev.gvisor.flag.network=none` |
| 值为 N | 在初始 guest network namespace 创建 `eth0`…`eth(N-1)` |
| 需要额外网卡的测试 | 设置为 5，提供 `eth0`…`eth4`；sequence 最多同时需要 `eth1`…`eth4` |

额外网卡只服务需要多张网卡的测试，由原 netstack 的 NIC/link endpoint API 在 Sentry 内创建，不使用 Android 真实网卡、宿主 TUN、root 或额外服务。额外接口不配置外部地址/路由；`lo` 的 IPv4/IPv6 地址、路由和正常收发保持原行为。绑定到额外接口的 socket 不应收到经 `lo` 到达的数据。

### 加入的网卡

运行时可以把网卡加入容器的初始网络命名空间，对应 runc 运行时把 veth 的一端移入新建的网络命名空间。[容器引擎](../engine/overview.md#容器网络)用它接入 Docker 的 bridge 网络。

| `SentryControl` 方法 | 行为 |
|---|---|
| `addNetworkInterface(ringMemFd, txEventFd, rxEventFd, NetworkInterface)` | 三枚描述符组成一条跨进程共享内存虚拟网卡环（`contracts/abi/go/netring` 与 `framework/netstack/netring`）：1 枚已封存（`F_SEAL_SHRINK\|F_SEAL_GROW\|F_SEAL_SEAL`）的 2 MiB `memfd`（4 KiB 控制页 + 两条 1 MiB gVisor `sharedmem/pipe` 变长帧环）加 2 枚 `EFD_NONBLOCK` `eventfd`，调用后归容器所有。Sentry 以 `netring.Endpoint`（启用 64 KiB `HostGSOSupported` 与收发校验和卸载、50 µs 多核自旋 + Dekker 按需唤醒 + 5 ms 单播有界背压）创建网卡，按消息设置名字、MAC、MTU 与地址，并为每个地址的子网加路由，与 Linux 添加地址时相同。名字已存在时返回 `EEXIST`；`host` 模式返回 `EOPNOTSUPP` |
| `removeNetworkInterface(name)` | 移除加入的网卡及经它的路由，关闭共享环并唤醒/排空收发协程后解除映射并关闭三枚 FD；不能移除 `lo` 或 annotation 创建的网卡 |
| `addRoute(Route)` / `removeRoute(Route)` | 经指定网卡的路由，网关可选；已有相同路由时返回 `EEXIST`，网卡不存在时返回 `ENODEV` |

容器启动前的变更由 Sentry 记下，内核创建后、init 运行前按调用顺序生效，因为 Sentry 的内核在 start 时才创建，而 dockerd 在 task 创建后、启动前配置网络。相比旧版 1500 B `AF_UNIX SOCK_DGRAM` + `fdbased`，`netring` 单槽直接承载 64 KiB GSO 超级帧，将跨进程包率开销降低约 40×，并彻底消除逐帧内核 socket syscall。

初始网络命名空间的 `lo` 已启用。guest 创建的新网络命名空间只有一个尚未启用的 `lo`，应用通过 Netlink 设置 `IFF_UP` 时，由 netstack 配置 `127.0.0.1/8`、`::1/128` 和路由。回环网卡的 MTU 使用网络层字节数。恢复非初始网络命名空间时沿用上游策略，重建已启用、带默认地址的 `lo`。

### 连接与转发

宿主可以代容器的初始网络命名空间连出，也可以把 guest 发往某个地址的流量转给 Android 上的服务，分别对应在容器的网络命名空间里 connect 与设一条 DNAT 到宿主的规则。[容器引擎](../engine/overview.md#内嵌-dns)用这两项接入 libnetwork 的内嵌 DNS，`runsc port-forward` 用前者连接 guest 回环端口。

| `SentryControl` 方法 | 行为 |
|---|---|
| `connect(network, address)` | Sentry 用 netstack 从初始网络命名空间连接 `address`，连上后交付 Unix socket 的一端：`tcp` 是流 socket，Unix socket 与 guest TCP 各方向的 EOF 独立传递，与网关的发布端口共用同一套双向复制；`udp` 是 `SOCK_SEQPACKET`，每条消息一个报文，调用方关闭 FD 时结束，发不出的报文像网络上一样丢失。TCP 连接被拒或 5 秒内未完成时返回错误；只接受运行或暂停中的容器 |
| `redirect(network, guestAddress, hostAddress)` | Sentry 在初始网络命名空间监听 `guestAddress`，每条 TCP 连接各自连接 Android 上的 `hostAddress` 后双向复制，Android 侧连不上时 guest 收到 RST；UDP 的每个 guest 来源对应一个 Android socket，应答以 `guestAddress` 为源发回，按 conntrack 的缺省时长老化（见[转发规则](#转发规则)）。相同协议与 guest 地址的转发被替换；容器启动前的设置与加入的网卡一样在内核创建时生效 |

`Connect` 建立的外部端点在 checkpoint 或内核关闭前随 `kernelIO.stop()` 回收；`Redirect` 建立的转发端点随内核关闭回收。Android 上的服务看到的客户端是 Sentry 的 socket，同一设备上的其他 App 也能连接 Android 回环地址上的服务。

## 资源与生命周期

| 项目 | 规则 |
|---|---|
| Android socket 上限 | Sentry 描述符软限制的一半；达到时丢弃新的连接与映射，按分钟限频告警，guest 流量不能耗尽 Sentry 自己的描述符 |
| 创建与关闭 | 网关随初始网络命名空间创建，容器关闭时关闭发布端口与全部 Android socket，等网关的 goroutine 退出后销毁网关栈 |
| checkpoint | 网关不进入镜像。经 `eth0` 的 TCP 连接在恢复时终止，与上游的 fdbased 网卡相同；恢复的 Sentry 重建网关与发布端口，UDP 映射从空表开始。网关栈以 gVisor 分支的 `ExcludeFromSave` 创建，它关闭的端点不进入随内核保存的全局集合，见 [gVisor 分支](../../development/forks.md#gvisor-补丁系列) |

## 限制

| 限制 | 影响 |
|---|---|
| 远端的 ICMP 错误不转发（`sandbox` / `bridge`） | traceroute 不可用；发往关闭端口的 UDP 得不到 `ECONNREFUSED`（`host` 模式走宿主内核无此限制） |
| `host` 模式不可 checkpoint 且无特权端口 | `host` 模式下 `Checkpoint`/`Restore` 报错；App UID 不能绑定 `<1024` 端口，也不支持 `sandboxexec` 的域名名单 |

## 实现位置

| 位置 | 职责 |
|---|---|
| `contracts/abi/go/netring` | 跨进程共享内存虚拟网卡环（`ControlHeader`、`FrameHeader`、64 KiB GSO 标志与布局校验）的唯一线协议定义 |
| `framework/netstack/netring` | 复用 gVisor `tcpip/link/sharedmem/pipe` 的 `memfd` + `eventfd` 跨进程通道（`Channel`、`PairFDs`）与 `stack.LinkEndpoint`（`Endpoint`） |
| `framework/netstack/gateway` | 网关与多网桥共用栈：地址与分类策略（`gateway.go`）、进程内双协程内存链路（`memlink.go`）、UDP 缓冲调优与 `recvmmsg`/`sendmmsg` 批量收发（`mmsg.go`）、TCP/UDP/ping NAT（`tcp.go`、`datagram.go`、`packet.go`）、全类型原生 DNS（`dns.go`、`dns_android.go`、`dns_fallback.go`、`local_dns.go`）、NDK 多网络 socket 绑定与 `HostSocketBinder`（`bind.go`、`bind_android.go`、`bind_other.go`）、发布端口（`publish.go`）、128 KiB 池化 TCP 双向转发（`relay.go`）、guest 到 Android 服务的转发（`redirect.go`）、annotation 解析（`config.go`） |
| `framework/foundation/kotlin/src/main/kotlin/com/github/asl/foundation/net/` | `NetworkBindSpec`、`BoundNetworkState`、`NetworkBindingLease` 与引用计数 `AndroidNetworkTracker`（含 `ACCESS_NETWORK_STATE`/`CHANGE_NETWORK_STATE` 清单） |
| `runtime/core/go/sentry/pkg/sentry/boot/{network,network_interfaces,hostinet_provider,hostinet_ifaddrs,connect,redirect}.go` | 为初始网络命名空间装配 `sandbox` / `none` / `host`（`hostinet` + Bionic `getifaddrs` + `LocalDNS` + `HostSocketBinder`）、动态加入 `netring` 网卡与连接/转发；restore 时重建 |
| `devtools/python/cli/src/devtools_cli/` | `--network`（`sandbox`/`none`/`host`）、`--network-bind` 与 `sandboxexec` 的网络选项解析与 annotation 写入 |
