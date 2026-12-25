# 容器引擎

[文档目录](../../README.md) · [上游子模块分支](../../development/forks.md#docker-engine-系列与-arcane-补丁) · [Employee 进程树](../process/architecture.md#进程树) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/engine/` · `framework/netstack/` · `framework/decorfs/` · `framework/container/go/mountspec/`

**`engine` 是常驻的顶层 Employee 角色，在独立进程内运行移植的 dockerd（Docker 29.10）与 embedded containerd。** Docker API、CLI 与 compose 看到的是标准 dockerd，每个 containerd task 则对应 `engine` 派生出的一个 Sentry 子进程。因 Android 宿主不能执行 `mount`/`chown` 或起独立 shim 进程，这些环节由 `engine` 注册的 containerd 插件与 [moby 分支](../../development/forks.md#3rdpartymoby)补丁承接。

```mermaid
flowchart TB
    HostCLI["宿主机 docker CLI（context: asl）"] -->|"本机 Unix socket / 命名管道"| Fwd["宿主 devtools docker"]
    Fwd -->|"HTTP/2 CONNECT（adb forward）"| T
    subgraph EngP["engine Employee 进程"]
        subgraph Go["engine（Go · libasl.engine.so）"]
            T["API 隧道（@*.docker）"] -->|"docker.sock"| D["dockerd（Docker 29.10）"]
            D --> CD["embedded containerd"]
            D --> Net["bridge 驱动 · engine 网络"]
            CD --> Snap["overlay snapshotter<br/>（清理经 decorfs）"]
            CD --> Diff["differ asl"]
            CD --> RT["task 运行时"]
        end
        RT <-->|"engine.Host"| Role["EngineService（Kotlin）"]
    end
    Diff -->|"decorfs 宿主 API"| FS["镜像层目录 + decorfs/"]
    Role -->|"EmployeeHost.spawn · SentryControl"| S["Sentry Employee（容器子进程）"]
    S -->|"分层 rootfs"| FS
    Net <-->|"eth0 · netring（2 MiB memfd）"| S
```

---

## 进程、目录与配置

| 项目 | 做法 |
|---|---|
| 模块位置 | `runtime/engine/`：Go 构建 `libasl.engine.so`（不依赖 gVisor 与 `libbinder_ndk`）；Kotlin 拆薄 `:api` 与 `EngineService`（`Persistent`），零兄弟域依赖，`:supervisor` 不加载 Go。详见[模块与依赖](../../architecture/modules.md)与 [engine 约定](../../../runtime/engine/AGENTS.md) |
| 启动与关闭 | Supervisor 常驻维持名为 `engine` 的顶层 Employee；首次 `onHostAttached` 调 `engine.Start` 惰性加载 `libasl.engine.so`（见[原生绑定](../ipc/native-bindings.md#enginestart)），Supervisor 重启认养只换 host。Employee 停止时取消 dockerd context，子 Sentry 级联停止 |
| 单次约束与日志 | dockerd/containerd 含进程级全局状态，同一进程不可二次启动；logrus 写 logcat（标签 `dockerd`），进程显示名设为 `dockerd` |
| 平台与版本 | containerd 报告 `linux/arm64`、`linux/amd64` 与 `linux/386`（x86/x86_64 经 [xta64](../execution/x64-compat.md) 运行）；构建链接写入基于 moby tag 的 `dockerversion` |

`engine` 的状态在 `<dataDir>/engine/`（与容器宿主目录 `files/` 同级）。启动 `dockerd` 前检查 `decorfs.NeedsScrub(24h)`，需要时执行全量 [`Host.Scrub`](../decorfs/internals.md#最终一致性与-scrub-修复)。dockerd 接收解析符号链接后的路径（`/data/user/0` → `/data/data`），确保与 local 卷驱动路径比较一致；删除 local 卷目录也交由 `decorfs.Host.RemoveAll`，避免只读目录报错或残留 l2s 对象。

| `<dataDir>/engine/` 路径 | 内容 |
|---|---|
| `daemon.json` | 首次写入 `{}` 后保留用户配置；`EngineControl.readConfig`/`updateConfig` 校验、原子写入并发送 `SIGHUP` 热重载；`probeRegistry` 分步探测镜像源连通性；`socketPath` 返回 `docker.sock` 路径 |
| `containerd.d/00-asl.toml` | 每次启动重写，强制加载 task 运行时、differ `asl` 与 overlayfs snapshotter，先于用户配置合并 |
| `docker/` | data-root：containerd content store、bolt 元数据与 snapshot 层目录 |
| `run/` | exec-root：`docker.sock`、pid 文件、embedded containerd socket、checkpoint/临时目录（`XDG_RUNTIME_DIR=run/`、`TMPDIR=run/tmp/`）、每次启动写入的 [`run/resolv.conf`](#内嵌-dns) 与 `run/ca-certificates.crt` |

**引擎 CA 证书信任策略（`run/ca-certificates.crt`）**：`EngineService` 首次启动 `dockerd` 时从 `AndroidCaCertStore` 写入单次快照（权限 `0600`），同时设置 `SSL_CERT_FILE` 与不存在的 `SSL_CERT_DIR`。这可防止 Go `crypto/x509` 回扫 `/system/etc/security/cacerts` 加载已停用的系统 CA，使 `docker pull`、BuildKit 与 `probeRegistry` 均与宿主 CA 一致；运行期增删宿主 CA 需重启引擎生效，BuildKit `RUN` 步骤容器不自动注入 `dev.asl.ca-certs=true`。

固定启动参数为 `--feature embedded-containerd=true`、`--experimental`（开启 checkpoint 路由）、`--userland-proxy=false`（由进程内 bridge 驱动代理端口）与 `--init-path <dataDir>/assets/opt/init/tini`；`iptables`/`ip6tables`/`ip-masq` 保持上游缺省。因 Android App seccomp 禁止 `mount(2)`/`umount2(2)`，`libasl.engine.so` 排除 `btrfs`/`fuseoverlayfs`/`overlay2`/`zfs` graphdriver，层管理统一走 containerd snapshotter。

---

## Docker API

dockerd 只监听 `unix://<dataDir>/engine/run/docker.sock`（权限 `0660`），并注册 `SetAnnotationLabelFilter` 将 `dev.asl.*` 容器标签自动转发为 OCI annotations（显式 `HostConfig.Annotations` 优先）。`Create` 默认设置 `dev.gvisor.flag.host-uds=open`（spec 已指定时以 spec 为准），使 bind 挂入的 `docker.sock` 可按宿主 UDS 连接（支撑 Arcane 等管理面板），而容器自己 bind 的 socket 仍留在其 Sentry 内。

因 `adb forward` 不传递 TCP 半关闭（宿主机关闭写端时 adbd 会断开整条连接导致 `docker attach` 输出丢失），宿主机经 HTTP/2 `CONNECT` 流（[RFC 9113 §8.5](https://www.rfc-editor.org/rfc/rfc9113#section-8.5)）隧道访问 `docker.sock`：

| 一端 | 做法 |
|---|---|
| 宿主机：`devtools docker` | 启动 `SupervisorService`，建 `adb forward tcp:0 localabstract:<包名>.docker`，在本机端点监听（macOS/Linux 默认 `~/.asl/docker.sock`，Windows 默认 `\\.\pipe\asl-docker`）并维护 docker context（默认 `asl`）。所有连接复用单条 HTTP/2 连接独立传递半关闭，失败时自动重试拉起 FGS |
| 设备端：`runtime/engine/go/tunnel.go` | 在 `@<包名>.docker` 上只接受 HTTP/2，按 `SO_PEERCRED` 仅放行 App UID、root 与 shell UID（adbd）；每个 `CONNECT` 流连到 `docker.sock` 并独立传递半关闭 |

Windows 命名管道经 Cosmopolitan NT 接口创建 `PIPE_TYPE_MESSAGE` 消息模式管道，以零长度消息表达写端半关闭，并通过 ACL `D:P(A;;GA;;;OW)` 限定仅创建者用户可访问（`--socket` 改名时同样生效）。

```sh
bazel run --config=local //devtools/python/cli:devtools -- --device "$ANDROID_SERIAL" docker &   # --socket、--context 可改缺省值
docker --context asl run --rm alpine echo hi
docker context use asl                 # 或者设为当前 context
```

`devtools docker` 只做 API 隧道，镜像、容器、compose 均用标准 `docker` CLI 操作。

---

## containerd 插件与解层

| 插件 | 实现位置 | 职责与定制点 |
|---|---|---|
| overlayfs snapshotter | `runtime/engine/go/snapshotter.go` | 包装上游 overlay snapshotter，每层一个目录，宿主不执行 mount；将清理逻辑替换为 `decorfs.RemoveAll`，避免只读目录报错或残留 l2s 对象 |
| differ `asl` | `runtime/engine/go/differ.go` | 替代需要宿主 mount 的 walking differ：`Apply` 直接向 snapshot 可写层解包；`Compare` 经 decorfs 导出单层 OCI tar 写入 content store，支撑 `docker commit` 与 checkpoint 导出 |
| task 运行时 `task` | `runtime/engine/go/{runtime,task}.go` | 替代 runtime v2 shim 管理器，将 containerd task API 映射为子 Sentry 的 `SentryControl` 调用 |

`runtime/engine/go/internal/layer` 将未压缩层 tar 经 [`framework/decorfs` 宿主侧 API](../decorfs/internals.md#宿主侧调用方) 写入层目录，使属主、mode、xattr 与硬链接与 Sentry 视图一致：

| tar 条目 | 写法 |
|---|---|
| 普通文件 / 符号链接 / FIFO | 按条目创建，属主、mode 与时间写入 decorfs 属性表 |
| 硬链接 | 经 decorfs `Link`（宿主禁建硬链接时走 [l2s 模拟](../decorfs/overview.md#硬链接模拟link2symlink--l2s)） |
| 目录 | 先以 `0700` 创建，整层写完后由深到浅恢复 mode 与时间，避免只读目录阻塞下级写入 |
| `.wh.<名字>` / `.wh..wh..opq` | 普通 whiteout 保留由 gVisor overlay 识别（见[分层 rootfs](../kernel/assets-and-rootfs.md#分层-rootfs)）；opaque 转为目录的 `trusted.overlay.opaque=y` |
| PAX `SCHILY.xattr.*` / 设备节点 | xattr 写为 guest xattr（不支持名跳过）；字符/块设备跳过（同 rootless 容器） |

同层重名以后出现为准；层 digest 覆盖含 tar 尾填充的完整解压流。

---

## task 运行时

ASL 容器 ID 为 `<containerd namespace>:<task ID>`，task 只存在于 engine 内存：engine 死亡时子 Sentry 由 Supervisor 级联停止，重启后的 dockerd 将缺失 task 记为已退出并按重启策略处理，见 [Employee 生命周期](../process/lifecycle.md#错误engine-重启与设备重启)。

| task API | 映射与关键语义 |
|---|---|
| `Create` | 打开 stdio FIFO（`-t` 分配 `/dev/ptmx`），补写网络、`multi-container`、`host-uds` 与 `dev.asl.*` 扩展（见[能力标签装配](#能力标签装配)）。独立容器派生新 Sentry；共享网络容器经 `createSubcontainer` 加入目标 Sentry，task PID 记为 Sentry PID |
| `Start` | 移交三路 stdio FD 调 `SentryControl.start` 或 `startSubcontainer`（带 checkpoint 调 `restore`，子容器不支持恢复）；`-t` 转发 PTY 主端并在 `ISIG` 时将 `VINTR`/`VQUIT`/`VSUSP` 转为前台信号 |
| `ResizePty` / `CloseIO` | `ResizePty` 调 `TIOCSWINSZ` 并发 `SIGWINCH`；`CloseIO` 仅对终端（`-t`）任务关闭 PTY stdin 转发端，非终端任务为 no-op |
| `Checkpoint` / `Update` | `Checkpoint` 调 `SentryControl.checkpoint`（有子容器时拒绝；非 `--leave-running` 等 init 退出再返回）；`Update` 经 `writeCgroupControl` 更新 memory/cpu/cpuset/pids 并刷新 `Stats` 上限 |
| `Kill` / `Pause` / `Resume` | `Kill` 按容器 ID 发 `SentryControl.signal`（已退出返回 `ErrNotFound`）；`Pause`/`Resume` 作用于整个 Sentry 沙箱（同上游 `runsc`） |
| `Delete` | 子容器调 `destroySubcontainer`，最后成员删除时停 Sentry 并清理 `run/{graphics,inference,tpm}/<hex16>/`；`docker rm` 另经 `onContainerRemoved` 触发各驱动清理持久化状态 |
| `Exec` | 打开 FIFO（`-t` 分配 PTY），调 `SentryControl.exec` 在目标容器命名空间启动；`ResizePty` 与 `ISIG` 走 `ExecSessionControl.signalForeground`。容器 init 退出时存活 exec 按 `SIGKILL`（137）结束 |
| `Pids` / `Stats` / 事件 | `Pids` 经 `SentryControl.processes` 返回 `ps -ef` 列（`docker top` 仅支持缺省 `-ef`）；`Stats` 转 cgroup v2 Metrics（CPU/任务数按容器，内存/网卡按 Sentry）；按 shim 语义发布全部 `Task*` 事件 |

- **共享网络子容器约束**：`Create` 拒绝在共享网络子容器上启用 `graphics`、`codec`、`camera`、`bluetooth`、`usb`、`tpm`、`inference` 或 `network.bind`。
- **退出与永久销毁**：主容器与子容器各自的 `SentryListener.onExit` 独立记录退出码并唤醒 `Wait`；只要仍有未销毁子容器，主容器先退出也不会停止 Sentry。`docker rm` 触发的 `ContainerDriverRegistry.onContainerRemoved` 由各驱动执行持久清理，例如 `InferenceDriver` 清理 `run/inference/models/<hex16>/` 与 staging 目录，`TpmDriver` 清理匿名 `tpm/c/<hex32>/` 与 KeyStore 别名。

### 能力标签装配

`engine` 通过 `SetAnnotationLabelFilter` 将 `dev.asl.*` 容器标签转为 OCI annotations（显式 `HostConfig.Annotations` 优先），并在 `sentrySpec` 中统一准备宿主目录与内部套接字注解：

| 标签 | 引擎装配动作 | 专题文档 |
|---|---|---|
| `dev.asl.audio=true` | 创建 `<dataDir>/run/audio/pulse` 并只读 bind 至 `/mnt/asl/run/pulse`，挂可写 `/mnt/asl/run/xdg`，注入 `PULSE_SERVER` 与 `XDG_RUNTIME_DIR` | [音频系统](../media/audio.md) |
| `dev.asl.graphics=true`（可选 `dev.asl.graphics.vulkan-driver`） | 创建 `<dataDir>/run/graphics/<hex16>/s` 只读 bind 至 `/mnt/asl/run/graphics`，挂 `/mnt/asl/run/xdg`，写 `dev.asl.virtgpu.socket` 与图形 `LD_LIBRARY_PATH`；未设 `dev.asl.codec=false` 时预置 `dev.asl.codec.socket` 供 `CodecDriver` 按 `AUTO` 静默联动硬编解码 | [图形架构](../graphics/architecture.md) |
| `dev.asl.codec=true` | 准备 `<dataDir>/run/codec` 并写入 `dev.asl.codec.socket`（`<dataDir>/run/codec/video`），供 Sentry 暴露 `/dev/video32` 与 `/dev/video33` | [硬件视频编解码](../media/codec.md) |
| `dev.asl.camera=true` | 准备 `<dataDir>/run/camera` 并写入 `dev.asl.camera.socket`（`<dataDir>/run/camera/camera`），供 Sentry 暴露 `/dev/video0..N` | [摄像头子系统](../media/camera.md) |
| `dev.asl.bluetooth=true` | 准备 `<dataDir>/run/bluetooth` 并写入 `dev.asl.bluetooth.socket`（`<dataDir>/run/bluetooth/bt.sock`），供 Sentry 启用 `AF_BLUETOOTH` 与 `hci0` | [虚拟蓝牙](../devices/bluetooth.md) |
| `dev.asl.usb=true` | 校验合法布尔值（拒绝共享网络子容器，不创建宿主套接字目录），由 `SentryService` 在进程内激活 `UsbHostSession` 并启用动态 `/dev/bus/usb`、sysfs/udev 与热插拔 uevent | [USB 直通](../devices/usb.md) |
| `dev.asl.tpm=true`（可选 `dev.asl.tpm.name`） | 准备 `<dataDir>/run/tpm/<hex16>` 并写入 `dev.asl.tpm.socket`，供 Sentry 派生 `tpm:<containerId>` 并暴露 `/dev/tpm0` + `/dev/tpmrm0` | [虚拟 TPM 2.0](../devices/tpm.md) |
| `dev.asl.inference=true` | 准备 `<dataDir>/run/inference/<hex16>/{s,dbus.sock}` 与 `run/inference/models/<hex16>`，只读 bind `/mnt/asl/run/inference`、可写 bind `/mnt/inference/models`，注入 `dev.asl.inference.socket`；拒绝共享网络子容器 | [加速推理](../inference/overview.md) |
| `dev.asl.fonts=true\|false` | 校验合法值（允许独立容器与共享网络子容器独立开启），由 Sentry 挂载 `/mnt/asl/opt/fonts` 并注入 `FONTCONFIG_FILE` | [系统与宿主字体只读共享](../kernel/assets-and-rootfs.md#系统与宿主字体只读共享) |
| `dev.asl.ca-certs=true\|false` | 校验合法值（缺省 `false`，允许独立容器与共享网络子容器独立开启），由 Sentry 投影只读 `/mnt/asl/run/ssl/ca-certificates.crt`、注入 `SSL_CERT_FILE` 并支持热更新 | [系统与用户 CA 根证书只读同步](../kernel/assets-and-rootfs.md#系统与用户-ca-根证书只读同步) |
| `dev.asl.network.bind=<目标>` | 校验 `wifi`/`cellular`/`ethernet`/`vpn`/`bluetooth`/`usb`/`iface:<接口名>`（拒绝共享网络子容器）；`bridge` 模式由引擎写入 `bridgePolicy.ipBindings`，`host` 模式交由 `SentryService` 绑定 | [容器网络](../kernel/network.md#多网络路由绑定devaslnetworkbind) |

---

## 容器网络

**`engine` 进程内采用扁平化双层网络架构：树外二层虚拟交换机（`virtualBridge` + FDB）直连单个外部 NAT 网关栈（`gateway.NewBridgeGateway`），每个容器接口是一条 2 MiB 密封 `memfd` 共享内存环（`netring`，支持 64 KiB `HostGSOSupported` 超级帧）。** 同网桥容器间通信直接从源 `memfd` 拷入目的 `memfd`，无需中间协议栈或 veth 中转；出网流量、ARP/NDP、DNS 与端口发布代理均由该单一网关栈直接承接。代码在 `runtime/engine/go/internal/network`（复用 `framework/netstack/{netring,gateway}`）。

```mermaid
flowchart TB
    subgraph Containers["容器 Sentry 子进程（CUBIC · HostGSO 64 KiB）"]
        A1["容器 A1 · eth0<br/>172.17.0.2"]
        A2["容器 A2 · eth0<br/>172.17.0.3"]
        B["容器 B · eth0<br/>172.18.0.2"]
    end
    subgraph Engine["engine 网络（扁平化 L2 fabric + 单一外部 gateway 栈）"]
        SW0["virtualBridge docker0<br/>（FDB 单播直拷 · 零中间协议栈）"]
        SW1["virtualBridge br-…<br/>（FDB 单播直拷）"]
        GW["单一外部 gateway 栈（CUBIC）<br/>各网桥逻辑 NIC + 动态隔离策略 + dns0（10.0.2.3 / fd00::3）"]
        SW0 <-->|"发往网关 MAC / 过滤后 ARP·NDP"| GW
        SW1 <-->|"发往网关 MAC / 过滤后 ARP·NDP"| GW
    end
    A1 <-->|"netring 2 MiB memfd"| SW0
    A2 <-->|"netring 2 MiB memfd"| SW0
    B <-->|"netring 2 MiB memfd"| SW1
    GW -->|"TCP/UDP/ICMP NAT（128 KiB 池化缓冲）"| Net["Android 宿主 socket（App UID）"]
```

`Create` 根据 spec 的网络命名空间设置 `dev.gvisor.flag.network`（spec 已带时以 spec 为准）：

| spec 网络命名空间 | Docker 网络模式 | Sentry 网络行为 |
|---|---|---|
| 有，路径为空 | `none`、bridge、自定义网络 | `none`（仅 `lo`），bridge `netring` 网卡随后由 libnetwork 加入 |
| 没有 | `host` | `host`：经 gVisor `hostinet` 直通 Android 宿主内核网络栈（见[宿主直通模式](../kernel/network.md#宿主直通模式host)）；需使用 `sandbox` 用户态网关时可显式加 `dev.gvisor.flag.network=sandbox` |
| 有，带路径 | `container:<id>`、compose `service:<svc>` | 加入目标容器 Sentry 共享初始网络命名空间（回环、网卡、路由与已发布端口）；跨独立网络栈共享 `--pid`/`--ipc` 报 `ErrNotImplemented` |

### bridge 驱动

`engine` 向 libnetwork 注册 `bridge` 驱动，承担缺省 `docker0` 与 `docker network create` 网络：

| 环节 | 做法 |
|---|---|
| 二层交换与逻辑 NIC | 每个 Docker 网络创建一个 `virtualBridge`（端口表 + MAC FDB）并在单一 `gateway` 栈注册逻辑 NIC（开启混杂模式与伪装，配 IPAM 网关与子网路由）。同网桥已知单播按 FDB 直拷 64 KiB GSO 帧至目标 `netring`；发往其他容器 IP 的 ARP/NDP NS 不送往网关 NIC，避免代理劫持 |
| endpoint 链路 | 每接口一条 2 MiB 密封 `memfd` `netring`（单向 1 MiB 环、64 KiB GSO 与校验和卸载，详情见[加入的网卡](../kernel/network.md#加入的网卡)）；单播采用 5 ms 有界背压防突发丢包，广播非阻塞防慢容器拖死同桥；容器端命名为 `eth<N>`，缺省 MTU 1500 |
| 隔离与出网策略 | 在 `gateway.SetPolicy` 注册原子快照 `bridgePolicy`，O(1) 表查强制跨网桥隔离、`internal` 桥阻断外网/外部 DNS、`enable_ip_masquerade=false` 阻断出网与 Martian 过滤；同步维护 `ipBindings` 支持按容器多网络出口绑定与 `network connect`/`disconnect` 热增删 |

- **删除 endpoint 邻居清理**：IPAM 复用地址后 MAC 会变化，而 gVisor netstack 按 RFC 4861 §7.2.5 不允许主动 ARP/NA 覆盖已缓存项。删除 endpoint 时同步清理 `virtualBridge` FDB 与网关栈邻居表项，避免约 30 s 的 NUD 不可达窗口。
- **未实现选项**：同网桥二层直转不经 L3 防火墙，故 `enable_icc=false` 报未实现；`routed`/`isolated`、`inhibit_ipv4`、`trusted_host_interfaces` 与 `host_ipv4`/`host_ipv6` 因 NAT 网关无回程路由同样报未实现。

### 端口发布

`-p`/`-P` 在 Android 宿主监听，连接经单一 `gateway` 栈直连目标容器（等同 RootlessKit 端口驱动 + docker-proxy，与 `--userland-proxy` 取值无关）：

- **分配与地址**：复用 libnetwork nat 映射器；`-P` 使用缺省范围 49153–65535；未指定绑定地址时取 `host_binding_ipv4`（缺省 `0.0.0.0` 同时发布 `[::]`，局域网可访问）。
- **转发与限制**：TCP accept 后经 `gateway` 栈直连容器并以 128 KiB 池化缓冲双向转发（容器未监听时返回 RST）；UDP 按客户端地址建端点，90 秒空闲回收。仅经当前 IPv4/IPv6 网关所在 endpoint 发布，网关变更自动重发。Android 禁止 App 监听 `<1024` 端口（报 `permission denied`）及创建 SCTP socket（报未实现）。

### 内嵌 DNS

`engine` 每次启动生成 `run/resolv.conf`（`10.0.2.3` 与 `fd00::3`）并经 `resolvconf.SetPath` 交给 dockerd；网关 DNS 在 `gateway` 栈的 `dns0` 内部回环 NIC 应答，走 Android 解析器（私有 DNS 与 VPN 生效，见[网关 DNS](../kernel/network.md#dns)）。

| 网络 | 容器 `resolv.conf` 与解析路径 |
|---|---|
| 缺省 bridge | `nameserver 10.0.2.3`，经 `docker0` 逻辑 NIC 直达 `gateway` 栈 DNS 端点，并按源 IP 命中容器的 `ipBindings` 网络绑定 |
| 自定义网络 | `nameserver 127.0.0.11`（libnetwork 内嵌解析器）；Sentry 经[转发](../kernel/network.md#连接与转发)拦截 `127.0.0.11:53`。容器名本地应答，上游 `10.0.2.3`/`fd00::3` 直交 `Gateway.ServeDNSConn`（保留 `net_handle_t` 与 `TC=1`），其他上游按容器绑定直连；`--dns` 经网桥出网命中 `ipBindings` |
| `internal` 网络 | 同自定义网络，但外部名返回 `SERVFAIL` |
| `host` | 同宿主 `resolv.conf`（`10.0.2.3` / `fd00::3`），由 `hostinet` `AddrRewriter` 透明重定向至 Sentry 本地回环 `LocalDNS` |

内嵌解析器监听在 Android 回环地址上，同设备其他 App 也能向其查询容器名（上游独立命名空间无此暴露面）。

---

## 能力边界

| 功能 | 当前行为与限制 |
|---|---|
| 基础生命周期 | `version`、`info`（runc/init 版本显示 `N/A`，不执行宿主 `os/exec` 避开 Android 10 `pidfd_open` seccomp）、`pull`、`images`、`run`/`create`/`start`/`stop`/`rm`/`logs`、`attach` 均可用；`--init` 只读挂载资源内静态 `tini` 到 `/sbin/docker-init` |
| 交互与监控 | `exec`、`top`（仅 `-ef`）、`stats`（整机 CPU 用开机时钟 × 在线 CPU 数替代不可读的 `/proc/stat`）、`-it`、终端调窗与 `Ctrl-C`/`Z`/`\` 均可用；`-u`/镜像 `USER` 经宿主合并视图解析 `/etc/passwd` 与 `/etc/group` |
| 变更与持久化 | `update`（`pids.max` 内核强拦截）、`checkpoint`/`restore`、`commit`、`export`、`diff`、空卷初始化均可用；`docker cp` 对已停止容器走宿主合并视图，对运行中容器经 `SentryControl.statPath`/`archivePath`/`extractToDir` 实时读写 VFS |
| 网络 | `host`、`none`、`bridge`、自定义网络、`-p`/`-P`、全类型内嵌 DNS、容器级多网络绑定（`dev.asl.network.bind`）与同 Sentry 多容器共享网络/PID/IPC 可用；跨独立网络栈共享 PID/IPC 报 `ErrNotImplemented` |
| `docker build` | 完整 BuildKit 可用：多阶段、`RUN`（FIFO 在 `buildkit/fifo`）、`COPY`/`ADD`（支持 `--chmod`/`--chown`/`--from`/heredoc/自动解压/硬链接/whiteout）、内容哈希缓存、`--mount=type=tmpfs\|cache\|bind\|secret` 与 `asl` differ 导出；多层 overlay 源的 `--mount=type=bind,rw` 报 `ErrNotImplemented` |
| 宿主 mount 禁区 | `--ipc shareable`、带 mount 选项的 local 卷、volume-subpath、卷插件报 `EPERM`；只读 bind 不递归，`bind-recursive=readonly` 报错 |
