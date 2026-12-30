# 宿主 DevTools CLI 与 Android 接入

[文档目录](../../README.md) · [启动握手与流协议](protocol.md) · [容器引擎](../engine/overview.md) · [进阶 CLI 与 OCI](../../guide/cli-and-oci.md#使用-devtools-runsc) · [术语表](../../guide/glossary.md)

> 对应代码：`devtools/python/cli/` · `devtools/python/common/` · `devtools/kotlin/` · `app/devtools/`

**宿主机 CLI `devtools` 是基于 Cosmopolitan Python（`cosmo-python`）打包的单一双架构（`x86_64` + `aarch64`）Fat APE 可执行文件，以同一二进制运行于 macOS、Linux 与 Windows。** 它提供 `devtools docker`、`devtools runsc` 与 `devtools display` 三个子命令，分别对接设备端 Docker 引擎隧道、底层 OCI 容器控制与手机全屏显示远程开关。

Android 侧 `devtools/kotlin` 与 `assets/host/devtools` 随可选分包 `split_devtools`（及全量单包）分发：`DevToolsProvider` 驻留 `:supervisor` 进程复用唯一 FGS 以避开 Android 14+ Cached App Freezer，不依赖 Hilt，也不访问 `EmployeeTree`/Room，仅经公开 `Supervisor`、`SentryControl`、`ExecSessionControl` 与 `BinderDiscovery` 协作。

```mermaid
flowchart TB
    CLI["宿主机 devtools Fat APE（runsc · display gRPC server · docker HTTP/2 隧道）"]
    subgraph Phone["Android 设备"]
        P["DevToolsProvider（:supervisor · split_devtools）"]
        S["SupervisorService（:supervisor 唯一 FGS）"]
        W["Sentry 容器与 Executor 子进程"]
        Eng["EngineService（dockerd + containerd）"]
        App["主进程 MainFragment + DisplayExtension（@BinderService）"]
        P -->|"Supervisor"| S
        P -->|"SentryControl"| W
        P <-->|"BinderDiscovery 发现与 RPC"| App
        S --> W & Eng
    end
    CLI -->|"content read /attach"| P
    CLI <-->|"runsc · display：adb reverse h2c gRPC"| P
    CLI -->|"冷启动：am start-foreground-service"| S
    CLI -->|"display open：am start -W MainShellActivity"| App
    CLI <-->|"docker：adb forward 抽象 socket"| Eng
```

---

## 宿主 Fat APE 运行时架构

`//devtools/python/cli:devtools`（经 `//bazel/rules:cosmo_python.bzl`）将固定版本的 `cosmo-python` 底座、离线锁定的纯 Python wheel（根 `pyproject.toml`/`uv.lock`）与预编译 `.pyc` 确定性打包为 ZIP `STORED` 资产 `assets/host/devtools`，宿主机可经 `adb shell content read` 拉取运行（详见[宿主工具资产](../kernel/assets-and-rootfs.md#宿主工具资产与-ui-字体)）。

| 层次 | 包位置 | 职责 |
|---|---|---|
| 底座与启动隔离 | `@cosmo_python` · `devtools_cli/__main__.py` | 双架构 Cosmopolitan Python 与 `/zip/.args`（`-I -m devtools_cli`）隔离宿主机环境；启用纯 Python Protobuf、忽略 `SIGPIPE` 并固定 `SelectorEventLoop(PollSelector())` |
| 跨平台与传输共享层 | `devtools/python/common/`（`devtools_common`） | 平台判定、同步/异步 ADB 与子进程封装、Go 时长解析、网络地址解析、`H2ConnectPool` 与 Docker HTTP/2 `CONNECT` 隧道 |
| CLI 会话与平台适配 | `devtools/python/cli/`（`devtools_cli` 顶层模块） | `DevToolsEdge` h2c gRPC 双向流与 90 s 引导状态机、Windows 可取消命名管道、Click Go 风格选项归一、OCI spec / `statefile` / Prometheus 指标服务 |
| 命令树 | `devtools/python/cli/.../commands/` | 分组承载 `docker`、`display` 与 `runsc`（生命周期、检查诊断、端口转发、spec/sandboxexec）全部子命令 |

---

## `devtools docker` 与 `devtools display`

- **`devtools docker`**：`devtools [--device {serial}] docker [--socket {addr}] [--context {name}]` 拉起设备 FGS 并经 `adb forward` 直连 `EngineService` 的 `@<包名>.docker` HTTP/2 `CONNECT` 隧道（不经 `DevToolsProvider` 或 gRPC），在本机暴露 Docker 端点（macOS/Linux 默认 `~/.asl/docker.sock`，Windows 默认 `\\.\pipe\asl-docker`）并维护 `asl` docker context；隧道与半关闭细节见[容器引擎 — Docker API](../engine/overview.md#docker-api)。
- **`devtools display`**：`devtools display open {container_id} [--name {title}]` 与 `devtools display close` 经统一 `DevToolsEdge` gRPC 会话调用 `:supervisor`；`display open` 先由宿主机执行 `am start -W MainShellActivity` 拉起主进程前台，再由 `:supervisor` 经 `BinderDiscovery` 远程调用主进程发布的 `DisplayExtension`（端点发现与冻结边界见[跨进程端点发现](protocol.md#跨进程端点发现binderdiscovery)）。

---

## `runsc` 命令参考

`devtools runsc` 参数分三层，沿用 Go `flag` 单/双横杠与首个非选项即停止规则：`devtools` 全局选项（仅 `--device`） -> `runsc` 全局选项 -> 子命令选项。新建容器 ID 仅允许字母、数字与 `_+.-`；带 `:` 的 ID 属于[容器引擎](../engine/overview.md)（可供查询命令查看）。bundle 的 `config.json` 在宿主机读取，其中宿主路径按 Android 路径解释；信号名与编号均采用 Linux ABI。

```sh
devtools runsc spec --bundle ./bundle --rootfs /data/user/0/com.github.asl.rosetta/files/rootfs -- /bin/sh
devtools --device "$SERIAL" runsc run --bundle ./bundle demo
devtools --device "$SERIAL" runsc exec demo -- /bin/ls -l /
devtools --device "$SERIAL" runsc checkpoint --image-path /data/user/0/com.github.asl.rosetta/files/checkpoints/demo demo
devtools --device "$SERIAL" runsc port-forward demo 8080:80
devtools --device "$SERIAL" runsc list --format=json
```

### 全局选项与退出码

| 参数或命令 | 行为 |
|---|---|
| `devtools --device {serial}` | 置于二级命令前，优先级高于 `ANDROID_SERIAL`；首次解析后全程固定序列号 |
| `runsc --network sandbox\|none\|host` | 写入 `dev.gvisor.flag.network`，冲突报错（见[容器网络](../kernel/network.md#网络模式)） |
| `runsc --network-bind {target}` | 写入 `dev.asl.network.bind`（`wifi`/`cellular`/`ethernet`/`vpn`/`bluetooth`/`usb`/`iface:{name}`），与 `--network=none` 或已有不同值冲突报错 |
| `flags` / `--version` / `help [cmd]` | 本机列出支持选项、输出构建与 OCI 版本或帮助并退出 0；参数错误退出 2，运行或连接错误退出 1，未支持上游选项明确拒绝 |

### 生命周期、文件与转发命令

| 命令 | 行为 |
|---|---|
| `spec --bundle {dir} --rootfs {androidPath} [--cwd {dir}] [-- cmd...]` | 在宿主机现有目录生成默认 `config.json`（不连设备、不覆写） |
| `do --root {androidPath} [--cwd {dir}] [--] {cmd...}` | 以默认只读根 + 可写 `/tmp` 前台运行临时容器，退出自动清理 |
| `run [--detach] [--bundle {dir}] {id}` | 创建并运行容器；`--detach` 启动成功即返 0 并保留容器，失败删除 |
| `sandboxexec --rootfs {androidDir} --options {hostFile} [--cwd {dir}] -- {cmd...}` | 从上游 `SandboxOptions` 启动分离容器并输出容器 ID |
| `create --bundle {dir} {id}` / `start {id}` / `delete {id}` | 分步创建命名顶层 Sentry、启动并立即返 0、删除记录 |
| `exec [--cwd {dir}] [--env K=V]... {id} [--] {cmd}` | 在容器内启动新进程（继承创建时 OCI `process`，覆盖 cwd/env，不支持 `--user`） |
| `kill [--all] {id} [sig]` / `pause {id}` / `resume {id}` / `wait {id}` | 发 Linux ABI 信号（默认 `TERM`）、暂停/恢复或等 init 退出（输出 `{"id":"...","exitStatus":N}`，信号退出为 `128 + sig`） |
| `checkpoint` / `restore` / `statefile` | 保存/恢复镜像或本机检查镜像头，见 [checkpoint 与 restore](../kernel/checkpoint.md) |
| `port-forward [--stream {sock}] {id} [localPort:]guestPort` | 经 [TCP 转发](#port-forward)访问容器回环端口 |
| `read [--offset N] [--size N] {id} {guestPath}` | 经 `SharedReadableChannel` 读取容器文件到 stdout（`size=0` 读到 EOF） |

### 诊断、指标与能力查询命令

| 命令 | 行为 |
|---|---|
| `state {id}` / `list [--quiet] [--format text\|json]` | 查询单容器 [JSON 状态](#state) 或列出命名顶层 Sentry |
| `ps [--format table\|json] {id}` / `usage [--full] {id}` / `events [--stats] [--interval S] {id}` | 查 guest 进程、查[容器内存用量](../kernel/capabilities.md#内存文件与用量)或按间隔输出统计事件 JSON |
| `read-control` / `write-control` / `update --pids-limit N` | 读写或更新 [guest cgroup 控制文件](../kernel/capabilities.md#cgroup-控制) |
| `debug` / `profile` / `trace` | 调 Sentry 日志级别/导栈、采 Go 运行时 profile 或管理 [gVisor seccheck 事件会话](#流式诊断指标trace-与-events) |
| `metric-metadata` / `export-metrics` / `metric-server` | 查指标定义、导 Prometheus 文本或在宿主机回环聚合全设备容器指标 |
| `features` / `help platforms` / `cpu-features` / `help syscalls` | 查询 OCI 能力常量、支持平台（仅 `asl`）、目标容器宿主 CPU 特征与 `linux/arm64` syscall 兼容表 |

---

## 关键命令语义与边界

### `state`

`create`/`run`/`restore` 将宿主机 bundle 绝对路径记入 Sentry 出生参数 `bundlePath`。`state` 经 `Supervisor.find` 与 `SentryControl.state()` 输出 `ociVersion`、`id`、`status`（暂停时保留 `running` + `paused: true`）、`bundle`、`pid`（仅存活时输出）、`annotations`（非空时）与 ASL 扩展 `exitCode`；`do` 与 `sandboxexec` 不带 bundle，只输出 `id`/`status`/`exitCode`。

### `spec` 与 `sandboxexec`

- **`spec`**：生成 UID/GID 0、`terminal: false`、只读 rootfs 及 `/proc`、`/dev`、`/dev/pts`、可写 `/tmp` 的默认配置。
- **`sandboxexec`**：解析上游 `SandboxOptions`（textproto 或二进制 PB）并沿用 `run --detach` 语义：`host_mount` 默认只读（`passthrough` 可写）、`sandbox_tmpfs_mount` 建独立 tmpfs、默认不继承宿主机环境、`networking_options` 映射至 `sandbox`/`none` 与 `127.0.0.1` [发布端口](../kernel/network.md#发布端口)；域名规则、`stdout_file`/`stderr_file`、`debug_options` 与 `start_timeout_ms` 明确拒绝。

### 分离模式、`exec` 与 `wait`

- **分离模式**（`start`/`run --detach`/`restore --detach`）：stdin 立即 EOF，stdout/stderr 丢弃，由 Sentry 自建管道以维持 checkpoint/restore 前后宿主 FD 类型一致，无 TTY；退出后保留 `stopped` 记录与退出码至 `delete`。
- **`wait` 与进程死亡**：`wait` 仅订阅退出通知不持有容器生命周期；Sentry 上报前意外死亡记 `137`。Supervisor 死亡中断活跃 gRPC 流，但 `retainSelf=true` 的容器 Sentry 保持存活，认养后可继续查询或删除。

### `port-forward`

在宿主机 `127.0.0.1:{localPort}`（或 `--stream {UnixSocket}` 单连接）监听，每条连接经独立 gRPC 会话调用 `SentryControl.connect("tcp", "127.0.0.1:{guestPort}")`（5 s 超时），支持双向 TCP 半关闭；init 退出或 checkpoint 时结束连接。

### 流式诊断、指标、`trace` 与 `events`

- **共享内存流式导出**：`read`、`debug --stacks`、`profile`（`cpu`/`block`/`mutex`/`trace` 默认 30 s，`heap`/`goroutine` 立即返回，可交 `go tool pprof`/`trace`）、`metric-*` 与 `trace stream` 均经 [`SharedReadableChannel`](../ipc/binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) 传输，容器关闭或 checkpoint 自动中止在途读取。
- **指标与 `metric-server`**：`export-metrics` 默认前缀 `runsc_` 并打 `sandbox={id}` 标签；`metric-server` 默认在宿主机 `127.0.0.1:8080` 提供 `GET /metrics`（`--listen 127.0.0.1:0` 自动选端口），设备异常或并发抓取返回 HTTP 503。
- **`trace` 与 `events`**：`trace` 管理 gVisor seccheck 会话（每容器唯一 `Default` 会话 + `null`/`remote` sink），`trace stream` 独占输出 `4 字节小端长度 + wire.Header + 事件 PB`，关闭读者不删会话；`events` 输出上游 `type: "stats"` JSON。

相关验证见[测试总览](../../testing/overview.md)与[验收结果](../../results/acceptance.md)。
