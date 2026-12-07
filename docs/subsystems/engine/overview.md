# 容器引擎

[文档目录](../../README.md) · [上游子模块分支](../../development/forks.md#docker-engine-系列与-arcane-补丁) · [Worker 进程树](../workers/management.md#进程树) · [术语表](../../guide/glossary.md)

**engine 是常驻的 Worker 角色，在自己的进程里运行移植的 dockerd（Docker 29.10），containerd 用上游的 embedded 模式跑在同一进程。Docker API、CLI 与 compose 看到的是原版 dockerd；每个 containerd task 是一个 Rosetta 容器，即 engine 的一个 Sentry 子进程。** 宿主不能 mount、chown 或起 shim 进程，这些位置由 engine 注册的 containerd 插件和 [moby 分支](../../development/forks.md#3rdpartymoby7-个提交)的补丁替代。

```mermaid
flowchart TB
    HostCLI["宿主机 docker CLI（context: rosetta）"] -->|"本机 Unix socket / 命名管道"| Fwd["宿主 devtools docker"]
    Fwd -->|"HTTP/2 CONNECT（adb forward）"| T
    subgraph EngP["engine Worker 进程"]
        subgraph Go["engine（Go · libgojni.so）"]
            T["API 隧道（@*.docker）"] -->|"docker.sock"| D["dockerd（Docker 29.10）"]
            D --> CD["embedded containerd"]
            D --> Net["bridge 驱动 · engine 网络"]
            CD --> Snap["overlay snapshotter<br/>（清理经 decorfs）"]
            CD --> Diff["differ rosetta"]
            CD --> RT["task 运行时"]
        end
        RT <-->|"engine.Host"| Role["EngineRole（Kotlin）"]
    end
    Diff -->|"decorfs 宿主 API"| FS["镜像层目录 + filesystem/"]
    Role -->|"IWorkerHost.spawn · ISentry"| S["Sentry Worker（容器子进程）"]
    S -->|"分层 rootfs"| FS
    Net <-->|"eth0 · SOCK_DGRAM"| S
```

## 进程与入口

| 项目 | 做法 |
|---|---|
| 位置 | 都在 [runtime/core](../../architecture/modules.md#仓库目录与顶层模块)：Go 包 `runtime/core/sentry/pkg/engine` 与 Sentry 一起绑定进唯一的 `libgojni.so`；Kotlin 的 `EngineRole` 是声明了 `persistentArguments` 的角色，key 为 `engine`。`:supervisor` 不加载 Go |
| 启动与关闭 | Supervisor 启动后保持一个名为 `engine` 的顶层 Worker；它在首次 `attachHost` 时调用 `bind.EngineStartAsync`，Supervisor 重启认养时只换 host。Worker 停止时 `Daemon.stop` 取消 dockerd 的 context 并等它退出，task 的 Sentry 作为子进程随之停止 |
| 每个进程一次 | dockerd 与 containerd 注册进程级的全局状态（插件表、指标），同一进程第二次启动返回错误 |
| 日志 | logrus 的条目经 `runtime/core/sentry/pkg/logcat` 直接写入 logcat（与 Sentry 共用同一 Cgo 包装），标签 `dockerd`，级别按 android.util.Log 映射 |
| 平台 | containerd 报告 `linux/arm64` 与 `linux/amd64`；x86_64 镜像由 Sentry 经 [xta64](../execution/x64-compat.md) 运行 |
| 版本 | 与上游构建相同，链接时写入 `dockerversion`：Version 是 moby 分支所基于的 `docker-v*` tag，GitCommit 与 BuildTime 是分支当前提交的短哈希和提交时间 |

Kotlin 与 Go 之间的参数与 FD 所有权见[原生绑定 — `EngineStartAsync`](../ipc/native-bindings.md#enginestartasync)。

## 目录与配置

engine 的状态在 `<dataDir>/engine/`。`files/` 是容器看到的宿主数据目录，engine 自己的层与元数据与它同级、不在其中。dockerd 拿到的是解析符号链接后的路径（`/data/user/0` 是 `/data/data` 的链接）：上游只在 data-root 已存在时才解析它，而 local 卷驱动删除卷时比较的是解析后的路径，全新安装时两者不一致会让 `docker volume rm` 失败。删除 local 卷目录同样经 `local.SetRemoveAll` 交由 `decorfs.Host.RemoveAll` 执行，避免容器在卷内创建的只读目录触发 `permission denied` 或残留 l2s 承载对象。

| 路径 | 内容 |
|---|---|
| `daemon.json` | 用户的 daemon 配置，首次启动写入 `{}`，之后不覆盖。`IEngine.readConfig`/`updateConfig` 提供校验、原子写入并向 engine 进程发 SIGHUP 热重载（`registry-mirrors`、`insecure-registries` 等）；`IEngine.probeRegistry` 在 engine 进程内分步探测镜像源连通性（DNS/TCP/TLS/`/v2/`/鉴权/manifest） |
| `containerd.d/00-rosetta.toml` | 每次启动重写的 containerd 配置片段：要求 task 运行时、differ `rosetta` 与 overlayfs snapshotter 加载成功，diff 服务默认用 `rosetta`；dockerd 先合并它再合并用户配置 |
| `docker/` | data-root：containerd 的 content store、bolt 元数据与 snapshot 层目录 |
| `run/` | exec-root：`docker.sock`、pid 文件、embedded containerd 的 socket 与插件状态、checkpoint 与临时目录（`XDG_RUNTIME_DIR` 指向 `run/`、`TMPDIR` 指向 `run/tmp/`），以及每次启动写入的 [engine 网络的 resolv.conf](#内嵌-dns) |

dockerd 的固定参数是 `--feature embedded-containerd=true`、`--experimental` 与 `--userland-proxy=false`：App 不能运行独立的 containerd，`--experimental` 打开 checkpoint API 路由；也没有 docker-proxy 程序，发布端口由 bridge 驱动在进程内代理，见[端口发布](#端口发布)。`iptables`、`ip6tables`、`ip-masq` 等网络选项保持上游缺省，含义见[容器网络](#容器网络)。

App 进程的 seccomp 对 mount(2) 与 umount2(2) 直接终止进程。dockerd 里的挂载都经 `moby/sys/mount` 与 `unix_noeintr` 的 [Android 实现](../../development/forks.md#3rdpartybuildkitplatforms-与-sys)：卸载按目标不是挂载点处理，挂载返回 EPERM。`libgojni.so` 以 `exclude_graphdriver_btrfs`、`exclude_graphdriver_fuseoverlayfs`、`exclude_graphdriver_overlay2`、`exclude_graphdriver_zfs` 构建，这些 graphdriver 要在宿主 mount；镜像与容器层走 containerd 的 snapshotter，只有 vfs graphdriver 保留。

## Docker API

dockerd 只监听 `unix://<dataDir>/engine/run/docker.sock`：属于 App、权限 0660，容器可以 bind 挂入它，decorfs 按宿主 UDS 连接。Create 给每个 task 的 Sentry 设 annotation `dev.gvisor.flag.host-uds=open`（spec 已带这个 annotation 时以它为准）：bind 挂载里的宿主 UNIX socket 可以连接，Arcane 这类管理界面就是这样使用 Docker API 的，与 runc 容器连接挂入的 socket 相同；容器自己 bind 的 socket 仍在它的 Sentry 内，不出现在宿主上。

宿主机经 API 隧道访问它。adb forward 不传递 TCP 半关闭：宿主机一端关闭写方向时，adbd 关闭整条连接（adb 37.0.0 实测）。docker CLI 每次 attach 都会关闭写方向，直接转发时容器的输出因此丢失。隧道把每条 Docker API 连接放进 HTTP/2 的一个 CONNECT 流（[RFC 9113 §8.5](https://www.rfc-editor.org/rfc/rfc9113#section-8.5)），流的两个方向各自结束：

| 一端 | 做法 |
|---|---|
| 宿主：`devtools docker` | 启动 SupervisorService，`adb forward tcp:0 localabstract:<包名>.docker`，在本机端点上监听（macOS/Linux 为 Unix socket，缺省 `~/.rosetta/docker.sock`；Windows 为命名管道，缺省 `\\.\pipe\rosetta-docker`），并创建或更新指向它的 docker context（缺省 `rosetta`）。所有连接共用一条经 forward 的 HTTP/2 连接，每条一个 CONNECT 流。docker CLI 关闭写方向时结束请求方向；隧道建立失败时再次请求启动 SupervisorService，App 重装或被停止后下一条命令即可恢复；中断时移除自己建立的 forward |
| 设备：`runtime/core/sentry/pkg/engine/tunnel.go` | 在抽象 socket `@<包名>.docker` 上只接受 HTTP/2；所有 App 共用抽象命名空间，按 SO_PEERCRED 只接受 App UID、root 与 shell UID（adbd）。每个 CONNECT 流连接 `docker.sock`：请求方向结束时关闭到 dockerd 的写方向，dockerd 关闭连接时结束响应 |

Windows 的命名管道用消息模式：通过 Cosmopolitan NT 接口在运行期创建 `PIPE_TYPE_MESSAGE` 命名管道，以零长度消息表达写方向结束，docker CLI 每次 attach 的半关闭才能穿过隧道。管道 ACL（`D:P(A;;GA;;;OW)`）限定为创建它的用户，因为这个端点提供完整 Docker API；`--socket` 改成其他 `\\.\pipe\<名字>` 时同样按此设置。

```sh
bazel run --config=local //devtools/cli:devtools -- --device "$ANDROID_SERIAL" docker &   # --socket、--context 可改缺省值
docker --context rosetta run --rm alpine echo hi
docker context use rosetta             # 或者设为当前 context
```

`devtools docker` 只做 API 隧道，镜像、容器、compose 都用原版 `docker` CLI 操作。

## containerd 插件

| 插件 | 来源 | 作用 |
|---|---|---|
| overlayfs snapshotter | `runtime/core/sentry/pkg/engine/snapshotter.go`，包装上游的 overlay snapshotter | 每层一个目录；容器的 mount 是 `overlay` 加 `lowerdir`/`upperdir`，宿主不执行它。布局、元数据与异步删除都是上游的；只替换清理：层目录保留镜像目录的 mode，App 没有 CAP_DAC_OVERRIDE，上游的 `os.RemoveAll` 删不空只读目录，这里改由 decorfs 的 `RemoveAll` 删除，缺少的属主权限由 decorfs 补上，模拟硬链接的承载对象随之释放 |
| differ `rosetta` | `runtime/core/sentry/pkg/engine/differ.go` | 上游的 walking differ 要在宿主 mount snapshot；这里 `Apply` 取 snapshot 的可写目录解压写入，`Compare` 把新增的单层目录经 decorfs 导出为 OCI 层 tar 并写入 content store（附 `containerd.io/uncompressed` diffID 标签），支撑 `docker commit` 与 containerd 的 checkpoint 层导出 |
| task 运行时 `task` | `runtime/core/sentry/pkg/engine/runtime.go`、`task.go` | 替代 runtime v2 的 shim 管理器，把 task API 映射到子 Sentry 的 `ISentry` |

## 解层

`runtime/core/sentry/pkg/engine/internal/layer` 把未压缩的层 tar 写入层目录，文件全部经 [decorfs 的宿主侧 API](../storage/implementation.md#宿主侧调用方)创建，因此属主、mode、xattr 和硬链接与 Sentry 看到的一致：

| tar 条目 | 写法 |
|---|---|
| 普通文件、符号链接、FIFO | 按条目创建，属主、mode 与时间写入 decorfs 的属性表 |
| 硬链接 | decorfs 的 Link；App 不能在宿主建硬链接时由 decorfs 模拟，见[硬链接模拟](../storage/overview.md#硬链接模拟link2symlink--l2s) |
| 目录 | 先以 0700 创建，整层写完后由深到浅设置 mode 与时间，只读目录不会挡住它下面的写入 |
| `.wh.<名字>` | 原样保留，由 Sentry 的 gVisor overlay 识别，见[分层 rootfs](../kernel/assets-and-rootfs.md#分层-rootfs) |
| `.wh..wh..opq` | 转换为所在目录的 `trusted.overlay.opaque=y` |
| PAX `SCHILY.xattr.*` | 写为 guest xattr；文件系统不支持的名字跳过 |
| 字符与块设备 | 跳过，与 rootless 容器相同 |

同一层里重复出现的名字以后出现的为准。层的 digest 覆盖整个解压后的流，包括 tar 结束标记之后的填充。

## task 运行时

Rosetta 容器 ID 是 `<containerd namespace>:<task ID>`，task ID 只在 namespace 内唯一。

| task API | 映射 |
|---|---|
| Create | dockerd 创建的 stdio FIFO 在此打开（与 shim 相同）；`-t` 时在宿主 `/dev/ptmx` 分配 PTY 并把副端交给 Sentry 作为控制终端（0/1/2 共用同一 `host.TTYFileDescription`），同时建立主端与 FIFO 间的转发。独立容器的 OCI spec 补上[网络 annotation](#容器网络)、`dev.rosetta.sandbox.multi-container=true`（允许后续容器加入同一 Sentry 并彼此隔离 PID 命名空间）与 [host-uds annotation](#docker-api)，snapshot 的 mount 列表编码为 hosted `Rootfs`，经 `Host.Create` 以 `IWorkerHost.spawn` 创建 Sentry 子进程并调用 `ISentry.initialize`。共享网络栈的容器（`--network container:<id>` 或 compose `network_mode: service:<svc>`）按 `/proc/<pid>/ns/net` 找到目标 Sentry，经 `ISentry.createSubcontainer` 在同一 Sentry 内挂载独立 rootfs、UTS/IPC/cgroup 与默认独立子 PID 命名空间（同时指定同一目标的 `--pid container:<id>` 或 `--ipc container:<id>` 时共享对应命名空间）。task 从此时起以 Sentry PID 为 PID，与 runc 的 init 进程相同：libnetwork 在启动前按它找到容器的网络命名空间 |
| Start | 三个 stdio FD（`-t` 时为 PTY 副端的三份复制）交给 `Host.Start`（主容器调用 `ISentry.start`，子容器调用 `ISentry.startSubcontainer`；带 checkpoint 时改为 `Host.Restore` 从 `checkpoint.img` 恢复内核并清理临时解包目录，共享网络栈的子容器不支持 checkpoint 恢复），返回的 Sentry PID 作为 task 的 PID；`-t` 时开始转发主端与 FIFO，并在宿主 termios 打开 `ISIG` 时把 `VINTR`/`VQUIT`/`VSUSP` 转发为前台进程组的 `SIGINT`/`SIGQUIT`/`SIGTSTP` |
| ResizePty / CloseIO | `-t` 时在主端执行 `TIOCSWINSZ` 并经 `SignalForeground` 向终端前台进程组发送 `SIGWINCH`；`CloseIO` 关闭终端的 stdin FIFO 读端 |
| Checkpoint / Update | `Checkpoint` 解码 `runcoptions.CheckpointOptions` 并调用 `ISentry.checkpoint`（存在子容器时拒绝），非 `--leave-running` 时等容器 init 退出后再返回，避免紧随其后的 restore 竞态；`Update` 解码 `specs.LinuxResources`，经 `ISentry.writeCgroupControl` 写入容器 cgroup 控制文件（memory、cpu、cpuset、pids）并刷新 `Stats` 的上限 |
| Kill / Pause / Resume / Delete | `Kill` 按容器 ID 转发到 `ISentry.signal`（只影响目标容器进程）；`Pause`/`Resume` 作用于所在 Sentry 内核（与上游 `runsc` 相同，暂停同一沙箱内所有容器）。`Delete` 删除子容器时调用 `ISentry.destroySubcontainer` 清理其进程、挂载、命名空间与 cgroup，最后一个成员删除时才用 `IWorkerHost.stop` 停止 Sentry；已退出的 task 被 Kill 时返回 `ErrNotFound` |
| 退出 | 主容器与子容器各自的 `ISentryListener.onExit` 经 `Daemon.containerExited` 独立记录退出码并唤醒 Wait；主容器先退出时，只要仍有子容器未销毁，Sentry 保持运行 |
| engine 重启 | task 只在 engine 进程的内存中。engine 死亡时它的 Sentry 被 Supervisor 级联停止；重启后的 dockerd 看到 task 都不在，把容器记为已退出并按重启策略处理，与没有 live-restore 的 dockerd 重启相同，见 [Worker 生命周期](../workers/lifecycle.md#engine-重启) |
| Exec | 加入进程时打开 stdio FIFO（`-t` 时同样分配宿主 PTY），Start 时把 dockerd 给的 OCI Process 按目标容器 ID 交给 `ISentry.exec`，在对应容器的 Mount/PID/UTS/IPC/cgroup 命名空间内启动，用户、附加组、capabilities、环境、工作目录与控制终端按 OCI 设置；退出码经 `IExecSessionListener` 回来，`ResizePty` 与 `ISIG` 信号经 `IExecSession.signalForeground` 送达 exec 终端的前台进程组。容器 init 退出时仍在运行的 exec 进程按 SIGKILL（137）结束，与内核随 init 杀掉它们相同，Sentry 意外死亡时也不会让 `docker exec` 挂住。exec 的 PID 报告 Sentry 的 PID |
| Pids | `ISentry.processes(containerId)` 的 guest 进程（按容器 ID 过滤），每个进程的 info 是带 `ps -ef` 各列的 `google.protobuf.Struct`；Android 上 dockerd 的 `docker top` 按它输出（见 [moby 补丁](../../development/forks.md#3rdpartymoby7-个提交)），只接受缺省的 `-ef` |
| Stats | `ISentry.stats(containerId)` 转为 cgroup v2 的 Metrics：按容器采集 CPU 时间与任务数、按 Sentry 采集内存用量与共享网络栈网卡计数，内存与任务数上限取 spec 的资源限制，没有限制时与 cgroup 的 `max` 相同；网卡计数由 osl 的 Statistics 取同一份采样 |
| 事件 | 按 shim 的语义发布 TaskCreate、TaskStart、TaskExit、TaskDelete、TaskPaused、TaskResumed、TaskExecAdded 与 TaskExecStarted |

## 容器网络

**engine 进程里有一个 gVisor netstack，角色是 RootlessKit 为 rootless Docker 创建的网络命名空间：每个 bridge 网络是其中的一个 bridge 设备，每个 endpoint 是一对链路，一端接 bridge，另一端加入容器的 Sentry；它的 eth0 经 NAT 网关出网，即 rootless Docker 的 tap0 与 slirp4netns。** 驱动与 osl 的接缝见 [moby 补丁](../../development/forks.md#3rdpartymoby7-个提交)，代码在 `runtime/core/sentry/pkg/engine/internal/network`。

```mermaid
flowchart TB
    subgraph Containers["容器 Sentry 子进程"]
        A["容器 A · eth0<br/>172.17.0.2"]
        B["容器 B · eth0<br/>172.18.0.2"]
    end
    subgraph Engine["engine 网络（engine 进程 gVisor netstack）"]
        D0["docker0<br/>172.17.0.1"]
        BR["自定义 br-…<br/>172.18.0.1"]
        E0["engine eth0<br/>10.0.2.100"]
        GW["NAT 网关 10.0.2.2<br/>内嵌 DNS 10.0.2.3"]
        D0 -->|"转发 · MASQUERADE"| E0
        BR -->|"转发 · MASQUERADE"| E0
        E0 --- GW
    end
    A <-->|"SOCK_DGRAM 链路"| D0
    B <-->|"SOCK_DGRAM 链路"| BR
    GW --> Net["Android 宿主 socket（App UID）"]
```

Create 按 spec 里的网络命名空间设置 Sentry 的网络 annotation `dev.gvisor.flag.network`，对应 runsc 复制它所在命名空间的做法；spec 已带这个 annotation 时以它为准，与 containerd-shim-runsc-v1 让 annotation 覆盖 runsc 参数相同：

| spec 的网络命名空间 | Docker 网络模式 | Sentry 网络 |
|---|---|---|
| 有，路径为空 | `none`、禁用网络、bridge 与自定义网络 | `none`：只有 lo，与 runc 新建的命名空间相同；bridge 网络的网卡随后由 libnetwork 加入 |
| 没有 | `host` | `sandbox`：经 Sentry 自己的 [NAT 网关](../kernel/network.md)出网，对应 rootless Docker host 模式里的 slirp 网卡 |
| 有，带路径 | `container:<id>`、compose `network_mode: service:<svc>` | 加入目标容器的 Sentry，共享其初始网络命名空间（回环 `127.0.0.1`、网卡、路由与已发布端口）；各自保持独立的根文件系统、挂载、UTS、IPC、cgroup 与子 PID 命名空间（同时指定同一目标的 `--pid container:<id>` 或 `--ipc container:<id>` 时共享目标命名空间）。单独指定 `--pid container:<id>` 或 `--ipc container:<id>` 而不共享同一目标网络命名空间时，按单网络命名空间沙箱模型报 `ErrNotImplemented` |

### bridge 驱动

engine 向 libnetwork 注册名为 `bridge` 的驱动，缺省 bridge 网络（docker0）与 `docker network create` 的网络都由它承担。选项、地址与接口名与 Linux 驱动相同：

| 环节 | 做法 |
|---|---|
| 网络 | 在 engine 网络里建 bridge 设备，名字取 `com.docker.network.bridge.name`，缺省为 `br-<网络 ID 前 12 位>`；IPAM 给出的网关地址设在 bridge 上，`DefaultGatewayIPv4/IPv6` 辅助地址给出时代替它作为容器的网关。网络配置存在 libnetwork 的 store 里，engine 启动时重建 bridge |
| endpoint | 一对 `SOCK_DGRAM` socket（两端收发缓冲均设为 4 MiB），每个数据报一个以太网帧，相当于 veth：engine 一端是 bridge 的端口，接收任意目的地址的帧，发送经有界每端口队列（1024 帧）走 Go netpoller 等待可写、接收按批（最多 8 帧）读取，避免突发 TCP 窗口打满默认缓冲时直接丢包；另一端由 osl 经 [加入的网卡](../kernel/capabilities.md#加入的网卡)交给容器，名字为 `eth<N>`（或 `com.docker.network.container_iface_prefix`），MAC 由 libnetwork 指定或随机生成，MTU 取网络选项，缺省 1500。删除 endpoint 时 bridge 丢弃为它的地址解析过的 MAC：IPAM 把地址交给下一个 endpoint，MAC 随之改变。Linux 上 moby 在新 endpoint 配置地址时发送主动 ARP/NA 更新邻居缓存，gVisor netstack 按 RFC 4861 7.2.5 不让主动通告覆盖已缓存的地址，不丢弃时到这个地址的连接会发往旧 MAC，直到 NUD 判定不可达，约 30 秒 |
| 网关与路由 | 非 internal 网络把 bridge 地址设为容器的缺省网关；osl 为网关、缺省路由与静态路由选择子网包含下一跳的网卡 |
| 出网 | engine 网络开启 IPv4 与 IPv6 转发，`enable_ip_masquerade`（缺省开）的网络在离开本 bridge 时 MASQUERADE 成 eth0 的地址 |
| 隔离 | 非 internal 网络只在本 bridge 与 eth0 之间转发；internal 网络不转发。容器可以访问 engine 在其他 bridge 上的地址，与 Linux 上这些包经 INPUT 链相同 |
| `iptables`、`ip6tables` | 关闭时不设对应地址族的 MASQUERADE 与隔离规则，与 Linux 上 dockerd 不写 iptables 相同 |
| 网络连接变更 | `docker network connect`/`disconnect` 对运行中的容器加入或移除网卡 |

engine 网络里的 bridge 是 gVisor 的 `BridgeEndpoint`，它在二层转发同一网络内的帧，不经过防火墙；因此 `enable_icc=false` 报未实现。不经 NAT 的网关模式（`routed`、`isolated`）、`inhibit_ipv4`、`trusted_host_interfaces` 与 `host_ipv4`/`host_ipv6` 也报未实现：NAT 网关没有回到容器子网的路由。

### 端口发布

`-p`/`-P` 的端口在 Android 上监听，连接经 engine 网络转到容器，即 rootless Docker 里 RootlessKit 端口驱动加 docker-proxy 的行为，与 `--userland-proxy` 的取值无关：

| 环节 | 做法 |
|---|---|
| 分配 | libnetwork 的 nat 端口映射器原样使用：在 Android 上绑定宿主端口占住它，显式端口、端口范围与 `-P` 都按上游处理。`-P` 的临时端口取自 `ip_local_port_range`，App 读不到这个文件，用上游的缺省范围 49153–65535；同一条规则的 IPv4 与 IPv6 绑定分到同一端口 |
| 地址 | 规则不写地址时用网络的 `com.docker.network.bridge.host_binding_ipv4`，缺省 bridge 网络的这个选项来自 daemon.json 的 `ip`；缺省值 `0.0.0.0` 同时发布在 `[::]`，同一局域网的其他设备也能访问。容器没有 IPv6 网关时，IPv4 网关所在的 endpoint 也发布 `[::]`，连接转到容器的 IPv4 地址 |
| 转发 | 与 docker-proxy 相同：TCP 在 Android 上 accept 后从 engine 网络连接容器地址，容器看到的客户端是 bridge 的地址，容器没有监听时客户端收到 RST；UDP 每个客户端地址一个到容器的端点，客户端 90 秒没有发送时删除，应答从客户端发往的地址发出 |
| 网关 | 一个容器只经它的 IPv4 与 IPv6 网关所在的 endpoint 发布对应地址族的端口；`network connect`/`disconnect` 改变网关时，按地址族撤回或重新发布 |
| 限制 | Android 上低于 1024 的端口 App 不能监听，容器启动失败并返回 `permission denied`；SCTP 报未实现，App 不能创建 SCTP socket |

### 内嵌 DNS

Android 没有 `/etc/resolv.conf`。engine 每次启动把 engine 网络的 resolv.conf 写到 `run/resolv.conf`，内容是 NAT 网关的 DNS `10.0.2.3` 与 `fd00::3`，并经 [moby 补丁](../../development/forks.md#3rdpartymoby7-个提交)的 `resolvconf.SetPath` 交给 dockerd，与 RootlessKit 为 rootless Docker 提供它的命名空间里的 resolv.conf 相同。网关 DNS 经 Android 的解析器应答，私有 DNS 与 VPN 照常生效，记录类型的限制见[网关 DNS](../kernel/network.md#dns)。

| 网络 | 容器的 resolv.conf 与解析路径 |
|---|---|
| 缺省 bridge | `nameserver 10.0.2.3`：查询经 docker0、engine 网络的转发与 MASQUERADE 到达网关 DNS |
| 自定义网络 | `nameserver 127.0.0.11`，即 libnetwork 的内嵌解析器。解析器原样运行在 engine，监听开在 Android 回环的 `127.0.0.11` 上；Sentry 经[转发](../kernel/capabilities.md#连接与转发)把 guest 发往 `127.0.0.11:53` 的 UDP 与 TCP 交给它，代替上游在容器命名空间里的 DNAT 规则。容器与服务名由解析器应答；其他名字按上游转给 resolv.conf 里的服务器，从 engine 网络连出。`--dns` 指定的服务器从容器的网络命名空间连接，即 Sentry 的 `connect` |
| `internal` 网络 | 与自定义网络相同，但解析器不转发到 resolv.conf 里的服务器，外部名字返回 SERVFAIL，与上游相同 |
| host | 与宿主相同的 resolv.conf，查询到达 Sentry 自己的 [NAT 网关](../kernel/network.md#dns) |

解析器的监听在 Android 回环地址上，同一设备上的其他 App 也能向它查询容器名，这是上游所没有的暴露面。

## 能力边界

| 功能 | 当前行为 |
|---|---|
| `docker version`、`info`、`pull`、`images` | 可用；Android 上不执行宿主 `runc`/`docker-init --version`（`docker-init` 是运行时资源里的客体程序，Go 的 `os/exec` 在 Android 10 上也会触发被 seccomp 终止的 `pidfd_open`），`info` 里的 runc/init 版本为 `N/A` |
| `docker run`、`create`、`start`、`stop`、`rm`、`logs` | 每个容器一个 Sentry，退出码与日志正确；`--init` 使用随运行时资源打包的静态 `tini`（`opt/init/tini`），由 Sentry 从源命名空间只读挂到容器的 `/sbin/docker-init` |
| attach | 前台 `docker run`、`-i` 与 `docker attach` 经 [API 隧道](#docker-api) 可用 |
| 网络 | host、null、[bridge](#bridge-驱动) 与共享网络栈（`--network container:<id>`、compose `network_mode: service:<svc>`）可用：缺省 bridge 与自定义网络出网、容器互访、网络隔离、`network connect`/`disconnect`、`-p`/`-P` [发布端口](#端口发布)、自定义网络的[内嵌 DNS](#内嵌-dns)，以及多容器同 Sentry 共享回环与网卡；同 Sentry 下同时支持 `--pid container:<id>` / `--ipc container:<id>`，单独跨独立网络栈共享 PID/IPC 报 `ErrNotImplemented` |
| 要在宿主 mount 的选项 | `--ipc shareable`、带 mount 选项的 local 卷、volume-subpath 与插件报 EPERM；只读 bind 挂载不递归，`bind-recursive=readonly` 报错 |
| exec、top、stats、`-t` | 均可用；`run -it`、`exec -it`、终端窗口调整与 `Ctrl-C`/`Ctrl-Z`/`Ctrl-\` 均经宿主 PTY 与前台进程组信号工作。`docker stats` 的 CPU 百分比要用整机 CPU 时间，App 读不到 `/proc/stat`，dockerd 改用开机时钟乘在线 CPU 数，两次采样之差与 `/proc/stat` 的合计相同 |
| `-u <用户名>` 与镜像的 `USER <用户名>` | 均可用：`run`、`exec` 与 `cp -a` 经宿主侧合并视图读取叠加层中的 `/etc/passwd` 与 `/etc/group` 解析用户名与附加组 |
| update、checkpoint、commit、export、diff、卷初始内容复制 | 均可用：`docker update` 更新运行中容器的 Sentry cgroup 控制文件（`pids.max` 在 gVisor 内核强制拦截 `fork`/`clone`，内存与 CPU 控制文件供容器内读取与 `docker stats` 汇报）；`docker checkpoint create`/`ls`/`rm` 与 `docker start --checkpoint` 经 Sentry checkpoint/restore 恢复运行状态；`docker commit` 经 differ `Compare` 把可写层导出为新镜像层；`docker export`、`docker diff` 与空卷初始内容复制由 `runtime/core/sentry/pkg/engine/internal/layer` 的宿主侧合并视图经 decorfs 完成 |
| `docker cp` | 已停止与运行中容器双向均可用：已停止容器经宿主侧合并视图操作叠加层与 bind/卷挂载；运行中容器经 `ISentry.statPath`/`archivePath`/`extractToDir` 通过容器实时 VFS 读写，保持 overlay dentry 缓存与 `tmpfs` 一致，并遵守只读根与只读卷约束 |
| `docker build` | 完整 BuildKit 可用：支持多阶段构建、`RUN`（经嵌入 containerd 运行时启动 Sentry，FIFO 置于 `buildkit/fifo`）、`COPY`/`ADD`（含 `--chmod`、`--chown`、`--from`、通配符、heredoc、`.tar.*` 自动解压、硬链接与 whiteout）、内容哈希缓存命中与失效、`--mount=type=tmpfs|cache|bind|secret`、默认 bridge / `none` / `host` 网络模式，以及经 `rosetta` differ 导出与解包镜像；可写多层附加挂载（`--mount=type=bind,rw` 指向多层 overlay 源）报 `ErrNotImplemented` |
