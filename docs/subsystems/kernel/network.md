# 容器网络

[文档目录](../../README.md) · [内核装配](capabilities.md) · [checkpoint](checkpoint.md) · [术语表](../../guide/glossary.md)

**容器默认有一张 eth0，经 Sentry 进程内的用户态 NAT 网关访问外网：guest 的 TCP、UDP 与 ping 由 App UID 的普通 Android socket 发出，DNS 交给 Android 解析器，不需要 root、TUN 或 VpnService。IPv4 与 IPv6 同时可用，IPv6 的可达性跟随 Android 当前网络。发布端口把 Android 上的监听转给 guest 服务，guest 里的 root 照常绑定 80 等低端口。**

```mermaid
flowchart TB
    Client["Android 侧客户端"] -->|"如 127.0.0.1:8080"| Publish["发布端口监听器"]
    subgraph Sentry["Sentry 进程"]
        App["容器内 guest 程序"] --> Guest["guest netstack<br/>eth0 10.0.2.100/24 · fd00::100/64"]
        Guest <-->|"虚拟 veth"| GW["网关 netstack（混杂模式）<br/>路由 10.0.2.2 / fd00::2<br/>DNS 10.0.2.3 / fd00::3"]
        GW --> NAT["TCP 转发 · UDP/ping 映射 · DNS 解析"]
    end
    Publish --> GW
    NAT --> Socket["Android 宿主 socket（App UID）"]
    Socket --> Net["Android 网络（Wi-Fi / 蜂窝 / VPN）"]
```

网关是一个独立的 gVisor netstack，与 guest 的 netstack 同在 Sentry 进程，经一对 veth 相连。它在混杂模式下接收发往任意地址的包，在 Android 上为每条流打开一个 socket，再以原目的地址为源把应答写回 guest。这是 slirp4netns 与 gVisor netstack 转发器的做法：guest 看到的是一台普通路由器后的局域网，Android 看到的是 App 自己发起的连接。

## 网络模式

