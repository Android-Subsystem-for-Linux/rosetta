# 宿主 DevTools CLI 与 Android 接入

[文档目录](../../README.md) · [启动握手与流协议](protocol.md) · [容器引擎](../engine/overview.md) · [术语表](../../guide/glossary.md)

> 对应代码：`devtools/python/cli/` · `devtools/python/common/` · `devtools/kotlin/`

**宿主机 CLI `devtools` 是基于 Cosmopolitan Python（`cosmo-python`）与纯 Python 源码重打包而成的单一双架构 Fat APE（Actually Portable Executable），在 macOS、Linux 与 Windows（x86_64 / arm64）上以同一二进制文件运行，提供 `devtools docker`、`devtools runsc` 与 `devtools display` 三个二级命令。**

Android 侧 `devtools/kotlin` 与 `assets/host/devtools` 随可选动态特性分包 `split_devtools`（及全量单包）分发，未安装 `split_devtools` 时 `base.apk` 不含 `DevToolsProvider` 与宿主 Fat APE。`DevToolsProvider` 运行在 `:boss` 进程以复用唯一 FGS 生命周期（免受 Android 14+ Cached App Freezer 冻结），仅对外提供 `/host/devtools` 资产下载、`/help` 与 `/attach` 认证 `DevToolsEdge` gRPC 会话；代码上零 Hilt 耦合，不访问 `EmployeeTree`/Room 或 Boss 私有作用域，仅经公开 `Boss`/`SentryControl`/`ExecSessionControl` 与 `BinderDiscovery` 协作（如 `app/devtools` 经 `MainStageContributor` + `BinderDiscovery.publish` 发布的 `DisplayExtension`）。

```mermaid
flowchart TB
    CLI["宿主机 devtools Fat APE（macOS / Linux / Windows）<br/>runsc / display（DevToolsEdge gRPC server） · docker（HTTP/2 CONNECT 隧道）"]
    subgraph Phone["Android 设备"]
        P["DevToolsProvider<br/>（:boss · split_devtools）"]
        S["BossService<br/>（:boss 唯一 FGS · 进程树）"]
        W["Sentry（容器 ID 命名）<br/>与 Executor 子进程"]
        Eng["EngineRole<br/>dockerd + containerd"]
        App["主进程宿主 + DevToolsStageContributor<br/>DisplayExtension (@BinderService)"]
        P -->|"Boss"| S
        P -->|"SentryControl"| W
        P <-->|"BinderDiscovery（P2P 广播发现 + DisplayExtension RPC）"| App
        S --> W
        S --> Eng
    end
    CLI -->|"content read /attach"| P
    CLI <-->|"runsc / display：adb reverse h2c gRPC"| P
    CLI -->|"冷启动：am start-foreground-service"| S
    CLI -->|"display open：am start -W MainActivity"| App
    CLI <-->|"docker：adb forward 抽象 socket"| Eng
```

---

## 宿主 Fat APE 运行时架构

