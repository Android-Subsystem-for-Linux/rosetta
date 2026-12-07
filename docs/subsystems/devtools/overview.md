# 宿主 DevTools CLI 与 Android 接入

[文档目录](../../README.md) · [启动握手与流协议](protocol.md) · [容器引擎](../engine/overview.md) · [术语表](../../guide/glossary.md)

**宿主机 CLI `devtools` 是基于 Cosmopolitan Python（`cosmo-python`）与纯 Python 源码重打包而成的单一双架构 Fat APE（Actually Portable Executable），在 macOS、Linux 与 Windows（x86_64 / arm64）上以同一二进制文件运行，提供 `devtools docker` 与 `devtools runsc` 两个二级命令。**

Android 侧 `devtools/android` 由两个职责严格分离的组件承接：`DevToolsProvider` 独立运行在极薄 `:devtools` 进程，负责 `/host/devtools` 资产下载、`/help` 与 `/attach` 派发；活跃 `runsc` gRPC 会话则由按需命名的顶层 Worker `DevToolsRole`（名 `devtools:worker`，运行于受 `SupervisorService` `BIND_IMPORTANT` 保活的 `:workerN` 进程，免疫 Android 14+ Cached App Freezer）承载，通过公开 `ISupervisor` 与 `ISentry` 操作容器。

```mermaid
flowchart LR
    CLI["devtools Fat APE<br/>macOS / Linux / Windows<br/>runsc（gRPC server）· docker（隧道）"] -->|"content read /attach"| P
    CLI -->|"冷启动：am start-foreground-service"| S
    CLI <-->|"runsc：gRPC over adb reverse"| D
    CLI <-->|"docker：adb forward → abstract socket"| Eng
    subgraph Phone["Android 设备"]
        P["DevToolsProvider<br/>:devtools 极薄进程"] -->|"ISupervisor"| S["SupervisorService<br/>:supervisor 唯一 FGS"]
        P -->|"IDevTools.attach"| D["DevToolsRole<br/>:workerN · BIND_IMPORTANT"]
        S -->|"BIND_IMPORTANT"| D
        D -->|"ISupervisor"| S
        S --> W["Sentry（容器 ID 命名）/ Executor"]
        S --> Eng["EngineRole（dockerd）"]
        D -->|"ISentry"| W
    end
```

## 宿主 Fat APE 运行时架构