| 输入 | 取值 |
|---|---|
| OCI annotation `dev.gvisor.flag.network` | `sandbox`（缺省）：lo 加经网关出网的 eth0；`none`：只有 lo，运行时可以再[加入网卡](capabilities.md#加入的网卡)。`host` 报错，App UID 不能接管 Android 网卡 |
| 宿主 CLI 全局 `--network sandbox\|none` | 写入新容器的这个 annotation；与配置中的不同值冲突时报错，见 [DevTools CLI](../devtools/overview.md#runsc-命令参考) |
| `dev.rosetta.network.extra-nics` | 只能与 `none` 一起使用，eth0 的名字归网关，见[虚拟网卡](capabilities.md#虚拟网卡) |
| `dev.rosetta.network.ports` | 只能与 `sandbox` 一起使用，见[发布端口](#发布端口) |

只有初始网络命名空间有 eth0；guest 新建的网络命名空间仍只有 lo。[gVisor 上游测试](../../testing/upstream-tests.md)与上游 runner 一样用 `none` 运行。

## 地址

地址沿用 slirp4netns 的约定，两个地址族各一套，静态配置在 eth0 上，不经 DHCP、SLAAC 或路由通告。

| IPv4 | IPv6 | 用途 |
|---|---|---|
| `10.0.2.100/24` | `fd00::100/64` | guest 的 eth0；默认路由经网关 |
| `10.0.2.2` | `fd00::2` | 网关自己：回应 ping；`10.0.2.2` 也是发布端口连接在 guest 里的来源 |
| `10.0.2.3` | `fd00::3` | DNS 服务器。rootfs 的 `/etc/resolv.conf` 由调用方提供，写 `nameserver 10.0.2.3`，见 [rootfs](assets-and-rootfs.md) |
| `0/8`、`127/8`、`169.254/16`、`224/4` 及以上、子网内的其他地址 | `::`、`::1`、`fe80::/10`、`ff00::/8`、`::ffff:0:0/96`、子网内的其他地址 | 不转发，像路由器那样静默丢弃 |

eth0 的 MTU 是 1500，没有链路本地地址。`10.0.2.2` 与 `fd00::2` 不映射到 Android 的回环地址，guest 访问不到只监听 Android `127.0.0.1` 或 `::1` 的服务；与 Podman 对 slirp4netns 的缺省设置相同。Android 的局域网地址按普通外部地址转发；Android 模拟器的网络也是 `10.0.2.0/24`，与 guest 子网重叠，模拟器自己的 IPv4 地址因此不可达。

guest 的 IPv6 地址是唯一本地地址（ULA）。glibc、musl 按 RFC 6724 选择目的地址，名字同时有 A 与 AAAA 时先连 IPv4；只有 AAAA 的名字走 IPv6。Android 没有 IPv6 网络时，guest 的 IPv6 连接立即以 `ENETUNREACH` 失败，见下文的转发规则。

## 转发规则

| 协议 | 行为 |
|---|---|
| TCP | 收到 SYN 后先用 Android socket 连接目的地址，连上才与 guest 完成握手，再双向转发；半关闭各方向独立传递，一侧复位时另一侧也复位。连接失败时 `ECONNREFUSED` 回 RST，超时不回包，由 guest 按自己的重传超时结束；不可达类错误按下表回 ICMP。正在连接的 SYN 最多 1024 个，与 Linux 的 `tcp_max_syn_backlog` 缺省值相同，超出的丢弃由 guest 重传 |
| UDP | guest 的每个源地址与端口对应一个 Android socket。映射与目的地址无关，只接收 guest 联系过的对端地址与端口发来的报文（RFC 4787），与 Linux MASQUERADE 的外部行为一致。发送不阻塞，Android 的发送队列满时丢包，不可达类错误按下表回 ICMP；应答的 TTL 或跳数限制是收到的值减一 |
| ping | 经 Android 的 ICMP 与 ICMPv6 数据报 socket 只转发 echo；Android 内核改写的标识符在应答里换回 guest 的值。发往网关与 DNS 地址的 echo 由网关应答 |

Android socket 的不可达错误换成路由器的 ICMP 错误，源地址是同族的网关地址：

| Android 错误 | ICMPv4 | ICMPv6（RFC 4443） | guest 看到 |
|---|---|---|---|
| `ENETUNREACH`、`ENETDOWN` | 网络不可达 | 无路由（代码 0） | `ENETUNREACH` |
| `EHOSTUNREACH`、`EHOSTDOWN` | 主机不可达 | 地址不可达（代码 3） | `EHOSTUNREACH` |
| `EACCES`、`EPERM` | 管理禁止（代码 13） | 管理禁止（代码 1） | `EHOSTUNREACH`，gVisor 对两族的管理禁止都这样报告 |

上游 gVisor 的 IPv6 只处理收到的代码 0 与 4，[gVisor 分支](../../development/forks.md#gvisor-补丁系列)补上代码 1 与 3，guest 的连接才会立即失败，而不是等到重传超时。

UDP 与 ping 的映射按 Linux nf_conntrack 的缺省值老化：没有应答的流和 ping 为 30 秒；收到应答 2 秒后仍有往来的 UDP 流视为数据流，为 120 秒。

## DNS

网关在 `10.0.2.3` 与 `fd00::3` 的 53 端口上以 UDP 与 TCP 应答查询，名字经 Android 的 getaddrinfo/getnameinfo 由 netd 解析，Android 的私有 DNS、VPN 与 hosts 设置照常生效。

| 项目 | 行为 |
|---|---|
| 记录类型 | A、AAAA 与 PTR（`in-addr.arpa`、`ip6.arpa`）；其他类型回 NOTIMP |
| 名字存在但没有所问的地址族 | 回 NOERROR 空答案，不回 NXDOMAIN，musl 等解析器才不会丢掉另一族的结果 |
| TTL | 0，缓存由 Android 解析器负责 |
| 报文大小 | 无 EDNS 时 UDP 应答上限 512 字节，有 EDNS 时取对方声明值，最多 1232 字节；超出时置 TC 并去掉答案，guest 改用 TCP 重查 |
| 并发 | 最多 500 个在途查询，与 Go 对并发 cgo 解析的限制相同，超出的丢弃由 guest 重发；TCP 连接空闲 10 秒后关闭 |

## 发布端口

`dev.rosetta.network.ports` 是逗号分隔的 `[IP:]Android端口:guest端口[/tcp|/udp]`，IP 缺省 `127.0.0.1`，IPv6 地址写在方括号内，协议缺省 tcp。例如 `8080:80,15353:53/udp` 让 Android 上 `127.0.0.1:8080` 的连接到达 guest 的 80 端口。

| 项目 | 行为 |
|---|---|
| guest 侧 | 不论 Android 侧监听哪个地址族，都连接 `10.0.2.100:端口`；guest 服务须监听 `0.0.0.0`、不设 `IPV6_V6ONLY` 的 `::` 或 `10.0.2.100`。看到的客户端是 `10.0.2.2` 的临时端口，与 slirp4netns、Docker 的用户态代理相同。guest 没有监听时客户端收到 RST |
| Android 侧 | 由 App 监听；Android 上低于 1024 的端口需要特权，App 不能监听。监听失败时容器创建失败并返回原错误 |
| UDP | 每个 Android 客户端对应网关上一个到 guest 服务的端点，老化规则与 UDP 映射相同 |
| 从宿主机访问 | 再用 `adb forward tcp:8080 tcp:8080`；只访问 guest 回环端口时用 [port-forward](../devtools/overview.md#port-forward) |

`runsc sandboxexec` 把上游 `networking_options` 换成这两个 annotation：`enable_external_networking` 选择 `sandbox` 或 `none`，`port_mappings` 发布在 Android 的 `127.0.0.1` 上，域名规则报错，见 [sandboxexec](../devtools/overview.md#spec-与-sandboxexec)。

## 资源与生命周期

| 项目 | 规则 |
|---|---|
| Android socket 上限 | Sentry 描述符软限制的一半；达到时丢弃新的连接与映射，按分钟限频告警，guest 流量不能耗尽 Sentry 自己的描述符 |
| 创建与关闭 | 网关随初始网络命名空间创建，容器关闭时关闭发布端口与全部 Android socket，等网关的 goroutine 退出后销毁网关栈 |
| checkpoint | 网关不进入镜像。经 eth0 的 TCP 连接在恢复时终止，与上游的 fdbased 网卡相同；恢复的 Sentry 重建网关与发布端口，UDP 映射从空表开始。网关栈以 gVisor 分支的 `ExcludeFromSave` 创建，它关闭的端点不进入随内核保存的全局集合，见 [gVisor 分支](../../development/forks.md#gvisor-补丁系列) |

## 限制

| 限制 | 影响 |
|---|---|
| 远端的 ICMP 错误不转发 | traceroute 不可用；发往关闭端口的 UDP 得不到 `ECONNREFUSED` |
| DNS 只答 A、AAAA 与 PTR | 需要 MX、SRV、TXT 等记录的程序拿到 NOTIMP |
| 不支持 host 网络与域名规则 | `host` 模式和 `sandboxexec` 的域名名单报错 |

## 实现位置

| 位置 | 职责 |
|---|---|
| `runtime/core/sentry/pkg/sentry/gateway` | 网关：地址与转发（`gateway.go`、`tcp.go`、`datagram.go`、`packet.go`）、DNS（`dns.go`）、发布端口（`publish.go`）、TCP 双向转发（`relay.go`，port-forward 共用）、guest 到 Android 服务的转发（`redirect.go`，见[连接与转发](capabilities.md#连接与转发)）、annotation 解析（`config.go`） |
| `runtime/core/sentry/pkg/sentry/boot/network.go` | 为初始网络命名空间创建 lo 与网关；restore 时重建 |
| `devtools/cli/src/devtools_cli/` | `--network` 与 `sandboxexec` 的网络选项解析与 annotation 写入 |