`devtools/python/cli/` 由 Bazel（`//devtools/python/cli:devtools`）经 `//bazel/rules:cosmo_python.bzl` 将固定版本的 `metaist/cosmo-python` 底座与纯 Python 依赖/源码确定性重打包为单一双架构（`x86_64` + `aarch64`）Fat APE，并作为 `assets/host/devtools`（ZIP `STORED` 不二次压缩）打入可选 `split_devtools`（全量单包一并聚合），宿主机在安装 `split_devtools` 后可通过 `adb shell content read` 直接拉取运行，见[宿主工具资产](../kernel/assets-and-rootfs.md#宿主工具资产与-ui-字体)。

| 层 | 源码位置 | 职责 |
|---|---|---|
| `cosmo-python` 底座与隔离启动 | `@cosmo_python`、`/zip/.args`、`src/devtools_cli/__main__.py` | 单文件包含 `x86_64`/`aarch64` Cosmopolitan Python 与裁剪标准库（内置 `asyncio`、`ssl`/CA、`_ctypes`、`zlib`）；`/zip/.args` 以 `-I -m devtools_cli` 隔离宿主机 Python，入口设纯 Python Protobuf 与 `MULTIDICT_NO_EXTENSIONS=1`、忽略 `SIGPIPE`，显式运行于 `SelectorEventLoop(PollSelector())` |
| 跨平台与传输层 | `devtools/python/common/src/devtools_common/{platform,subprocess_util,adb_core,adb_sync,adb_async,h2_connect}.py`、`devtools/python/cli/src/devtools_cli/{net_addr,npipe_win,session}.py` | 共享模块统一按 `os.uname().sysname` 判定 Windows、管理异步/同步子进程与 ADB 命令，并复用 `H2ConnectPool` 实现 RFC 9113 §8.5 `CONNECT` 池；CLI 侧 `session` 继承 `DevToolsEdgeBase` 实现 h2c gRPC 双向流与 90 s 引导状态机，`npipe_win` 经 `ctypes` 调 `kernel32.dll`/`advapi32.dll` 实现可取消 Windows 命名管道 |
| 业务与命令层 | `devtools/python/cli/src/devtools_cli/{cli,click_go,adb,spec,statefile,prometheus,metrics}.py`、`commands/` | 基于 `click`（`allow_interspersed_args=False` + Go 风格单横杠长选项归一化）组织三层命令树；`text_format.Parse` 解析 `SandboxOptions`；`prometheus-client` 驱动 `MetricServer`；`*_pb2.py`/`*_pb2.pyi`/`*_grpc.py` 在输出树单步生成 |
| 打包与依赖锁定 | 根 `pyproject.toml` / `uv.lock`、`devtools/python/{common,cli}/BUILD.bazel`、`bazel/rules/{uv_lock,cosmo_python}.bzl` | `uv_lock.bzl` 按成员闭包离线筛选纯 Python wheel（`@py_deps`）；`pack_cosmo_ape.py` 预编译 `.pyc` 并输出确定性 ZIP 归档 |

---

## `devtools docker`

`devtools [--device <序列号>] docker [--socket <本机监听地址>] [--context <名字>]` 在宿主机暴露标准 Docker API 端点（macOS/Linux 默认 `~/.asl/docker.sock`，Windows 默认 `\\.\pipe\asl-docker`）并创建或更新指向它的 docker context（默认 `asl`；本机无 `docker` CLI 且未显式指定 `--context` 时打印 `export DOCKER_HOST=...`），经 `adb forward` 直连设备端 `EngineRole` 抽象 Unix socket。该链路不经过 `DevToolsProvider` 或 gRPC：启动时直接触发 `am start-foreground-service` 拉起 FGS 并立即建立 `adb forward` 监听，每条客户端连接按需打开 HTTP/2 `CONNECT` 流并在错误时自动重建，详见[容器引擎 — Docker API](../engine/overview.md#docker-api)与[运行指南](../../guide/running.md#使用-docker-cli)。

---

## `devtools display`

`devtools [--device <序列号>] display open <container_id> [--name <显示名称>]` 与 `devtools [--device <序列号>] display close` 经统一 `DevToolsEdge` gRPC 会话发送强类型 `Display` 命令（`open` / `close`）：

- `display open` 先由宿主机执行 `adb shell -T am start -W -n com.github.asl.rosetta/com.github.asl.rosetta.MainActivity` 拉起前台页面（豁免 Android 后台启动限制；装有 `split_display` 时由 `SplitComponentFactory` 经 `ActivityOverride` SPI 直接实例化 `DisplayDashboardActivity`，未安装时回落 `base` 的 `MainActivity`），再经 `DevToolsEdge` 将命令交给 `:boss` 内的 `DevToolsCommand`；
- `DevToolsCommand` 经 `BinderDiscovery.invoke(DisplayExtensionBinder)` 协程调用由 `app/devtools`（`DevToolsStageContributor`）在主进程 `MainStage` 通过 `BinderDiscovery.publish` 发布的 `DisplayExtension`（未安装 `split_display` 时 `open` 直接返回 `FeatureNotInstalledException`；跨进程无中心发现、死亡摘除与冻结边界见[跨进程端点发现](protocol.md#跨进程端点发现binderdiscovery)）。

---

## `devtools runsc` 架构与边界

| 层 | 负责什么 |
|---|---|
| 宿主 CLI（`devtools runsc`） | 命令解析、读取本机 bundle、adb 设备选择与反向隧道、gRPC 服务端、冷启动拉起 FGS、本机 stdio 与退出码 |
| `DevToolsProvider`（`devtools/kotlin/`） | `/host/devtools`、`/help` 与 `/attach`；维护唯一共享 `Boss` 绑定（`flags=0`）、建立认证 gRPC 流并经公开 Binder RPC 执行命令与 stdio 转发；不加载 Go/Rust/WebView |
| Boss 管理层 | Employee 进程树：命名顶层 Employee、级联停止、死亡记录与退出码；不感知 CLI、`port`/`token`、gRPC 或容器语义 |

```mermaid
flowchart TB
    D["1. 选择并固定 adb 设备序列号"] --> C["2. content read /attach<br/>同步返回 AttachResult{accepted}"]
    C --> G["3. 建立认证 h2c gRPC 流<br/>（冷启动按需 StartBoss）→ BossConnected"]
    G --> Start["4. 提交唯一业务 Start<br/>双向转发 stdio 并以 Exit 退出"]
```

启动握手、重绑与流式帧格式见[启动握手与流协议](protocol.md)。

---

## `runsc` 命令参考

参数分三层，沿用 Go `flag` 兼容的终止与单/双横杠规则：`devtools` 全局选项（仅 `--device`）、`runsc` 全局选项、各子命令选项。`devtools` 解析到第一个非选项参数即停止，其余 argv 原样交给 `runsc`，guest 自己的 `--device` 不受影响。`run`/`create`/`restore` 新建容器 ID 只能含字母、数字与 `_+.-`；带 `:` 的 ID 属于[容器引擎](../engine/overview.md)，查询命令可用它查看引擎容器。

```sh
devtools runsc spec --bundle ./bundle --rootfs /data/user/0/com.github.asl.rosetta/files/rootfs -- /bin/sh
devtools --device emulator-5554 runsc do --root /data/user/0/com.github.asl.rosetta/files/rootfs -- /bin/sh -c 'echo ok'
devtools --device emulator-5554 runsc run --bundle ./bundle demo
devtools --device emulator-5554 runsc create --bundle ./bundle background
devtools --device emulator-5554 runsc start background
devtools --device emulator-5554 runsc wait background
devtools --device emulator-5554 runsc delete background
devtools --device emulator-5554 runsc exec demo -- /bin/ls -l /
devtools --device emulator-5554 runsc kill --all demo TERM
devtools --device emulator-5554 runsc checkpoint --image-path /data/user/0/com.github.asl.rosetta/files/checkpoints/demo demo
devtools --device emulator-5554 runsc restore --bundle ./bundle --image-path /data/user/0/com.github.asl.rosetta/files/checkpoints/demo demo
devtools --device emulator-5554 runsc usage --full demo
devtools --device emulator-5554 runsc events --stats demo
devtools --device emulator-5554 runsc list --format=json
devtools --device emulator-5554 runsc help platforms
devtools runsc help run
```

### 全局选项与退出码

| 参数或命令 | 行为 |
|---|---|
| `devtools --device <序列号>` | 置于二级命令前，优先级高于 `ANDROID_SERIAL`；首次 `get-serialno` 后全程固定序列号 |
| `runsc --network sandbox\|none\|host` | 置于 `runsc` 后、子命令前，写入 OCI `dev.gvisor.flag.network` annotation；冲突时报错，见[容器网络](../kernel/network.md#网络模式) |
| `runsc --network-bind <目标>` | 置于 `runsc` 后、子命令前，写入 OCI `dev.asl.network.bind` annotation（`wifi`/`cellular`/`ethernet`/`vpn`/`bluetooth`/`usb`/`iface:<接口名>`）；与 `--network=none` 或已有不同 annotation 冲突时报错 |
| `flags` / `--version` | 本机列出支持的全局选项，或报告 runsc 构建版本与 OCI 规范版本（工作树有改动带 `-dirty`） |
| 帮助与错误码 | `--help`/`-h`、`help [命令]` 本机退出 0；参数错误退出 2；运行/连接错误退出 1；未支持上游选项明确拒绝 |

### 容器生命周期与文件

| 命令 | 行为 |
|---|---|
| `spec --bundle <目录> --rootfs <Android 绝对路径> [--cwd <guest 目录>] [-- 程序 参数...]` | 只在宿主机现有 bundle 目录创建 `config.json`，不连设备、不覆盖已有文件；默认当前目录、cwd `/`、程序 `sh` |
| `do --root <Android 绝对路径> [--cwd <guest 目录>] [--] <程序> [参数…]` | 用 `spec` 默认配置前台执行，生成临时容器 ID，退出自动清理；rootfs 只读，`/tmp` 可写 |
| `run [--detach] [--bundle <目录>] <ID>` | 读取宿主机 bundle `config.json` 创建并运行容器；`--detach` 启动成功即返回 0 并保留容器，失败则删除 |
| `sandboxexec --rootfs <Android 目录> --options <宿主机文件> [--cwd <guest 目录>] -- <程序> [参数…]` | 从上游 `SandboxOptions` 启动分离容器，成功后输出一行容器 ID |
| `create --bundle <目录> <ID>` / `start <ID>` / `delete <ID>` | `create` 创建容器但不执行 init，由 Boss 持为命名顶层 Employee；`start` 启动并立即返回 0；`delete` 清理记录 |
| `exec [--cwd <guest 目录>] [--env <名称=值>]… <ID> [--] <命令>` | 在容器内启动新进程，覆盖 cwd/env，保留程序自身参数 |
| `kill [--all] <ID> [信号]` / `pause <ID>` / `resume <ID>` | 向 init 或全部进程发送 Linux ABI 信号（默认 `TERM`），或暂停/恢复容器 |
| `wait <ID>` | 等待 init 退出，stdout 输出 `{"id":"<ID>","exitStatus":N}`（信号退出为 `128 + 信号编号`），CLI 退出码 0 |
| `checkpoint` / `restore` / `statefile` | 保存/恢复 checkpoint 镜像（`--image-path` 为 Android 目录）或本机检查镜像头，见 [checkpoint 与 restore](../kernel/checkpoint.md) |
| `port-forward [--stream <宿主机 Unix socket>] <ID> [本机端口:]guest端口` | 通过 [TCP 转发](#port-forward) 访问容器回环端口 |
| `read [--offset <偏移>] [--size <字节数>] <ID> <guest 绝对路径>` | 经 `SharedReadableChannel` 读取容器内文件原始字节到 stdout（`size=0` 读到 EOF） |

### 诊断、指标与能力查询

| 命令 | 行为 |
|---|---|
| `state <ID>` / `list [--quiet] [--format text\|json]` | 查询单个容器 [JSON 状态](#state) 或列出命名顶层 Sentry（`--quiet` 仅输出 ID，JSON 输出 `{id, status, exitCode}` 数组） |
| `ps [--format table\|json] <ID>` | 查询运行/暂停容器的 guest 进程（按 guest PID 排序）；`json` 输出 PID 数组 |
| `usage [--full] <ID>` / `events [--stats] [--interval <秒>] <ID>` | 输出[容器内存用量](../kernel/capabilities.md#内存文件与用量)或统计事件 JSON（默认每 5 秒采样，`--stats` 只采一次） |
| `read-control` / `write-control` / `update --pids-limit <上限>` | 读写或更新 [guest cgroup 控制文件](../kernel/capabilities.md#cgroup-控制) |
| `debug` / `profile` / `trace` | 调 Sentry 日志级别或导出栈/进程表；采集 Go 运行时 profile；管理 [gVisor 事件会话](#流式诊断指标trace-与-events) |
| `metric-metadata` / `export-metrics` / `metric-server` | 查询指标定义、导出 Prometheus 文本格式指标，或在宿主机回环聚合全设备容器指标 |
| `features` / `help platforms` / `cpu-features` / `help syscalls` | 查询 OCI 能力常量、支持平台（仅 `asl`）、目标容器宿主 CPU 特征与 `linux/arm64` syscall 兼容表 |

bundle 的 `config.json` 由宿主机读取；OCI 中 rootfs、bind 源与 guest 路径仍按原契约解释（宿主路径指向 Android），CLI 不改写成本机路径。信号名和数值采用 **Linux ABI**。

### 关键命令语义

#### `state`

`create`/`run`/`restore` 把宿主机 bundle 绝对路径写入 Sentry 出生参数 `bundlePath`。`state` 经 `Boss.find` 与 `SentryControl.state()` 组装 JSON：`ociVersion`、`id`、`status`（暂停时保留 `running` 并附 `paused: true`）、`bundle`、`pid`（仅存活时输出 Android Sentry PID）、`annotations`（非空时输出）与 ASL 扩展 `exitCode`（带 bundle 时始终输出）。`do` 与 `sandboxexec` 不带 bundle，只输出 `id`/`status`/`exitCode`。

#### `spec` 与 `sandboxexec`

- `spec` 生成默认配置：UID/GID 为 0、`terminal: false`、rootfs 只读，挂载 `/proc`、`/dev`、`/dev/pts` 与可写 `/tmp`，`PATH` 含标准 bin/sbin。
- `sandboxexec` 读取上游 `SandboxOptions`（textproto 或二进制 Protobuf）并沿用 `run --detach`：`host_mount` 默认只读，显式 `passthrough` 允许写回；`sandbox_tmpfs_mount` 建独立 tmpfs；环境默认不继承宿主机；`networking_options` 支持 `enable_external_networking` 与发布到 Android `127.0.0.1` 的 `port_mappings`（见[发布端口](../kernel/network.md#发布端口)）；域名规则、`stdout_file`/`stderr_file`、`debug_options` 与 `start_timeout_ms` 明确拒绝。

#### 分离模式、`exec` 与 `wait`

- **分离模式**（`start`、`run --detach`、`restore --detach`）：stdin 立即 EOF，stdout/stderr 丢弃，由 Sentry 自建管道（保证 checkpoint/restore 前后宿主 FD 类型一致），不提供 TTY；init 退出后保留 `stopped` 状态与退出码直至 `delete`。
- **`exec`**：从容器创建时的 OCI `process` 继承 env、cwd、UID/GID、附加组、capabilities 与 umask；`--cwd`/`--env` 仅影响本次 exec，不支持 `--user`。
- **`wait` 与进程死亡**：`wait` 订阅退出通知不持有容器生命周期；Sentry 在报告退出码前意外死亡记 137。Boss 死亡会立即中断活跃 gRPC 流，但 `retainSelf=true` 的容器 Sentry 保持存活，Boss 重启认养后可继续查询或删除。

#### `port-forward`

`devtools runsc port-forward <ID> 8080:80` 在宿主机 `127.0.0.1:8080` 监听（或 `--stream <Unix socket>` 单连接转发），每条连接经独立 gRPC 会话连向容器初始网络命名空间的 `127.0.0.1:80`（`SentryControl.connect("tcp", ...)`，5 s 建连超时），支持 TCP 半关闭，init 退出或 checkpoint 结束已有连接。

#### 流式诊断、指标、`trace` 与 `events`

- **`read`/`debug --stacks`/`profile`/`metric-*`/`trace stream`**：均经 [`SharedReadableChannel`](../ipc/binder.md#共享内存字节通道sharedreadablechannel--sharedwritablechannel) 传输，容器关闭或 checkpoint 会中止在途读取。`profile`（`cpu`/`block`/`mutex`/`trace` 默认 30 s，`heap`/`goroutine` 立即输出）采集 Sentry Go 运行时数据，可用 `go tool pprof`/`trace` 分析。
- **指标与 `metric-server`**：`export-metrics` 默认前缀 `runsc_`，`sandbox` 标签为容器 ID；`metric-server` 默认在宿主机 `127.0.0.1:8080` 提供 `GET /metrics`（`--listen 127.0.0.1:0` 自动选端口），设备异常或并发抓取返回 HTTP 503。
- **`trace`**：管理 gVisor seccheck 事件会话（非 Go `profile trace`）：每容器一个 `Default` 会话与一个 sink（`null` 或 `remote`）。`trace stream <ID>` 独占读取 `remote` 事件，stdout 每条记录为 **4 字节小端长度 + 上游完整数据包**（`wire.Header` + 事件 Protobuf），关闭读者不删除会话。
- **`events`**：经 `SentryControl.stats(containerId)` 输出上游 `type: "stats"` JSON（`data.cpu.usage.total`、`data.memory.usage.usage`、`data.pids.current` 与 `data.network_interfaces`）。

相关验证见[测试体系 — 宿主 runsc 集成测试](../../testing/overview.md#宿主-runsc-集成测试)与[验收结果](../../results/acceptance.md)。