`devtools/cli/` 由 Bazel（`//devtools/cli:devtools`）经 `//bazel/rules:cosmo_python.bzl` 将固定版本的 `metaist/cosmo-python` 底座与纯 Python 依赖/源码确定性重打包为单一双架构（`x86_64` + `aarch64`）Fat APE，并作为 `assets/host/devtools`（Deflate 压缩）打入 APK，宿主机可通过 `adb shell content read` 直接拉取运行，见[宿主工具资产](../kernel/assets-and-rootfs.md#宿主工具资产assetshostdevtools)。

| 层 | 源码位置 | 职责 |
|---|---|---|
| `cosmo-python` 底座与隔离启动 | `@cosmo_python`、`/zip/.args`、`src/devtools_cli/__main__.py` | 单文件包含 `x86_64`/`aarch64` Cosmopolitan Python 解释器与裁剪后的标准库（内置 `ssl`/CA 证书、`_ctypes`、`zlib` 等）；`/zip/.args` 通过 `-I -m devtools_cli` 彻底隔离宿主机 Python 环境，入口早期设置纯 Python Protobuf 后端并忽略 `SIGPIPE` |
| 跨平台与传输层 | `devtools/cli/src/devtools_cli/{platform_util,subprocess_util,net_addr,npipe_win,h2_transport,grpc}.py` | 经 `os.uname().sysname` 判定 Windows；`subprocess_util` 固定 `stdin=DEVNULL` 与取消终止；`h2_transport` 基于 `hyper-h2` + `selectors.PollSelector` 实现 h2c gRPC 服务端（含 RFC 9113 §8.1 `RST_STREAM(NO_ERROR)` 与流控）及 RFC 9113 §8.5 `CONNECT` 多路复用池；`npipe_win` 经 `ctypes.CDLL("kernel32.dll" / "advapi32.dll")`、`D:P(A;;GA;;;OW)` 与 `OVERLAPPED.Internal` `NTSTATUS` 实现可取消的 Windows 命名管道 |
| 业务与命令层 | `devtools/cli/src/devtools_cli/{cli,flags,adb,session,spec,statefile,prometheus,metrics}.py`、`commands/` | Go `flag` 兼容解析、`adb reverse`/`forward` 隧道管理、90 秒冷启动握手与 `EdgeSession` 状态机、OCI/`SandboxOptions` 校验、`statefile` 读取、`metric-server` 与 `devtools docker`/`runsc` 全部子命令。Protobuf 消息类与 `.pyi` 桩由工作区唯一 `@protobuf//:protoc` 从 `contracts/proto/` 与 `3rdparty/gvisor` 的 `SandboxOptions` 在 Bazel 输出树单步生成 |
| 打包与依赖锁定 | `devtools/cli/{BUILD.bazel,pyproject.toml,uv.lock}`、`bazel/rules/{uv_lock,cosmo_python}.bzl` | `uv_lock.bzl` 离线解析 `uv.lock` 中的纯 Python `py3-none-any.whl`（`protobuf`、`h2`/`hpack`/`hyperframe` 及仅测试期 `mypy`）；`pack_cosmo_ape.py` 保留 APE 二进制前缀、剔除不需要的标准库、调用底座预编译 `.pyc` 并输出确定性 ZIP 归档 |

## `devtools docker`

`devtools [--device <序列号>] docker [--listen <本机监听地址>]` 在宿主机暴露一个标准 Docker API 端点（macOS / Linux 默认 Unix socket，Windows 默认命名管道），经 `adb forward` 直连设备端 `EngineRole` 的抽象 Unix socket，使宿主机 `docker --context rosetta ...` 可透明管理设备上的容器、镜像与构建。该链路不经过 `DevToolsProvider`、gRPC 或 `DevToolsRole`，冷启动时按需拉起 FGS 并等待 `dockerd` 就绪，详见[容器引擎 — Docker API](../engine/overview.md#docker-api)与[运行指南](../../guide/running.md#使用-docker-cli含显示与音频)。

## `devtools runsc` 架构与边界

| 层 | 负责什么 |
|---|---|
| 宿主 CLI（`devtools runsc`） | 命令解析、读取本机 bundle、adb 设备选择与反向隧道、gRPC 服务端、冷启动拉起 FGS、本机 stdin/stdout/stderr 和退出码 |
| `DevToolsProvider`（`:devtools`） | `/host/devtools`、`/help`，以及维护共享 `SupervisorService` 绑定（`flags=0`）、按需拉起/复用 `DevToolsRole` 并同步派发接入请求；不承载 gRPC 与后台会话，不依赖 Hilt，返回后零后台任务 |
| `DevToolsRole`（`:workerN`） | `@AutoService(RoleFactory::class)` 自动接入通用 Worker 框架、`retainSelf=false`、`persistentArguments=null`；受 `SupervisorService` `BIND_IMPORTANT` 保活，建立唯一认证 gRPC 流并通过公开 `ISupervisor` / `ISentry` / `IExecSession` 执行命令与 stdio 转发 |
| Supervisor 管理层 | Worker 进程树：命名的顶层 Worker、级联停止、死亡记录与退出码；不解释 CLI、`port`/`token`、gRPC 消息或容器语义 |

`DevToolsProvider` 与 `DevToolsRole` 均位于 `devtools/android/`，不依赖 App 业务类、资源或示例配置，不访问 `WorkerTree`、Room 或 Supervisor 私有作用域，也不加载 Go/Rust 或 WebView。

```mermaid
flowchart LR
    D["选择并固定 adb 设备"] --> C["content read /attach<br/>冷启动遇 need_supervisor 则拉起 FGS 重试"]
    C --> W["DevToolsProvider 派发至<br/>DevToolsRole（:workerN）"]
    W --> G["认证 gRPC → SupervisorConnected"]
    G --> Start["Start / stdio / Exit"]
```

启动握手、重绑与流式帧格式见[启动握手与流协议](protocol.md)。

## `runsc` 命令参考

公开命令是上游 runsc 的子集：`spec`、`do`、`run`、`create`、`start`、`exec`、`port-forward`、`kill`、`state`、`delete`、`pause`、`resume`、`checkpoint`、`restore`、`statefile`、`wait`、`ps`、`usage`、`events`、`read-control`、`write-control`、`update`、`read`、`debug`、`profile`、`trace`、`metric-metadata`、`export-metrics`、`metric-server`、`list`、`features`、`cpu-features`、`flags`、`help platforms`、`help syscalls` 与 `sandboxexec`。

参数分三层，沿用 Go `flag` 兼容的终止与单/双横杠规则：`devtools` 全局选项（仅 `--device`）、`runsc` 全局选项、各子命令选项。`devtools` 解析到第一个非选项参数即停止，把其余 argv 原样交给 `runsc`，guest 程序自己的 `--device` 不受影响。`run`/`create`/`restore` 新建容器 ID 只能由字母、数字和 `_+.-` 组成；带 `:` 的 ID 属于[容器引擎](../engine/overview.md)，其他查询命令可用它查看引擎容器。

```sh
devtools runsc spec --bundle ./bundle --rootfs /data/user/0/com.github.rosetta.app/files/rootfs -- /bin/sh
devtools --device emulator-5554 runsc do --root /data/user/0/com.github.rosetta.app/files/rootfs -- /bin/sh -c 'echo ok'
devtools --device emulator-5554 runsc run --bundle ./bundle demo
devtools --device emulator-5554 runsc create --bundle ./bundle background
devtools --device emulator-5554 runsc start background
devtools --device emulator-5554 runsc wait background
devtools --device emulator-5554 runsc delete background
devtools --device emulator-5554 runsc exec demo -- /bin/ls -l /
devtools --device emulator-5554 runsc kill --all demo TERM
devtools --device emulator-5554 runsc checkpoint --image-path /data/user/0/com.github.rosetta.app/files/checkpoints/demo demo
devtools --device emulator-5554 runsc restore --bundle ./bundle --image-path /data/user/0/com.github.rosetta.app/files/checkpoints/demo demo
devtools --device emulator-5554 runsc usage --full demo
devtools --device emulator-5554 runsc events --stats demo
devtools --device emulator-5554 runsc list --format=json
devtools --device emulator-5554 runsc help platforms
devtools runsc help run
```

| 参数或命令 | 行为 |
|---|---|
| `flags` / `--version` | 本机列出支持的全局选项，或报告 runsc 构建版本与 OCI 规范版本（工作树有改动时带 `-dirty`） |
| `spec --bundle <目录> --rootfs <Android 绝对路径> [--cwd <guest 目录>] [-- 程序 参数...]` | 只在宿主机现有 bundle 目录创建 `config.json`，不连接设备、不覆盖已有文件；bundle 默认当前目录，rootfs 必填，cwd 默认 `/`，程序默认 `sh` |
| `do --root <Android 绝对路径> [--cwd <guest 目录>] [--] <程序> [参数…]` | 用 `spec` 默认配置前台执行，生成临时容器 ID，退出后自动清理；rootfs 只读，`/tmp` 可写 |
| `devtools --device <序列号>` | 放在二级命令前（`devtools --device X runsc …`），只影响本次 adb 连接；显式 `--device` 优先于 `ANDROID_SERIAL`，均未指定时由 adb 选择唯一设备，首次 `get-serialno` 后全程固定序列号 |
| `runsc --network sandbox\|none` | 放在 `runsc` 之后、子命令前，把 `dev.gvisor.flag.network` 写入 `run`/`create`/`restore`/`do`/`sandboxexec` 提交的 OCI annotations；冲突或 `--network=host` 报错，见[容器网络](../kernel/network.md#网络模式) |
| `run [--detach] [--bundle <目录>] <ID>` | 读取宿主机 bundle 的 `config.json` 创建并运行容器；`--detach` 启动成功即返回 0 并保留容器，启动失败删除容器 |
| `sandboxexec --rootfs <Android 目录> --options <宿主机文件> [--cwd <guest 目录>] -- <guest 程序> [参数…]` | 从上游 `SandboxOptions` 启动分离容器，成功后输出一行容器 ID |
| `create --bundle <目录> <ID>` / `start <ID>` | `create` 创建容器但不执行 init，由 Supervisor 持为命名顶层 Worker；`start` 启动已创建容器并立即返回 0 |
| `port-forward [--stream <宿主机 Unix socket>] <ID> [本机端口:]guest端口` | 通过 [TCP 转发](#port-forward) 访问容器回环端口 |
| `restore [--detach] --bundle <目录> --image-path <Android 目录> <ID>` | 从 checkpoint 镜像恢复容器，见 [checkpoint 与 restore](../kernel/checkpoint.md) |
| `checkpoint [--leave-running] --image-path <Android 目录> <ID>` | 保存容器镜像到 Android 目录；`--leave-running` 保持原运行/暂停状态 |
| `statefile [--list \| --get <键>] [--key <密钥>] <宿主机镜像文件>` | 本机读取 checkpoint 镜像头，见[检查镜像](../kernel/checkpoint.md#检查镜像) |
| `kill [--all] <ID> [信号]` | 向 init 或全部进程发送 Linux ABI 信号（默认 `TERM`） |
| `wait <ID>` | 等待 init 退出，stdout 输出 `{"id":"<ID>","exitStatus":N}`（信号退出为 `128 + 信号编号`），CLI 退出码 0 |
| `state <ID>` | 查询单个容器的 [JSON 状态](#state)；不存在或已删除报错 |
| `list [--quiet] [--format text\|json]` | 列出 `ISupervisor.listWorkers()` 中命名的顶层 Sentry，状态取自 `ISentry.state()` 或死亡记录；`--quiet` 优先于 `--format` 仅输出 ID；JSON 输出 `{id, status, exitCode}` 数组 |
| `ps [--format table\|json] <ID>` | 查询运行或暂停容器的 guest 进程（按 guest PID 排序）；`json` 按上游语义输出 PID 数组 |
| `usage [--full] <ID>` | 输出[容器内存用量](../kernel/memory.md#容器内存用量)的 JSON |
| `events [--stats] [--interval <秒>] <ID>` | 立即输出一行统计 JSON，默认每 5 秒持续采样；`--stats` 只采一次 |
| `read-control` / `write-control` / `update --pids-limit <上限>` | 读写或更新 [guest cgroup 控制文件](../kernel/capabilities.md#cgroup-控制) |
| `read [--offset <偏移>] [--size <字节数>] <ID> <guest 绝对路径>` | 经 `SharedByteStream` 读取运行或暂停容器内文件原始字节到 stdout（`size=0` 读到 EOF） |
| `debug [--log-level warning\|info\|debug] [--stacks] [--ps] <ID>` | 调整 Sentry 日志级别（也可用 0/1/2），或导出 Go goroutine 栈与 guest 进程表 |
| `profile <cpu\|heap\|goroutine\|block\|mutex\|trace> [选项] <ID>` | 采集目标容器 Sentry 的 Go 运行时性能/栈/trace 数据 |
| `trace <create\|delete\|list\|metadata\|stream> [选项] <ID>` | 管理目标 Sentry 的 [gVisor 事件会话](#trace) |
| `metric-metadata <ID>` / `export-metrics` / `metric-server` | 查询指标定义、按 Prometheus 文本格式导出单容器指标，或在宿主机回环聚合全设备容器指标 |
| `features` / `help platforms` | 查询 Provider 的 OCI 能力常量（JSON）与支持的 Sentry 平台（当前仅 `systrap`），无需创建容器 |
| `cpu-features [--bitmask] <ID>` / `help syscalls [选项] <ID>` | 查询目标 Sentry 看到的 Android 宿主 CPU 特征与 gVisor syscall 兼容表 |
| `exec [--cwd <guest 目录>] [--env <名称=值>]… <ID> [--] <命令>` | 在容器内启动新进程，覆盖 cwd/env，保留程序自身所有参数 |
| 帮助与错误码 | `--help`/`-h`、`help [命令]` 本机退出 0；参数错误本机退出 2；运行/连接错误退出 1；未支持的上游选项（如 `--platform`/`--root`/`--debug`/`--network=host`）明确拒绝 |

bundle 的 `config.json` 由宿主机读取；OCI 中 rootfs、bind 源和 guest 路径仍按原契约解释，宿主文件路径指向 Android，CLI 不改写成本机路径。信号名和数值采用 **Linux ABI**。

### 关键命令语义

#### `state`

`create`/`run`/`restore` 把宿主机 `config.json` 所在 bundle 绝对路径写入 Sentry 出生参数 `bundlePath`。`state` 经 `ISupervisor.find` 与 `ISentry.state()` 组装 JSON：`ociVersion`（`features` 报告的最高支持版本）、`id`、`status`（暂停时保留 `running` 并附 `paused: true`）、`bundle`、`pid`（Android Sentry 进程 PID）、`annotations` 与 Rosetta 扩展字段 `exitCode`（`stopped` 时返回最终退出码）。`do` 与 `sandboxexec` 不带 bundle，只输出 `id`/`status`/`exitCode`。

#### `spec` 与 `sandboxexec`

- `spec` 生成默认配置：UID/GID 为 0、`terminal: false`、rootfs 只读，挂载 `/proc`、`/dev`、`/dev/pts` 与可写 `/tmp`，`PATH` 包含标准 bin/sbin。
- `sandboxexec` 从 `--options` 读取上游 `SandboxOptions`（textproto 或二进制 Protobuf）并沿用 `run --detach`：`host_mount` 默认只读，显式 `passthrough` 允许写回；`sandbox_tmpfs_mount` 创建独立 tmpfs；环境默认不继承宿主机；`networking_options` 支持 `enable_external_networking` 与发布到 Android `127.0.0.1` 的 `port_mappings`（见[发布端口](../kernel/network.md#发布端口)）；域名规则、`stdout_file`/`stderr_file`、`debug_options` 与 `start_timeout_ms` 明确拒绝。

#### 分离模式

`start`、`run --detach` 与 `restore --detach` 的 stdin 立即 EOF，stdout/stderr 丢弃，不建立后台宿主机转发进程，由 Sentry 自建管道（保证 checkpoint/restore 前后宿主 FD 类型一致）。需要日志时由 guest 程序按普通文件重定向；不提供 TTY/console-socket。init 退出后保留 `stopped` 状态和退出码直至 `delete`。

#### `exec`

从容器创建时的 OCI `process` 继承 env、cwd、UID/GID、附加组、capabilities 和 umask（不读取 init 后续修改）；`--cwd` 与 `--env` 仅影响本次 exec；不支持 `--user` 等身份覆盖。

#### `port-forward`

`devtools runsc port-forward <ID> 8080:80` 在宿主机 `127.0.0.1:8080` 监听（或 `--stream <Unix socket>` 单连接转发），每条连接经一条 gRPC 会话转发至容器初始网络命名空间的 `127.0.0.1:80`（`ISentry.connect("tcp", ...)`，5 秒建连超时），支持 TCP 半关闭，init 退出或 checkpoint 结束已有连接。

#### `wait` 与进程死亡

`wait` 订阅容器退出通知，不持有容器生命周期；Sentry 在报告退出码前意外死亡时 Supervisor 记录 137。`DevToolsRole` 的 `retainSelf=false`，Supervisor 死亡会令 AMS 立即销毁 `DevToolsRole` 并中断所有活跃 gRPC 流；`retainSelf=true` 的容器 Sentry 保持存活，Supervisor 重启认养后可继续查询或删除。

#### `ps`、文件读取、调试与 `profile`

- `ps` 列为 `UID PID PPID PGID C TTY STIME TIME CMD`，基于 guest PID namespace，查询不暂停容器。
- `read`、`debug --stacks`、`profile`、`metric-metadata`、`export-metrics` 均经 [`SharedByteStream`](../ipc/binder.md#共享内存字节流sharedbytestream) 传输；容器关闭或 checkpoint 会中止进行中的读取。
- `profile` 采集 Sentry 进程 Go 运行时数据（`cpu`/`block`/`mutex`/`trace` 默认 30 秒，`heap`/`goroutine` 立即输出），可用 `go tool pprof` / `go tool trace` 分析；executor 侧执行耗时由执行端工具测量。

#### 指标与 `metric-server`

`export-metrics` 默认前缀 `runsc_`，`sandbox` 标签为容器 ID。`metric-server` 默认在宿主机回环 `127.0.0.1:8080` 提供 `GET /metrics`（`--listen 127.0.0.1:0` 自动选端口），每次请求枚举并合并全设备运行/暂停容器的指标，设备异常或并发抓取返回 HTTP 503。

#### `trace`

管理 gVisor 事件会话（非 Go `profile trace`）：每容器支持一个 `Default` 会话与一个 sink（`null` 或 `remote`）。`trace stream <ID>` 独占读取 `remote` 事件，stdout 每条记录为 **4 字节小端长度 + 上游完整数据包**（`wire.Header` + 事件 Protobuf），经 `SharedByteStream` 转发，关闭读者不删除会话。

#### CPU 特征与 syscall 表

`cpu-features` 与 `help syscalls` 可在已创建、运行或暂停容器上查询，分别返回 gVisor 检测到的 Android 宿主 CPU 特征与 `linux/arm64` 注册 syscall 表（x64 程序经用户态兼容层复用这套内核 ABI）。

#### `events`

每次采样经 `ISentry.stats().payload()` 取得 `ContainerStats`，沿用上游 `type: "stats"` JSON：`data.cpu.usage.total`（guest CPU 累计纳秒）、`data.memory.usage.usage`（同默认 `usage`）、`data.pids.current`（含线程的 guest 任务数）与 `data.network_interfaces`（初始网络命名空间收发计数）。

相关验证见[测试体系 — 宿主 runsc 集成测试](../../testing/overview.md#宿主-runsc-集成测试)与[验收结果](../../results/acceptance.md)。
