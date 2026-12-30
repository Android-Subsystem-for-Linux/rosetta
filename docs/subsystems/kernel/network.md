# 容器网络

[文档目录](../../README.md) · [内核装配](capabilities.md) · [容器引擎](../engine/overview.md#容器网络) · [checkpoint](checkpoint.md) · [网络实测](../../results/network.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/netstack/` · `framework/foundation/kotlin/net/` · `contracts/abi/go/netring/` · `runtime/engine/go/` · `runtime/sentry/go/pkg/sentry/boot/`

**容器提供三种网络模式：默认是 `sandbox` 模式，通过 `eth0` 连到 Sentry 进程内的用户态 NAT 网关访问外网，不需要 root、TUN 或 VpnService；追求接近原生吞吐与延迟时可选 `host` 模式，通过 `hostinet` 直通宿主内核网络栈；`none` 模式只保留 `lo` 回环口，供容器引擎按需动态加入 `netring` 共享内存网卡。** 本页介绍这三种网络模式、地址与转发规则、DNS、多网络路由绑定（`dev.asl.network.bind`）、端口发布以及 `netring`、`Connect`、`Redirect` 机制；Docker 二层虚拟网桥与 `127.0.0.11` 内嵌解析器见[容器引擎](../engine/overview.md#容器网络)。

```mermaid
flowchart TB
    Client["Android 侧客户端（如 127.0.0.1:8080）"] --> Publish["发布端口监听器"]
    subgraph Sentry["Sentry 进程（sandbox 模式）"]
        App["容器内 guest 程序"] --> Guest["guest netstack · CUBIC（eth0 10.0.2.100 · fd00::100）"]
        Guest <-->|"memLinkPair（双协程 · 64 KiB GSO）"| GW["网关 netstack · 混杂模式（路由 10.0.2.2 · DNS 10.0.2.3）"]
        GW --> NAT["TCP 128 KiB 转发 · UDP/ping NAT · android_res_nsend DNS"]
    end
    Publish --> GW
    NAT --> Socket["Android 宿主 socket（App UID · 可选 net_handle_t 绑定）"]
    Socket --> Net["Android 网络（Wi-Fi · 蜂窝 · VPN）"]
```

---

## 网络模式

下表配置只作用于容器的初始网络命名空间；容器内进程新建的子网络命名空间默认只含 `lo`（[gVisor 合规测试](../../testing/conformance.md#gvisor-上游系统调用测试)以 `none` 模式运行）。

| 模式 / Annotation | 行为与约束 |
|---|---|
| `dev.gvisor.flag.network=sandbox`（默认） | 提供 `lo` 和 `eth0`。`eth0` 通过进程内 `memLinkPair` 接入混杂模式网关（独立 1024 槽收发队列、5 ms 有界背压、零 `DeepClone`、64 KiB `HostGSOSupported` 通用分段卸载、收发校验和卸载、双端 TCP CUBIC）；可配置 `dev.asl.network.ports` 发布端口 |
| `dev.gvisor.flag.network=host` | 直通 Android 宿主内核网络栈，见[宿主直通模式](#宿主直通模式host) |
| `dev.gvisor.flag.network=none` | 只保留 `lo`；可配合 `dev.asl.network.extra-nics` 添加测试网卡，或在运行时动态[加入 `netring` 网卡](#加入的网卡) |
| `dev.asl.network.bind` / CLI `--network-bind` | 把容器的出站流量和 DNS 绑定到指定的 Android 网络，同时覆盖 `sandbox`、`host` 与 Docker `bridge`，见[多网络路由绑定](#多网络路由绑定devaslnetworkbind) |
| CLI `--network sandbox\|none\|host` | 写入 `dev.gvisor.flag.network`，如果 OCI spec 里已有不同值则冲突报错 |

### 宿主直通模式（`host`）

开启 `dev.gvisor.flag.network=host`（对应 `docker run --network host` 或 `devtools runsc --network=host`）后，初始网络命名空间会装载 gVisor `hostinet`。容器的 `socket`、`connect`、`send`、`recv` 和 `epoll` 直接映射到 App UID 的宿主内核 socket，跳过用户态协议栈与转发协程（实测见[网络性能](../../results/network.md)）。

| 适配环节 | 实现方式 |
|---|---|
| 网卡与路由枚举 | Android 的 SELinux 会拦截 `NETLINK_ROUTE` 枚举及 `/proc/net/{dev,if_inet6}` 读取。`boot/hostinet_provider.go` 改用 Bionic `getifaddrs(3)`（带 500 ms 快照缓存）和 `RTM_GETROUTE` 获取接口与路由；如果 `RTM_GETROUTE` 也受阻，则按全局地址合成路由，IPv6 探测退回用 `AF_INET6` socket 完成 |
| 透明本地 DNS | 在 `127.0.0.1` / `[::1]` 临时端口启动 `gateway.ServeLocalDNS`（共用 `android_res_nsend`），由 `hostinet.AddrRewriter` 拦截发往 `10.0.2.3:53`、`127.0.0.53:53` 与 `[fd00::3]:53`（含 `::ffff:*`）的 UDP/TCP 查询，回包时自动还原源地址 |
| 多网络出站绑定 | `hostinet.Stack.SetSocketBinder` 装配了 `HostSocketBinder`：在首次 `Connect` 或带目的地址 `SendMsg` 前调用 `android_setsocknetwork`，并按 socket 原子缓存 `net_handle_t`，稳态通信时不再反复走 fwmarkd IPC |
| 控制面与限制 | 不支持 `ports`、`extra-nics`、动态 `addNetworkInterface` / `addRoute` / `redirect`（调用返回 `EOPNOTSUPP`），也不支持 `Checkpoint` / `Restore`。与宿主共享端口空间，受 App UID 限制无法监听 `<1024` 特权端口（返回 `EACCES`） |

---

## 地址与转发规则

`sandbox` 模式沿用 slirp4netns 静态地址约定（MTU 1500，不使用 DHCP、SLAAC 或链路本地地址）：

| IPv4 | IPv6（ULA） | 用途 |
|---|---|---|
| `10.0.2.100/24` | `fd00::100/64` | 容器 `eth0` 地址（默认路由指向网关；按 RFC 6724 优先走 IPv4，纯 AAAA 记录走 IPv6） |
| `10.0.2.2` | `fd00::2` | 网关自身地址（应答 ping，并作为发布端口入站连接的源地址；不会映射到 Android 宿主回环） |
| `10.0.2.3` | `fd00::3` | 网关 DNS 端点（`/etc/resolv.conf` 由调用方提供） |
| `0/8` · `127/8` · `169.254/16` · `224/4+` | `::` · `::1` · `fe80::/10` · `ff00::/8` · `::ffff:0:0/96` | 路由黑洞，发往这些网段的包直接静默丢弃（注意：Android 模拟器自身也占用了 `10.0.2.0/24`，因此在模拟器环境里无法通过 IPv4 连回宿主机模拟器） |

### 转发规则

| 协议 | 转发行为与老化 |
|---|---|
| TCP | 收到 SYN 先连接宿主目标，成功后再完成容器侧握手，随后以 128 KiB 池化缓冲做双向转发并逐向传递半关闭与 RST。半开队列上限 1024；遇到 `ECONNREFUSED` 回 RST，超时丢弃，网络或主机不可达时回复 ICMP |
| UDP | 容器内每个源地址加端口对应一个宿主 socket（4 MiB 收发缓冲），按 RFC 4787 只收已联系过的对端报文。入向以 32 包/批池化 `recvmmsg`（保留逐包 TTL/跳数减一），出向按需 `sendmmsg`。无应答 30 s 老化，2 s 后仍有往来的数据流 120 s 老化 |
| ping | 通过宿主 ICMP / ICMPv6 数据报 socket 转发 echo 请求，并在回包时还原被内核改写的标识符（发给网关和 DNS 地址的 ping 由网关自答）；30 s 老化 |

当 Android 宿主 socket 返回不可达类错误时，网关会把它翻译成对应的路由器 ICMP / ICMPv6 报文发回给容器：

- `ENETUNREACH` / `ENETDOWN` → 网络不可达（ICMPv6 code 0，容器收到 `ENETUNREACH`）；
- `EHOSTUNREACH` / `EHOSTDOWN` → 主机不可达（ICMPv6 code 3，容器收到 `EHOSTUNREACH`）；
- `EACCES` / `EPERM` → 管理禁止（ICMPv4 code 13 / ICMPv6 code 1，容器收到 `EHOSTUNREACH`；[gVisor 分支](../../development/forks.md)补齐了对 IPv6 code 1/3 的立即失败处理）。

---

## DNS

网关在 `10.0.2.3:53` 与 `[fd00::3]:53` 提供 UDP 和 TCP DNS 服务（`host` 模式的 `LocalDNS` 以及 Docker 自定义网桥 `127.0.0.11` 上游都共用同一实现）。底层通过 NDK `android_res_nsend` / `android_res_nresult` / `android_res_cancel` 配合 `fdnotifier` 异步直连系统 `netd`，完整继承 Android 的私有 DNS（DoT/DoH）、VPN 与分网络解析缓存：

| 维度 | 契约 |
|---|---|
| 记录与回环 | 所有 `IN` 类记录（A、AAAA、PTR、MX、SRV、TXT、CNAME、CAA、HTTPS、SVCB、DNSSEC 等）原包透传，非标准 OpCode 或非 `IN` 类回 `NOTIMP`。`localhost.`、`*.localhost.` 以及 `127.0.0.0/8` / `::1` PTR 按 RFC 6761 在网关本地应答，断网 fail-closed 时依然可用 |
| 报文与截断 | 上游接收缓冲 8192 B；无 EDNS 时 UDP 回复上限 512 B，有 EDNS 时钳制在 512–1232 B，超出置位 `TC=1` 触发容器切到 TCP 重查 |
| 并发与 fail-closed | 在途上限 500、单次超时 15 s（取消时必须先 `RemoveFD` 再调 `android_res_cancel`），TCP 空闲 10 s 关闭。开启 `network.bind` 且目标网络离线（`handle == 0`）时直接回 `SERVFAIL`，绝不泄漏到默认网络 |

---

## 多网络路由绑定（`dev.asl.network.bind`）

容器可通过 OCI annotation `dev.asl.network.bind`（或 `devtools runsc --network-bind`、`docker run --label dev.asl.network.bind=...`），把出站流量与 DNS 绑定到指定的 Android 网络。该配置覆盖 `sandbox`、`host` 与 Docker `bridge`（共享网络的子容器禁止单独覆盖）：

| 维度 | 契约与行为 |
|---|---|
| 取值白名单 | 仅允许 `wifi`、`cellular`、`ethernet`、`vpn`、`bluetooth`、`usb`（API 31+）或 `iface:{name}`（校验 Linux `dev_valid_name`）；非法值在启动时立刻报错 |
| 宿主跟踪 | `AndroidNetworkTracker`（使用 `ACCESS_NETWORK_STATE` 和 `CHANGE_NETWORK_STATE` 权限，无运行时弹窗）按目标引用计数复用 `ConnectivityManager` 回调：物理网络用 `requestNetwork` 保活，`vpn` / `iface:*` 用 `registerNetworkCallback` 监听匹配 |
| fail-closed 与热切换 | 启动最多等 `3 s` 获取首个 `net_handle_t`。目标离线时以 fail-closed 启动：回环与同网桥通信正常，外部流量直接报 `ENETUNREACH`，DNS 直接回 `SERVFAIL`。运行中网络切换或掉线实时推送给 `Sentry` 或 `engine`，并立刻关闭受影响的活跃 UDP/ICMP 映射（`host` 模式原子重新绑定），保证零流量泄漏 |

---

## 发布端口

`dev.asl.network.ports`（仅限 `sandbox` 模式）用来把 Android 端口转发进容器，格式为逗号分隔的 `[IP:]Android端口:guest端口[/tcp|/udp]`（默认监听 `127.0.0.1`、`tcp`，IPv6 用方括号包裹）：

- **转发规则与限制**：无论 Android 侧监听 IPv4 还是 IPv6，都会连向容器 `10.0.2.100:{port}`（容器里看到的来访地址是网关 `10.0.2.2` 的临时端口，未监听时回 RST）。Android 端由 App 自身监听，`<1024` 特权端口受限，且监听失败会直接导致容器创建失败。
- **UDP 与宿主机访问**：UDP 转发为每个客户端维护独立端点（上限 `DefaultMaxUDPClients = 512` LRU，4 MiB 缓冲 + `recvmmsg`）。宿主机访问需配合 `adb forward` 或 [`port-forward`](../devtools/overview.md#port-forward)；`sandboxexec` 会自动将 `port_mappings` 转为这条 annotation（见 [`spec` 与 `sandboxexec`](../devtools/overview.md#spec-与-sandboxexec)）。

---

## 额外测试网卡、加入的网卡与连接转发

### 额外测试网卡

`dev.asl.network.extra-nics=N`（仅限 `none` 模式，默认 0）会在初始网络命名空间里用纯内存 netstack 创建 `eth0..eth(N-1)` 供多网卡测试使用，不关联任何真实宿主网卡，也不会干扰 `lo` 收发。

### 加入的网卡

对应 `runc` 把 `veth` 移入容器网络命名空间，[容器引擎](../engine/overview.md#容器网络)通过以下接口将容器接入 Docker bridge：

| `SentryControl` 方法 | 行为 |
|---|---|
| `addNetworkInterface(ringMemFd, txEventFd, rxEventFd, NetworkInterface)` | 用三枚 `netring` 描述符建 `netring.Endpoint` 网卡，并配置名字、MAC、MTU、地址与子网路由；重名报 `EEXIST`，`host` 模式报 `EOPNOTSUPP` |
| `removeNetworkInterface(name)` | 移除网卡及经它的路由，排空收发协程并释放三枚 FD；不可删除 `lo` 或 annotation 网卡 |
| `addRoute(Route)` / `removeRoute(Route)` | 增删经指定网卡的路由；重复报 `EEXIST`，网卡不存在报 `ENODEV` |

- **`netring` 链路契约（`contracts/abi/go/netring` + `framework/netstack/netring`）**：每条链路由 1 个已封存（`F_SEAL_SHRINK|F_SEAL_GROW|F_SEAL_SEAL`）的 2 MiB `memfd` 和 2 个 `EFD_NONBLOCK` `eventfd` 组成，其中 `memfd` 划分为 1 个 4 KiB 控制页加两条 1 MiB `sharedmem/pipe` 变长帧环。单槽承载 64 KiB `HostGSOSupported` 超级帧并开启校验和卸载，配合 50 µs 多核自旋、Dekker 按需唤醒和 5 ms 单播有界背压，无需为每帧都走内核 socket 系统调用。容器启动前提交的网卡和路由会先暂存，在内核创建后、init 运行前按顺序生效。

### 连接与转发

| `SentryControl` 方法 | 行为与用途 |
|---|---|
| `connect(network, address)` | 从容器初始网络命名空间连向 `address`，并将一端封装为 Unix socket 交给调用方：`tcp` 支持半关闭（5 s 超时），`udp` 使用 `SOCK_SEQPACKET`；供 `runsc port-forward` 与引擎连接容器服务 |
| `redirect(network, guestAddress, hostAddress)` | 在初始网络命名空间监听 `guestAddress` 并转发至宿主 `hostAddress`（TCP 连不上回 RST，UDP 按 conntrack 老化）；同协议同地址再次注册会替换旧规则，供引擎接入内嵌 DNS |

`Connect` 端点在 checkpoint 或内核关闭前随 `kernelIO.stop()` 提前回收；`Redirect` 端点随内核关闭一起回收。

---

## 资源与生命周期

- **描述符上限**：网关打开的 Android 宿主 socket 总数上限为 Sentry `RLIMIT_NOFILE` 软限制的一半；超限时丢弃新连接并按分钟限频告警，防止容器流量耗尽 Sentry FD。
- **关闭与 checkpoint**：容器关闭时先停掉发布端口、关掉全部宿主 socket，等协程退出后再销毁网关栈。网关栈创建时带 `ExcludeFromSave` 标记（见[子模块补丁](../../development/forks.md)），不进 checkpoint 镜像；restore 时按 bundle 重建网关与发布端口，经 `eth0` 的 TCP 连接终止、UDP 映射清空。

## 限制

| 限制 | 影响 |
|---|---|
| `sandbox` / `bridge` 不转发远端 ICMP 错误 | 容器内 `traceroute` 不可用，发往关闭端口的 UDP 不返回 `ECONNREFUSED`（`host` 模式直走宿主内核，无此限制） |
| `host` 模式不支持 checkpoint 且无特权端口 | 调用 `Checkpoint` / `Restore` 直接报错；App UID 不能监听 `<1024` 端口，也不支持 `sandboxexec` 域名规则 |

### 实现位置

| 模块 | 职责 |
|---|---|
| `contracts/abi/go/netring` · `framework/netstack/netring` | `netring` 共享内存环线协议与 `stack.LinkEndpoint` |
| `framework/netstack/gateway` | NAT 网关、64 KiB GSO `memLinkPair`、`android_res_nsend` DNS、`LocalDNS`、多网络绑定与端口转发 |
| `framework/foundation/kotlin/net` | `NetworkBindSpec` 与引用计数 `AndroidNetworkTracker` |
| `runtime/sentry/go/pkg/sentry/boot/` | `sandbox`/`none`/`host`（`hostinet` + `getifaddrs`）装配、动态 `netring` 与 `Connect`/`Redirect` |
