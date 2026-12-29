# 容器网络

[文档目录](../../README.md) · [内核装配](capabilities.md) · [容器引擎](../engine/overview.md#容器网络) · [checkpoint](checkpoint.md) · [网络实测](../../results/network.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/netstack/` · `framework/foundation/kotlin/src/main/kotlin/com/github/asl/foundation/net/` · `contracts/abi/go/netring/` · `runtime/engine/go/` · `runtime/sentry/go/pkg/sentry/boot/`

**容器默认经 `eth0` 与 Sentry 进程内用户态 NAT 网关（`sandbox` 模式）访问外网，无需 root、TUN 或 VpnService；追求接近原生吞吐与延迟时可选 `host` 模式经 `hostinet` 直通宿主内核网络栈；`none` 模式则仅保留 `lo`，供容器引擎动态加入 `netring` 共享内存网卡。** 本页涵盖全部三种网络模式、转发/DNS 规则、多网络路由绑定（`dev.asl.network.bind`）、端口发布与 `netring`/`Connect`/`Redirect` 契约；Docker 二层虚拟网桥与 `127.0.0.11` 内嵌解析器见[容器引擎](../engine/overview.md#容器网络)。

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

仅容器初始网络命名空间应用下述配置，guest 新建的网络命名空间仅含 `lo`（[gVisor 合规测试](../../testing/conformance.md#gvisor-上游系统调用测试)以 `none` 模式运行）。

| 模式 / Annotation | 行为与约束 |
|---|---|
| `dev.gvisor.flag.network=sandbox`（缺省） | `lo` + 经进程内 `memLinkPair`（1024 槽独立收发队列、5 ms 有界背压、零 `DeepClone`、64 KiB `HostGSOSupported`、收发校验和卸载、双端 TCP CUBIC）接入混杂网关的 `eth0`；可配 `dev.asl.network.ports` |
| `dev.gvisor.flag.network=host` | 直通 Android 宿主内核网络栈，见[宿主直通模式](#宿主直通模式host) |
| `dev.gvisor.flag.network=none` | 仅 `lo`；可配合 `dev.asl.network.extra-nics` 或运行时动态[加入 `netring` 网卡](#加入的网卡) |
| `dev.asl.network.bind` / CLI `--network-bind` | 绑定容器出站流量与 DNS 至指定 Android 网络，覆盖 `sandbox`、`host` 与 Docker `bridge`，见[多网络路由绑定](#多网络路由绑定devaslnetworkbind) |
| CLI `--network sandbox\|none\|host` | 写入 `dev.gvisor.flag.network`，与 OCI spec 已有不同值冲突时报错 |

### 宿主直通模式（`host`）

`dev.gvisor.flag.network=host`（`docker run --network host` / `devtools runsc --network=host`）为初始网络命名空间装载 gVisor `hostinet`，使 guest `socket`/`connect`/`send`/`recv`/`epoll` 直映 App UID 宿主内核 socket，跳过用户态协议栈与转发协程（实测见[网络性能](../../results/network.md)）。

| 适配环节 | 实现方式 |
|---|---|
| 网卡与路由枚举 | `boot/hostinet_provider.go` 经 Bionic `getifaddrs(3)`（500 ms 快照缓存）与 `RTM_GETROUTE` 提供接口与路由，绕过 Android SELinux 对 `NETLINK_ROUTE` 枚举及 `/proc/net/{dev,if_inet6}` 的拦截；`RTM_GETROUTE` 受阻时按全局地址合成路由，IPv6 探测回退 `AF_INET6` socket |
| 透明本地 DNS | 在 `127.0.0.1`/`[::1]` 临时端口启动 `gateway.ServeLocalDNS`（共用 `android_res_nsend`），经 `hostinet.AddrRewriter` 拦截发往 `10.0.2.3:53`、`127.0.0.53:53` 与 `[fd00::3]:53`（含 `::ffff:*`）的 UDP/TCP 查询并在回包还原源地址 |
| 多网络出站绑定 | `hostinet.Stack.SetSocketBinder` 装配 `HostSocketBinder`，在首次 `Connect`/带目的地址 `SendMsg` 前调 `android_setsocknetwork` 并每 socket 原子缓存 `net_handle_t` 实现稳态零 fwmarkd IPC |
| 控制面与限制 | 不支持 `ports`、`extra-nics`、动态 `addNetworkInterface`/`addRoute`/`redirect`（报 `EOPNOTSUPP`）及 `Checkpoint`/`Restore`；与宿主共享端口空间，`<1024` 特权端口受 App UID 限制报 `EACCES` |

---

## 地址与转发规则

`sandbox` 模式地址沿用 slirp4netns 静态约定（MTU 1500，无 DHCP/SLAAC/链路本地地址）：

| IPv4 | IPv6（ULA） | 用途 |
|---|---|---|
| `10.0.2.100/24` | `fd00::100/64` | guest `eth0`（默认路由经网关；RFC 6724 优先 IPv4，纯 AAAA 走 IPv6） |
| `10.0.2.2` | `fd00::2` | 网关自身（应答 ping、作发布端口入向源地址；不映射至 Android 回环） |
| `10.0.2.3` | `fd00::3` | 网关 DNS 端点（`/etc/resolv.conf` 由调用方提供） |
| `0/8` · `127/8` · `169.254/16` · `224/4+` | `::` · `::1` · `fe80::/10` · `ff00::/8` · `::ffff:0:0/96` | 路由黑洞静默丢弃（Android 模拟器自身亦用 `10.0.2.0/24`，故宿模拟器 IPv4 不可达） |

### 转发规则

| 协议 | 转发行为与老化 |
|---|---|
| TCP | 收 SYN 先连宿主目标，成功后完成 guest 握手并以 128 KiB 池化缓冲双向转发，逐向传递半关闭与 RST；半开队列上限 1024；`ECONNREFUSED` 回 RST，超时丢弃，不可达回 ICMP |
| UDP | 每 guest 源地址/端口对应一个宿主 socket（4 MiB 收发缓冲），按 RFC 4787 仅收已联系对端报文；入向 32 包/批池化 `recvmmsg`（保留逐包 TTL/跳数减一），出向按需 `sendmmsg`；无应答 30 s 老化，2 s 后仍往来数据流 120 s 老化 |
| ping | 经宿主 ICMP/ICMPv6 数据报 socket 转发 echo 并还原被内核改写的标识符（网关/DNS 地址由网关自答）；30 s 老化 |

Android socket 不可达错误由网关翻译为路由器 ICMP/ICMPv6 报文：`ENETUNREACH`/`ENETDOWN` -> 网络不可达（ICMPv6 code 0，`ENETUNREACH`）；`EHOSTUNREACH`/`EHOSTDOWN` -> 主机不可达（ICMPv6 code 3，`EHOSTUNREACH`）；`EACCES`/`EPERM` -> 管理禁止（ICMPv4 code 13 / ICMPv6 code 1，`EHOSTUNREACH`；[gVisor 分支](../../development/forks.md)补齐了 IPv6 code 1/3 的立即失败处理）。

---

## DNS

网关在 `10.0.2.3:53` 与 `[fd00::3]:53` 提供 UDP/TCP DNS（`host` 模式 `LocalDNS` 与 Docker 自定义网桥 `127.0.0.11` 上游共用同一实现），经 NDK `android_res_nsend`/`android_res_nresult`/`android_res_cancel` 配合 `fdnotifier` 异步直交系统 `netd`，完整继承 Android 私有 DNS（DoT/DoH）、VPN 与分网络缓存：

| 维度 | 契约 |
|---|---|
| 记录与回环 | 全 `IN` 类记录（A/AAAA/PTR/MX/SRV/TXT/CNAME/CAA/HTTPS/SVCB/DNSSEC 等）原包透传，非标准 OpCode/非 `IN` 回 `NOTIMP`。`localhost.`、`*.localhost.` 与 `127.0.0.0/8` / `::1` PTR 在网关本地应答（RFC 6761），断网 fail-closed 时仍可用 |
| 报文与截断 | 上游接收缓冲 8192 B；无 EDNS 时 UDP 上限 512 B，有 EDNS 时钳制至 512–1232 B，超出置 `TC=1` 触发 guest 切 TCP 重查 |
| 并发与 fail-closed | 在途上限 500、单次超时 15 s（取消先 `RemoveFD` 再 `android_res_cancel`），TCP 空闲 10 s 关闭；启用 `network.bind` 且目标离线（`handle == 0`）直接回 `SERVFAIL`，绝不泄漏至默认网络 |

---

## 多网络路由绑定（`dev.asl.network.bind`）

容器通过 OCI annotation `dev.asl.network.bind`（`devtools runsc --network-bind` 或 `docker run --label dev.asl.network.bind=...`）将出站流量与 DNS 绑定至指定 Android 网络，覆盖 `sandbox`、`host` 与 Docker `bridge`（共享网络子容器禁止单独覆盖）：

| 维度 | 契约与行为 |
|---|---|
| 取值白名单 | `wifi`、`cellular`、`ethernet`、`vpn`、`bluetooth`、`usb`（API 31+）或 `iface:{name}`（校验 Linux `dev_valid_name`）；非法值启动即报错 |
| 宿主跟踪 | `AndroidNetworkTracker`（`ACCESS_NETWORK_STATE` + `CHANGE_NETWORK_STATE`，零运行时弹窗）按目标引用计数复用 `ConnectivityManager` 回调：物理传输用 `requestNetwork` 保活，`vpn`/`iface:*` 用 `registerNetworkCallback` 观察匹配 |
| fail-closed 与热切换 | 启动最多等 `3 s` 获取首个 `net_handle_t`；离线时以 fail-closed 启动（回环与同网桥正常，外部流量报 `ENETUNREACH`、DNS 回 `SERVFAIL`）。网络切换或掉线实时推送至 `Sentry` 或 `engine` 并立即关闭受影响活跃 UDP/ICMP 映射（`host` 模式原子重绑），零流量泄漏 |

---

## 发布端口

`dev.asl.network.ports`（仅 `sandbox` 模式）格式为逗号分隔 `[IP:]Android端口:guest端口[/tcp|/udp]`（默认 `127.0.0.1`、`tcp`，IPv6 用方括号）：

- **收发与限制**：无论 Android 监听地址族，均连向 guest `10.0.2.100:{port}`（guest 看到的客户端为 `10.0.2.2` 临时端口，未监听回 RST）；Android 端由 App 监听，`<1024` 特权端口受限且监听失败直接令容器创建失败。UDP 每客户端一个端点（上限 `DefaultMaxUDPClients = 512` LRU，4 MiB 缓冲 + `recvmmsg`）。宿主机访问需配合 `adb forward` 或 [`port-forward`](../devtools/overview.md#port-forward)；`sandboxexec` 自动将 `port_mappings` 转为该 annotation（见 [`spec` 与 `sandboxexec`](../devtools/overview.md#spec-与-sandboxexec)）。

---

## 额外测试网卡、加入的网卡与连接转发

### 额外测试网卡

`dev.asl.network.extra-nics=N`（仅 `none` 模式，缺省 0）在初始网络命名空间用纯内存 netstack 接口创建 `eth0..eth(N-1)` 供多网卡测试使用，不关联真实宿主网卡，不干扰 `lo` 收发。

### 加入的网卡

对应 runc 将 veth 移入容器网络命名空间，供[容器引擎](../engine/overview.md#容器网络)接入 Docker bridge：

| `SentryControl` 方法 | 行为 |
|---|---|
| `addNetworkInterface(ringMemFd, txEventFd, rxEventFd, NetworkInterface)` | 以三枚 `netring` 描述符建 `netring.Endpoint` 网卡并配置名字/MAC/MTU/地址与子网路由；重名报 `EEXIST`，`host` 模式报 `EOPNOTSUPP` |
| `removeNetworkInterface(name)` | 移除网卡及经它的路由，排空收发协程并释放三枚 FD；不可删 `lo` 或 annotation 网卡 |
| `addRoute(Route)` / `removeRoute(Route)` | 增删经指定网卡的路由；重复报 `EEXIST`，网卡不存在报 `ENODEV` |

- **`netring` 链路契约（`contracts/abi/go/netring` + `framework/netstack/netring`）**：由 1 枚封存（`F_SEAL_SHRINK|F_SEAL_GROW|F_SEAL_SEAL`）2 MiB `memfd`（4 KiB 控制页 + 两条 1 MiB `sharedmem/pipe` 变长帧环）与 2 枚 `EFD_NONBLOCK` `eventfd` 组成；单槽承载 64 KiB `HostGSOSupported` 超级帧并启用校验和卸载，配 50 µs 多核自旋 + Dekker 按需唤醒 + 5 ms 单播有界背压，无需逐帧内核 socket syscall。启动前提交的网卡与路由暂存，在内核创建后、init 运行前按序生效。

### 连接与转发

| `SentryControl` 方法 | 行为与用途 |
|---|---|
| `connect(network, address)` | 从容器初始网络命名空间连向 `address` 并交付 Unix socket 一端：`tcp` 支持半关闭（5 s 超时），`udp` 为 `SOCK_SEQPACKET`；供 `runsc port-forward` 与引擎连接容器服务 |
| `redirect(network, guestAddress, hostAddress)` | 在初始网络命名空间监听 `guestAddress` 并转发至宿主 `hostAddress`（TCP 连不上回 RST，UDP 按 conntrack 老化）；同协议同地址替换旧规则，供引擎接入内嵌 DNS |

`Connect` 端点在 checkpoint 或内核关闭前随 `kernelIO.stop()` 回收；`Redirect` 端点随内核关闭回收。

---

## 资源与生命周期

- **描述符上限**：网关 Android socket 总数封顶为 Sentry `RLIMIT_NOFILE` 软限制的一半，超限时丢弃新连接并按分钟限频告警，防止 guest 流量耗尽 Sentry FD。
- **关闭与 checkpoint**：容器关闭时停发端口、关全部宿主 socket 并待协程退出后销毁网关栈。网关栈以 `ExcludeFromSave` 创建（见[子模块补丁](../../development/forks.md)），不进入 checkpoint 镜像；restore 时按 bundle 重建网关与发布端口，经 `eth0` 的 TCP 连接终止、UDP 映射清空。

## 限制

| 限制 | 影响 |
|---|---|
| `sandbox` / `bridge` 不转发远端 ICMP 错误 | `traceroute` 不可用，发往关闭端口的 UDP 不返回 `ECONNREFUSED`（`host` 模式直走宿主内核无此限制） |
| `host` 模式不可 checkpoint 且无特权端口 | `Checkpoint`/`Restore` 报错；App UID 不能监听 `<1024` 端口，不支持 `sandboxexec` 域名规则 |

### 实现位置

| 模块 | 职责 |
|---|---|
| `contracts/abi/go/netring` · `framework/netstack/netring` | `netring` 共享内存环线协议与 `stack.LinkEndpoint` |
| `framework/netstack/gateway` | NAT 网关、64 KiB GSO `memLinkPair`、`android_res_nsend` DNS、`LocalDNS`、多网络绑定与端口转发 |
| `framework/foundation/kotlin/.../net/` | `NetworkBindSpec` 与引用计数 `AndroidNetworkTracker` |
| `runtime/sentry/go/pkg/sentry/boot/` | `sandbox`/`none`/`host`（`hostinet` + `getifaddrs`）装配、动态 `netring` 与 `Connect`/`Redirect` |
