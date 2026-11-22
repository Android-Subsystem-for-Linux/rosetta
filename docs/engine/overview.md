# 容器引擎

[文档目录](../README.md) · [moby、platforms 与 sys 分支](fork.md) · [Supervisor 插件](../workers/management.md#supervisor-插件) · [术语表](../guide/glossary.md)

**engine 在 `:supervisor` 进程里运行移植的 dockerd（Docker 29.10），containerd 用上游的 embedded 模式跑在同一进程。Docker API、CLI 与 compose 看到的是原版 dockerd；每个 containerd task 是一个 Rosetta 容器，即一个 Sentry。** 宿主不能 mount、chown 或起 shim 进程，这些位置由 engine 注册的 containerd 插件和 [moby 分支](fork.md)的补丁替代。

```mermaid
flowchart LR
    Mac["Mac docker CLI"] -->|"Unix socket"| Fwd["runsc docker-forward"]
    Fwd -->|"HTTP/2 CONNECT · adb forward"| T
    subgraph Sup[":supervisor 进程"]
        subgraph Go["engine（Go，在 libgojni.so 里）"]
            T["API 隧道"] -->|"docker.sock"| D
            D["dockerd"] --> CD["containerd（embedded）"]
            CD --> Snap["overlay snapshotter（上游）"]
            CD --> Diff["differ rosetta"]
            CD --> RT["task 运行时"]
        end
        RT <-->|"engine.Host"| Plugin["EnginePlugin（Kotlin）"]
        Diff -->|"decorfs 宿主侧 API"| FS["层目录 + filesystem/"]
    end
    Plugin -->|"ISupervisor / IContainer"| S["Sentry Worker"]
    S -->|"分层 rootfs"| FS
```

## 进程与入口

| 项目 | 做法 |
|---|---|
| 位置 | 都在 [core](../architecture/modules.md#顶层模块)：Go 包 `core/pkg/engine` 与 Sentry 一起绑定进唯一的 `libgojni.so`；Kotlin 的 `EnginePlugin` 以 `@AutoService(SupervisorPlugin::class)` 注册，名字为 `engine` |
| 启动与关闭 | Supervisor 加载插件时调用 `Engine.start`；插件关闭时 `Daemon.stop` 取消 dockerd 的 context 并等它退出，容器不随之停止 |
| 每个进程一次 | dockerd 与 containerd 注册进程级的全局状态（插件表、指标），同一进程第二次 `Engine.start` 返回错误 |
| 日志 | logrus 的条目经 `engine.Logger` 写入 logcat，标签 `dockerd`，级别按 android.util.Log 映射 |
| 平台 | containerd 报告 `linux/arm64` 与 `linux/amd64`；x86_64 镜像由 Sentry 经 [xta64](../x64/xta64.md) 运行 |
| 版本 | 与上游构建相同，链接时写入 `dockerversion`：Version 是 moby 分支所基于的 `docker-v*` tag，GitCommit 与 BuildTime 是分支当前提交的短哈希和提交时间 |

Kotlin 与 Go 之间的参数与 FD 所有权见 [Kotlin ↔ Go](../ipc/native-bindings.md#engine)。

## 目录与配置

engine 的状态在 `<filesDir>/engine/`：

| 路径 | 内容 |
|---|---|
| `daemon.json` | 用户的 daemon 配置，首次启动写入 `{}`，之后不覆盖。`registry-mirrors`、`insecure-registries` 等支持上游的 live reload：向 `:supervisor` 进程发 SIGHUP 后生效 |
| `containerd.d/00-rosetta.toml` | 每次启动重写的 containerd 配置片段：要求 task 运行时、differ `rosetta` 与 overlayfs snapshotter 加载成功，diff 服务默认用 `rosetta`；dockerd 先合并它再合并用户配置 |
| `docker/` | data-root：containerd 的 content store、bolt 元数据与 snapshot 层目录 |
| `run/` | exec-root：`docker.sock`、pid 文件、embedded containerd 的 socket 与插件状态 |

dockerd 的固定参数是 `--feature embedded-containerd=true`、`--bridge none`、`--iptables=false`、`--ip6tables=false` 与 `--userland-proxy=false`：App 不能运行独立的 containerd，也没有 netlink、iptables 和 docker-proxy 程序。

App 进程的 seccomp 对 mount(2) 与 umount2(2) 直接终止进程。dockerd 里的挂载都经 `moby/sys/mount` 与 `unix_noeintr` 的 [Android 实现](fork.md#sys-补丁)：卸载按目标不是挂载点处理，挂载返回 EPERM。`libgojni.so` 以 `exclude_graphdriver_btrfs`、`exclude_graphdriver_fuseoverlayfs`、`exclude_graphdriver_overlay2`、`exclude_graphdriver_zfs` 构建，这些 graphdriver 要在宿主 mount；镜像与容器层走 containerd 的 snapshotter，只有 vfs graphdriver 保留。

## Docker API

dockerd 只监听 `unix://<filesDir>/engine/run/docker.sock`：属于 App、权限 0660，容器可以 bind 挂入它，decorfs 按宿主 UDS 连接。

Mac 经 API 隧道访问它。adb forward 不传递 TCP 半关闭：Mac 一端关闭写方向时，adbd 关闭整条连接（adb 37.0.0 实测）。docker CLI 每次 attach 都会关闭写方向，直接转发时容器的输出因此丢失。隧道把每条 Docker API 连接放进 HTTP/2 的一个 CONNECT 流（[RFC 9113 §8.5](https://www.rfc-editor.org/rfc/rfc9113#section-8.5)），流的两个方向各自结束：

| 一端 | 做法 |
|---|---|
| Mac：`runsc docker-forward <Mac Unix socket>` | 启动 SupervisorService，`adb forward tcp:0 localabstract:<包名>.docker`，在给定的 socket 上监听；所有连接共用一条经 forward 的 HTTP/2 连接，每条一个 CONNECT 流。docker CLI 关闭写方向时结束请求方向；中断时移除自己建立的 forward |
| 设备：`core/pkg/engine/tunnel.go` | 在抽象 socket `@<包名>.docker` 上只接受 HTTP/2；所有 App 共用抽象命名空间，按 SO_PEERCRED 只接受 App UID、root 与 shell UID（adbd）。每个 CONNECT 流连接 `docker.sock`：请求方向结束时关闭到 dockerd 的写方向，dockerd 关闭连接时结束响应 |

```sh
runsc docker-forward ~/.rosetta/docker.sock &
export DOCKER_HOST=unix://$HOME/.rosetta/docker.sock
docker run --rm alpine echo hi
```

## containerd 插件

| 插件 | 来源 | 作用 |
|---|---|---|
| overlayfs snapshotter | 上游原样，由 [embedded 补丁](fork.md#moby-补丁系列)注册 | 每层一个目录；容器的 mount 是 `overlay` 加 `lowerdir`/`upperdir`，宿主不执行它 |
| differ `rosetta` | `core/pkg/engine/differ.go` | 上游的 walking differ 要在宿主 mount snapshot；这里取 snapshot 的可写目录，解压、解密后按 OCI 层格式写入。`Compare`（生成新层）返回 `ErrNotImplemented` |
| task 运行时 `task` | `core/pkg/engine/runtime.go`、`task.go` | 替代 runtime v2 的 shim 管理器，把 task API 映射到 `ISupervisor`/`IContainer` |

## 解层

`core/pkg/engine/internal/layer` 把未压缩的层 tar 写入层目录，文件全部经 [decorfs 的宿主侧 API](../storage/decorfs/implementation.md#宿主侧调用方)创建，因此属主、mode、xattr 和硬链接与 Sentry 看到的一致：

| tar 条目 | 写法 |
|---|---|
| 普通文件、符号链接、FIFO | 按条目创建，属主、mode 与时间写入 decorfs 的属性表 |
| 硬链接 | decorfs 的 Link；App 不能在宿主建硬链接时由 decorfs 模拟，见[硬链接模拟](../storage/decorfs/hardlinks.md) |
| 目录 | 先以 0700 创建，整层写完后由深到浅设置 mode 与时间，只读目录不会挡住它下面的写入 |
| `.wh.<名字>` | 原样保留，由 Sentry 的 gVisor overlay 识别，见[分层 rootfs](../runtime/rootfs.md#分层-rootfs) |
| `.wh..wh..opq` | 转换为所在目录的 `trusted.overlay.opaque=y` |
| PAX `SCHILY.xattr.*` | 写为 guest xattr；文件系统不支持的名字跳过 |
| 字符与块设备 | 跳过，与 rootless 容器相同 |

同一层里重复出现的名字以后出现的为准。层的 digest 覆盖整个解压后的流，包括 tar 结束标记之后的填充。

## task 运行时

Rosetta 容器 ID 是 `<containerd namespace>:<task ID>`，task ID 只在 namespace 内唯一。

| task API | 映射 |
|---|---|
| Create | dockerd 创建的 stdio FIFO 在此打开（与 shim 相同）；OCI spec 补上[网络 annotation](#容器网络)，snapshot 的 mount 列表编码为 hosted `Rootfs`，经 `Host.Create` 调用 `ISupervisor.createContainer` |
| Start | 三个 stdio FD 交给 `Host.Start`，返回的 Sentry PID 作为 task 的 PID |
| Kill / Pause / Resume / Delete | 转发到 `IContainer` 的对应方法；已退出的 task 被 Kill 时返回 `ErrNotFound` |
| 退出 | `IContainerListener.onExit` 经 `Daemon.containerExited` 记录退出码并唤醒 Wait |
| 事件 | 按 shim 的语义发布 TaskCreate、TaskStart、TaskExit、TaskDelete、TaskPaused 与 TaskResumed |

### 容器网络

Create 按 spec 里的网络命名空间设置 Sentry 的网络 annotation `dev.gvisor.flag.network`，对应 runsc 复制它所在命名空间的做法：

| spec 的网络命名空间 | Docker 网络模式 | Sentry 网络 |
|---|---|---|
| 有，路径为空 | `none`、禁用网络，以及由 libnetwork 配置的网络 | `none`：只有 lo，与 runc 新建的命名空间相同；libnetwork 的配置记录在 [Android 版 osl](fork.md#moby-补丁系列) |
| 没有 | `host` | `sandbox`：经 Sentry 的 [NAT 网关](../runtime/network.md)出网，对应 rootless Docker host 模式里的 slirp 网卡 |
| 有，带路径 | `container:<id>` | 报 `ErrNotImplemented` |

spec 已带这个 annotation 时以它为准，与 containerd-shim-runsc-v1 让 annotation 覆盖 runsc 参数相同。

## 能力边界

| 功能 | 当前行为 |
|---|---|
| `docker version`、`info`、`pull`、`images` | 可用 |
| `docker run`、`create`、`start`、`stop`、`rm`、`logs` | `--network none` 与 `host` 可用，每个容器一个 Sentry，退出码与日志正确 |
| attach | 前台 `docker run`、`-i` 与 `docker attach` 经 [API 隧道](#docker-api) 可用 |
| 网络驱动 | 只注册 host 与 null；bridge、端口发布与内嵌 DNS 不可用；`--network container:` 报未实现 |
| 要在宿主 mount 的选项 | `--ipc shareable`、带 mount 选项的 local 卷、volume-subpath 与插件报 EPERM；只读 bind 挂载不递归，`bind-recursive=readonly` 报错 |
| `-t`、exec、top、stats、update、checkpoint | task 运行时返回 `ErrNotImplemented` |
| `docker build` | 没有 RUN 的步骤可用，RUN 报执行器未实现 |
| commit、export、cp | differ 的 `Compare` 与宿主侧的合并视图未实现 |
| 删除镜像层 | overlay snapshotter 用 `os.RemoveAll` 删除层目录，层里由 decorfs 模拟的硬链接所占的承载对象不会释放 |
