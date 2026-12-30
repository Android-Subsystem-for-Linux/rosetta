# 容器引擎

[文档目录](../../README.md) · [子模块补丁](../../development/forks.md) · [Employee 进程树](../process/architecture.md#进程树) · [容器网络](../kernel/network.md) · [存储布局](../../architecture/storage-layout.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/engine/` · `framework/netstack/` · `framework/decorfs/` · `framework/container/go/mountspec/`

**`engine` 是常驻顶层 Employee 角色，在独立进程内运行移植的 `dockerd`（Docker 29.10）与 embedded `containerd`（含 BuildKit）。** 宿主机 Docker CLI 与 Compose 面对的是标准 Docker API，而每个 containerd task 对应 `engine` 派生出的一个 `sentry` 子进程；因 Android 禁止宿主 `mount`/`chown` 与独立 shim 进程，快照清理、镜像解层、task 运行时与二层网桥均由 `engine` 内置插件与 [moby 补丁](../../development/forks.md)承接。

```mermaid
flowchart TB
    HostCLI["宿主机 docker CLI（context: asl）"] -->|"本机 Unix socket · Windows 命名管道"| Fwd["宿主 devtools docker"]
    Fwd -->|"HTTP/2 CONNECT（adb forward）"| T
    subgraph EngP["engine Employee 进程（libasl.engine.so · 零 gVisor 依赖）"]
        T["API 隧道（@*.docker）"] -->|"docker.sock"| D["dockerd 29.10 + embedded containerd"]
        D --> Net["bridge 驱动（virtualBridge + 单一 gateway 栈）"]
        D --> Plug["overlay snapshotter · differ asl · task 运行时"]
        Plug <-->|"engine.Host（gobind）"| Role["EngineService（Kotlin）"]
    end
    Plug -->|"decorfs Host API"| FS["镜像层目录与 decorfs/"]
    Role -->|"EmployeeHost.spawn · SentryControl"| S["Sentry Employee（容器子进程）"]
    S -->|"分层 rootfs"| FS
    Net <-->|"eth0 · netring（2 MiB memfd）"| S
```

---

## 进程、目录与配置

| 维度 | 契约 |
|---|---|
| 进程与模块隔离 | `runtime/engine/go` 构建 `libasl.engine.so`（不引入 gVisor、`libbinder_ndk` 与 `libc++_shared.so`）；`EngineService` 为 `Persistent` 角色，首次 `onHostAttached` 调 [`engine.Start`](../ipc/native-bindings.md#enginestart) 启动，Supervisor 重启认养仅换 host；dockerd/containerd 含进程级全局状态，同进程不可二次启动；进程显示名设为 `dockerd`，日志直写 logcat |
| 平台与目录边界 | containerd 报告 `linux/arm64`、`linux/amd64` 与 `linux/386`（x86/x64 经 [xta64](../execution/x64-compat.md) 运行）。状态位于 `<dataDir>/engine/`（`daemon.json`、`containerd.d/00-asl.toml`、`docker/` 与 `run/`，完整目录所有权见[存储布局](../../architecture/storage-layout.md)），启动前先解析真实路径（`/data/user/0 -> /data/data`）并按需触发 `decorfs.NeedsScrub(24h)` 全量 [`Host.Scrub`](../decorfs/internals.md#最终一致性与-scrub-修复)；local 卷删除走 `decorfs.RemoveAll` |
| 固定参数与热重载 | 固定 `--feature embedded-containerd=true`、`--experimental`、`--userland-proxy=false` 与 `--init-path <dataDir>/assets/opt/init/tini`，排除依赖宿主 `mount(2)` 的 graphdriver。`EngineControl` 提供 `socketPath`、`readConfig`、`updateConfig`（校验、原子写入并 `SIGHUP` 热重载 `daemon.json`）与 `probeRegistry` |
| 引擎 CA 信任快照 | 首次启动从 `AndroidCaCertStore` 原子写入 `run/ca-certificates.crt`（`0600`）并设 `SSL_CERT_FILE` 与不存在的 `SSL_CERT_DIR`，防止 Go `crypto/x509` 回扫停用系统 CA，使 `docker pull`/BuildKit/`probeRegistry` 与宿主信任库一致；运行期变更 CA 需重启引擎生效，BuildKit `RUN` 容器不自动注入 `dev.asl.ca-certs=true` |

---

## Docker API

`dockerd` 仅监听 `unix://<dataDir>/engine/run/docker.sock`（`0660`），并通过 `SetAnnotationLabelFilter` 将 `dev.asl.*` 标签转为 OCI annotations（显式 `HostConfig.Annotations` 优先）。`Create` 缺省写入 `dev.gvisor.flag.host-uds=open`，使 bind 挂入的 `docker.sock` 可按宿主 UDS 连接，而容器自建 socket 仍留在其 Sentry 内。

因 `adb forward` 不传递 TCP 半关闭（宿主机关闭写端会令 `adbd` 断开整条连接导致 `docker attach` 丢输出），宿主机经 HTTP/2 `CONNECT` 隧道访问引擎：

- **设备端（`runtime/engine/go/tunnel.go`）**：在抽象套接字 `@<包名>.docker` 上仅接受 HTTP/2，按 `SO_PEERCRED` 仅放行 App UID、root 与 shell UID（`adbd`）；每条 `CONNECT` 流连至 `docker.sock` 并独立传递双向半关闭。
- **宿主机端**：由 [`devtools docker`](../devtools/overview.md#devtools-docker-与-devtools-display) 自动维护 `adb forward` 与 `asl` docker context（macOS/Linux 监听 `~/.asl/docker.sock`，Windows 经 Cosmopolitan NT 创建 `PIPE_TYPE_MESSAGE` 命名管道，以零长消息表达写端半关闭并设 `D:P(A;;GA;;;OW)` ACL）。

---

## containerd 插件、解层与 task 运行时

| 插件 | 实现位置 | 职责 |
|---|---|---|
| overlayfs snapshotter | `runtime/engine/go/snapshotter.go` | 包装上游 overlay snapshotter（每层一目录，宿主零 `mount`），将清理逻辑替换为 `decorfs.RemoveAll` 防止只读目录报错或残留 l2s 对象 |
| differ `asl` | `runtime/engine/go/differ.go` | 替代依赖宿主 `mount` 的 walking differ：`Apply` 经 `internal/layer` 与 [`decorfs` 宿主 API](../decorfs/internals.md#宿主侧调用方)解包写层（目录先建 `0700` 再由深到浅恢复 mode，硬链接按需走 l2s，`.wh..wh..opq` 转为 `trusted.overlay.opaque=y`，跳过设备节点）；`Compare` 导出单层 OCI tar 支撑 `docker commit` 与 checkpoint 导出 |
| task 运行时 | `runtime/engine/go/{runtime,task}.go` | 替代 runtime v2 shim，将 containerd task API 映射为子 Sentry 的 `SentryControl` 调用（容器 ID 为 `{namespace}:{taskId}`，仅驻留引擎内存；引擎崩溃后由 Supervisor 级联停止子 Sentry，重启按无 live-restore 语义执行重启策略） |

| task 操作 | 映射与关键语义 |
|---|---|
| `Create` / `Start` | 打开 stdio FIFO（`-t` 分配 `/dev/ptmx`），补写网络、`multi-container`、`host-uds` 与扩展注解。独立容器派生新 Sentry，共享网络容器经 `createSubcontainer` 加入目标 Sentry；`Start` 交付三路 stdio（带 checkpoint 走 `restore`），`-t` 在 `ISIG` 时将 `VINTR`/`VQUIT`/`VSUSP` 转为前台信号 |
| `ResizePty` / `CloseIO` / `Exec` | `ResizePty` 调 `TIOCSWINSZ` 并发 `SIGWINCH`；`CloseIO` 仅关闭 `-t` PTY stdin；`Exec` 经 `SentryControl.exec` 在目标命名空间启动，init 退出时存活 exec 按 `SIGKILL`（137）结束 |
| `Checkpoint` / `Update` / `Kill` / `Pause` / `Resume` | `Checkpoint` 拒绝含子容器沙箱；`Update` 经 `writeCgroupControl` 更新资源并刷新 `Stats` 上限；`Kill` 按容器 ID 发信号；`Pause`/`Resume` 作用于整沙箱 |
| `Delete` / `Pids` / `Stats` | `Delete` 删除子容器并在最后成员退出时停 Sentry、清 `run/{graphics,inference,tpm}/{hex16}/`；`docker rm` 另经 `ContainerDriverRegistry.onContainerRemoved` 清理各驱动持久状态（如 `InferenceDriver` 模型仓与 `TpmDriver` 匿名槽）。`Pids` 仅支持 `docker top` 缺省 `-ef`；`Stats` 转 cgroup v2 Metrics |

### 能力标签装配

用户侧完整 `dev.asl.*` 标签取值与前置条件见[运行指南 — 容器能力开关](../../guide/running.md#容器能力开关devasl-标签)（注解键名与短哈希目录规则单源收口于 `framework/container/{go/mountspec,kotlin/driver}`，已移除旧别名 `dev.gvisor.flag.allow-suid`）；引擎侧在 `sentrySpec` 中按三类模式完成装配：

| 装配模式 | 覆盖标签 | 引擎动作与约束 |
|---|---|---|
| 宿主套接字目录 + 内部注解 | `audio`、`graphics`（可选 `vulkan-driver`）、`codec`、`camera`、`bluetooth`、`tpm`（可选 `tpm.name`）、`inference` | 准备 `<dataDir>/run/...` 端点目录与必要的只读/可写 bind（如 `/mnt/asl/run/{pulse,graphics,inference,xdg}`、`/mnt/inference/models`），写入内部 `dev.asl.*.socket` 注解交由 Sentry 启动对应扩展；开启 `graphics` 且未显式设 `dev.asl.codec=false` 时自动预置 `dev.asl.codec.socket` 按 `AUTO` 静默联动硬编解码 |
| 进程内校验透传（无套接字目录） | `usb`、`fonts`、`ca-certs` | 校验合法布尔值并保留注解，由 `SentryService` 与内核在进程内直接激活对应能力 |
| 网络出站策略绑定 | `network.bind` | 校验白名单目标：`bridge` 模式写入 `bridgePolicy.ipBindings` 实时生效，`host` 模式交由 `SentryService` 绑定 |

**共享网络子容器约束**：`Create` 允许共享网络子容器独立开关 `fonts` 与 `ca-certs`，拒绝在其上启用 `graphics`、`codec`、`camera`、`bluetooth`、`usb`、`tpm`、`inference` 或 `network.bind`。

---

## 容器网络

**`engine` 进程内采用扁平化双层网络架构：二层虚拟交换机（`virtualBridge` + MAC FDB）直连单个外部 NAT 网关栈（`gateway.NewBridgeGateway`），每个容器接口是一条 2 MiB `netring` 共享内存环（协议与 GSO/背压细节见[容器网络 — 加入的网卡](../kernel/network.md#加入的网卡)）。** 同网桥容器间已知单播直接按 FDB 从源 `netring` 拷入目的 `netring`（零中间协议栈）；出网 NAT、ARP/NDP、DNS 与端口发布代理均由单一外部网关栈承接。

```mermaid
flowchart TB
    subgraph Containers["容器 Sentry 子进程（CUBIC · 64 KiB GSO）"]
        A1["容器 A1 · eth0（172.17.0.2）"]
        A2["容器 A2 · eth0（172.17.0.3）"]
        B["容器 B · eth0（172.18.0.2）"]
    end
    subgraph Engine["engine 扁平 L2 fabric + 单一外部 gateway 栈"]
        SW0["virtualBridge docker0（FDB 单播直拷）"]
        SW1["virtualBridge br-...（FDB 单播直拷）"]
        GW["单一 gateway 栈：各网桥逻辑 NIC · bridgePolicy · dns0"]
        SW0 <-->|"发往网关 MAC · 过滤 ARP/NDP"| GW
        SW1 <-->|"发往网关 MAC · 过滤 ARP/NDP"| GW
    end
    A1 <-->|"netring 2 MiB memfd"| SW0
    A2 <-->|"netring 2 MiB memfd"| SW0
    B <-->|"netring 2 MiB memfd"| SW1
    GW -->|"TCP/UDP/ICMP NAT（见 kernel/network.md）"| Net["Android 宿主 socket（App UID）"]
```

| Docker 网络模式 | `dev.gvisor.flag.network` 与 Sentry 行为 |
|---|---|
| `none` / `bridge` / 自定义网络 | 设为 `none`（仅 `lo`），随后由 libnetwork 动态加入 `netring` 网卡 |
| `host` | 设为 `host`，经 gVisor `hostinet` 直通宿主内核网络栈（见[宿主直通模式](../kernel/network.md#宿主直通模式host)）；需用户态网关时可显式加 `dev.gvisor.flag.network=sandbox` |
| `container:{id}` / compose `service:{svc}` | 加入目标容器 Sentry 共享初始网络命名空间；跨独立网络栈共享 `--pid`/`--ipc` 报 `ErrNotImplemented` |

### bridge 驱动与端口发布

- **L2 交换与策略快照**：每个 Docker 网络对应一个 `virtualBridge` 与网关栈上的逻辑 NIC。发往其他容器 IP 的 ARP/NDP NS 不送往网关 NIC 以防代理劫持；`bridgePolicy` 原子快照在 O(1) 表查中强制跨网桥隔离、`internal` 桥阻断外网/外部 DNS、`enable_ip_masquerade=false` 阻断出网与 `ipBindings` 多网络出口绑定。删除 endpoint 时同步清理 FDB 与网关邻居表项，消除 IPAM 复用地址后的 NUD 不可达窗口。
- **未实现网桥选项**：因同网桥二层直转不经 L3 防火墙且 NAT 网关无回程路由，`enable_icc=false`、`routed`/`isolated`、`inhibit_ipv4`、`trusted_host_interfaces` 与 `host_ipv4`/`host_ipv6` 均报未实现。
- **端口发布（`-p`/`-P`）**：在 Android 宿主监听并经 `gateway` 栈直连容器（`-P` 范围 49153–65535，缺省 `host_binding_ipv4=0.0.0.0` 同时发布 `[::]`）；TCP 以 128 KiB 池化缓冲转发，UDP 90 s 空闲回收，网关变更自动重发。Android 禁止 App 监听 `<1024` 端口（`permission denied`）及 SCTP（未实现）。

### 内嵌 DNS

引擎启动时写入 `run/resolv.conf`（`10.0.2.3` 与 `fd00::3`）交 `dockerd`；上游原生解析与 `net_handle_t` 绑定统一复用[网关 DNS](../kernel/network.md#dns)：

| 网络类型 | 容器 `resolv.conf` 与解析路径 |
|---|---|
| 缺省 `bridge` | `nameserver 10.0.2.3`，经 `docker0` 逻辑 NIC 直达网关 `dns0` 并按源 IP 命中 `ipBindings` |
| 自定义网络 / `internal` | `nameserver 127.0.0.11`（libnetwork 内嵌解析器，由 Sentry 经 [`Redirect`](../kernel/network.md#连接与转发) 拦截）；容器名本地应答，上游 `10.0.2.3`/`fd00::3` 直交 `Gateway.ServeDNSConn`（`internal` 网络对外部名回 `SERVFAIL`） |
| `host` | `10.0.2.3`/`fd00::3`，由 `hostinet` `AddrRewriter` 透明重定向至 Sentry `LocalDNS` |

内嵌解析器监听在 Android 回环地址上，同设备其他 App 亦可查询容器名。

---

## 能力边界

| 能力域 | 现行支持与明确限制 |
|---|---|
| 生命周期与监控 | `version`/`info`（runc/init 显示 `N/A`，不调 `os/exec` 避开 Android 10 `pidfd_open` seccomp）、`pull`/`images`/`run`/`stop`/`rm`/`logs`/`attach`/`exec`/`-it`/`top`（仅 `-ef`）/`stats`（整机 CPU 用开机时钟 x 在线核数替代不可读 `/proc/stat`）/`update`/`checkpoint`/`restore`/`commit`/`export`/`diff`/`cp`（运行中走 `SentryControl` 实时读写 VFS）均可用 |
| BuildKit（`docker build`） | 多阶段、`RUN`、`COPY`/`ADD`（`--chmod`/`--chown`/`--from`/heredoc/自动解压/硬链接/whiteout）、内容哈希缓存、`--mount=type=tmpfs\|cache\|bind\|secret` 与 `asl` differ 导出可用；多层 overlay 源的 `--mount=type=bind,rw` 报 `ErrNotImplemented` |
| 宿主 `mount` 禁区 | `--ipc shareable`、带 mount 选项的 local 卷、`volume-subpath`、卷插件报 `EPERM`；只读 bind 不递归，`bind-recursive=readonly` 报错 |
