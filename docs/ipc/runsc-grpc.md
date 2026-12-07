# 宿主 devtools runsc 与 Android 接入

[文档目录](../README.md) · [启动与控制接口](runsc-control.md) · [参数、stdio 与取消](runsc-stream.md) · [术语表](../guide/glossary.md)

**runsc 在 Mac 运行。`devtools/android` 的 `DevToolsProvider` 独立运行在极薄 `:devtools` 进程，负责 `/host/devtools`、`/help` 与 `/attach` 派发；活跃 gRPC 会话由按需命名的顶层 Worker `DevToolsRole`（`devtools:worker`，运行在受 `SupervisorService` `BIND_IMPORTANT` 保活的 `:workerN` 进程，免疫 Cached App Freezer）承载，经公开 `ISupervisor` 把每个容器创建为以容器 ID 命名的顶层 Sentry Worker，其余命令直接调用它的 `ISentry`。** content 同步完成接入派发（冷启动时返回 `need_supervisor` 指示 Mac 拉起 FGS 后重试），随后仅由 `DevToolsRole` 建立唯一一条认证 gRPC 流。

```mermaid
flowchart LR
    CLI["devtools runsc<br/>命令解析 / bundle / 本机 stdio"] -->|"content read：接入派发 / need_supervisor"| P
    CLI -->|"冷启动时：am start-foreground-service"| S
    CLI <-->|"gRPC · adb reverse"| D
    subgraph Phone["Android"]
        P["DevToolsProvider<br/>:devtools 进程 / 极薄入口 / 共享绑定"] -->|"ISupervisor"| S["SupervisorService<br/>:supervisor / 唯一 FGS / Worker 进程树"]
        P -->|"IDevTools.attach"| D["DevToolsRole<br/>:workerN / BIND_IMPORTANT / CLI 会话"]
        S -->|"BIND_IMPORTANT"| D
        D -->|"ISupervisor"| S
    end
    UI["App UI"] -->|"同一公开 AIDL"| S
    S --> W["sentry（容器 ID 命名）/ executor"]
    D -->|"ISentry"| W
```

| 层 | 负责什么 |
|---|---|
| Mac CLI | 标准命令解析、读取本机 bundle、adb 设备选择与反向隧道、gRPC 服务端、冷启动拉起 FGS、本机 stdin/stdout/stderr 和退出码 |
| DevToolsProvider（`:devtools`） | `/host/devtools`、`/help`，以及维护共享 `SupervisorService` 绑定（`flags=0`）、按需拉起/复用 `DevToolsRole` 并同步派发接入请求；不承载 gRPC 与后台会话 |
| DevToolsRole（`:workerN`） | 受 `SupervisorService` `BIND_IMPORTANT` 保活的按需顶层 Worker；建立唯一认证 gRPC 流并通过公开 AIDL 执行命令与 stdio 转发 |
| Supervisor 管理层 | Worker 进程树：命名的顶层 Worker、级联停止、死亡记录与退出码；不解释 CLI、port/token、gRPC 消息或容器语义 |

Provider、Role、会话、命令适配和 stdio 都属于 `devtools/android`，不依赖 App 业务类、资源或示例配置。`DevToolsProvider` 位于独立 `:devtools` 进程，`/host/devtools` 与 `/help` 不会唤起 `:supervisor` 或主进程；`DevToolsRole` 经 `@AutoService(RoleFactory::class)` 自动接入通用 Worker 框架，只使用 `ISupervisor`、`ISentry` 与 `IExecSession`，不访问 Service、WorkerTree、Room 或 Supervisor 的私有作用域，不加载 Go/Rust 与 WebView；普通程序走已有 rootfs 与 exec 路径。

## 一次命令

```mermaid
flowchart LR
    D["选择并固定 adb 设备"] --> C["content read /attach<br/>冷启动遇 need_supervisor 则拉起 FGS 重试"]
    C --> W["DevToolsProvider 派发至<br/>DevToolsRole（:workerN）"]
    W --> G["认证 gRPC → SupervisorConnected"]
    G --> Start["Start / stdio / Exit"]
```

启动协商、绑定与重绑见[握手与重绑](runsc-control.md)；OCI 与 argv 走 Protobuf，不放进 shell 引导参数。

## 命令与路径

宿主 CLI 是 `devtools`，设备容器运行时是它的二级命令 `runsc`。公开命令是上游 runsc 的子集：`spec / do / run / create / start / exec / port-forward / kill / state / delete / pause / resume / checkpoint / restore / statefile / wait / ps / usage / events / read-control / write-control / update / read / debug / profile / metric-metadata / export-metrics / list / features / cpu-features / flags / help platforms / help syscalls`。Docker API 由 `devtools docker` 提供，不经下面的 gRPC 接入，见[容器引擎](../engine/overview.md#docker-api)。checkpoint 与 restore 的语义和限制见 [checkpoint 与 restore](../runtime/checkpoint.md)。就绪检查是接入内部逻辑，不提供 `runsc status`；Worker 列表经框架的 `ISupervisor.listWorkers()` 查询。

参数分三层，沿用 Go `flag` 兼容的终止与单/双横杠规则解析：`devtools` 自己的全局选项（只有 `--device`）、`runsc` 的全局选项、各子命令的选项。`devtools` 解析到第一个非选项参数就停止，把其余 argv 原样交给 `runsc`，因此 guest 程序自己的 `--device` 不受影响。`run`、`create` 与 `restore` 新建的容器 ID 与上游相同，只能由字母、数字和 `_+.-` 组成；带 `:` 的 ID 属于[容器引擎](../engine/overview.md)，其他命令可以用它查看引擎的容器。本项目增加 `--device` 选择 Android 设备：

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

| 参数或规则 | 行为 |
|---|---|
| `flags` / `--version` | 本机列出支持的全局选项，或报告 runsc 构建版本与 OCI 规范版本。源码工作树有改动时，构建版本带 `-dirty` |
| `spec --bundle <目录> --rootfs <Android 绝对路径> [--cwd <guest 目录>] [-- 程序 参数...]` | 只在 Mac 的现有 bundle 目录创建 `config.json`，不连接设备、不覆盖已有文件；bundle 默认当前目录，rootfs 必填，cwd 默认 `/`，程序默认 `sh` |
| `do --root <Android 绝对路径> [--cwd <guest 目录>] [--] <程序> [参数…]` | 用 `spec` 的默认配置前台执行，生成临时容器 ID，沿用 `run` 的 Supervisor 接口和退出后清理。rootfs 只读，`/tmp` 可写 |
| `devtools --device <序列号>` | 放在二级命令前（`devtools --device X runsc …`），只影响这次调用的 adb 连接，不进入 OCI 或 gRPC 业务消息；`devtools runsc --device` 是未知选项，会被拒绝 |
| 设备优先级 | 显式 `--device` 优先于 `ANDROID_SERIAL`；均未指定时由 adb 选择唯一设备，多设备歧义或不可用设备直接报错 |
| 设备固定 | 第一次 `get-serialno` 解析后固定实际序列号；reverse、attach、FGS 启动、重试和隧道清理全部使用同一设备 |
| `runsc --network sandbox\|none` | 放在 `runsc` 之后、子命令前，把 `dev.gvisor.flag.network` 写入 `run`、`create`、`restore`、`do` 与 `sandboxexec` 提交的 OCI annotations；配置里已有不同取值时报错。未指定时按配置，没有时为 `sandbox`，见[容器网络](../runtime/network.md#网络模式) |
| `run --bundle <目录>` | 子命令选项，放在容器 ID 前；默认当前 Mac 目录，读取其中的 `config.json` |
| `sandboxexec --rootfs <Android 目录> --options <Mac 文件> [--cwd <guest 目录>] -- <guest 程序> [参数…]` | 从上游 `SandboxOptions` 启动分离容器，成功后输出一行容器 ID |
| `create --bundle <目录> <ID>` | 读取同一 bundle 格式，创建容器但不执行 init；成功返回后 Sentry 作为命名的顶层 Worker 由 Supervisor 持有 |
| `port-forward [--stream <Mac Unix socket>] <ID> [本机端口:]guest端口` | 通过 [TCP 转发](#port-forward) 访问容器回环端口 |
| `start <ID>` | 启动已创建容器并返回 0；不等待 init，也不自动删除容器 |
| `run --detach` | 合并 create 和 start，启动成功返回 0；启动失败删除本次创建的容器 |
| `restore --detach` | 从镜像恢复成功即返回 0，保留容器；stdio 和生命周期与 `run --detach` 相同 |
| `kill --all` | 向容器内全部进程发送信号，默认 false；信号默认 TERM |
| `wait <ID>` | 等待 init 退出，stdout 输出 `{"id":"<ID>","exitStatus":N}`，CLI 成功退出码为 0；信号退出按 `128 + 信号编号` 表示 |
| `state <ID>` | 查询单个容器的 [JSON 状态](#state)；不存在或已删除的容器报错 |
| `list [--quiet] [--format text\|json]` | 列出 `ISupervisor.listWorkers()` 中命名的顶层 Sentry，状态逐个取自 `ISentry.state()`，Sentry 已退出的取记录中的退出码。默认每行输出 ID、数字状态和退出码；`--quiet` 优先于 `--format`，只输出 ID，每行一个，无容器时不输出。JSON 输出数组，元素为 `id`、`status`（`creating`、`created`、`running`、`paused` 或 `stopped`）、`exitCode`（仅在 `stopped` 时表示最终退出码）；无容器时为 `[]`。这是 Rosetta 的容器摘要，不包含 OCI `state` 的宿主 PID、bundle 或 annotations |
| `ps [--format table\|json] <ID>` | 查询运行或暂停容器的 guest 进程，按 PID 排序；默认 table，json 按上游语义只输出 PID 数组 |
| `usage [--full] <ID>` | 输出[容器内存用量](../runtime/memory.md#容器内存用量)的 JSON，字段名与上游一致。上游的 `--fd` 选项不适用于此接入 |
| `events [--stats] [--interval <秒>] <ID>` | 立即输出一行统计 JSON，默认每 5 秒继续采样。`--stats` 只采一次 |
| `read-control <ID> <控制器> <路径> <文件>` | 读取 [guest cgroup 控制文件](../runtime/kernel-capabilities.md#cgroup-控制)，将去掉首尾空白的结果输出到 stdout |
| `write-control <ID> <控制器> <路径> <文件> <值>` | 将值写入同一类 guest cgroup 控制文件，成功时静默返回 |
| `update --pids-limit <上限> <ID>` | 调用 `ISentry.updatePidsLimit(limit)`，更新 [guest cgroup v2 子组的任务数上限](../runtime/kernel-capabilities.md#cgroup-控制) |
| `read [--offset <偏移>] [--size <字节数>] <ID> <guest 绝对路径>` | 调用 `ISentry.readFile()`，把运行或暂停容器中的文件原始字节写到 stdout。偏移从 0 开始，长度 0 表示读到 EOF |
| `debug [--log-level warning\|info\|debug] [--stacks] [--ps] <ID>` | 至少指定一项。调整 Sentry 日志级别，或将 Go goroutine 栈与 guest 进程表写到 stdout。日志级别也可用 0、1、2 |
| `profile <cpu\|heap\|goroutine\|block\|mutex\|trace> [选项] <ID>` | 调用 `ISentry.profile()`，采集目标容器 Sentry 的 Go 运行时数据 |
| `trace <create\|delete\|list\|metadata\|stream> [选项] <ID>` | 管理目标 Sentry 的 [gVisor 事件会话](#trace)，不是 Go 运行时的 `profile trace` |
| `metric-metadata <ID>` | 调用 `ISentry.metricMetadata()`，输出目标 Sentry 注册的 gVisor 指标定义，格式为文本 Protobuf |
| `export-metrics [--exporter-prefix <前缀>] [--sandbox-metrics-filter <表达式>] <ID>` | 调用 `ISentry.exportMetrics()`，按 Prometheus 文本格式输出目标 Sentry 的当前指标 |
| `metric-server [--listen <Mac 回环地址:端口>] [--exporter-prefix <前缀>]` | 在 Mac 上提供 Prometheus 的 `GET /metrics`，聚合一台 Android 设备上运行或暂停的容器 |
| `features` | 输出 Provider 的 OCI 能力常量（JSON）。报告 OCI 版本范围、识别的挂载选项和启动时建立的 Linux 命名空间，查询无需创建容器 |
| `cpu-features [--bitmask] <ID>` | 调用 `ISentry.cpuFeatures()`，输出目标 Sentry 看到的 Android 宿主 CPU 特征名称或十六进制位图 |
| `help platforms` | 每行输出一个 Android 运行时支持的 Sentry 平台，取自 Provider 的常量。当前仅有 `systrap`，查询无需创建容器 |
| `help syscalls [--format table\|csv\|json] [--os <系统>] [--arch <架构>] [--filename <Mac 文件>] <ID>` | 调用 `ISentry.syscallCompatibility()`，以表格、CSV 或 JSON 显示目标 Sentry 实际使用的 gVisor syscall 表，可按系统和架构筛选 |
| `checkpoint --image-path <目录>` / `restore --image-path <目录>` | 必填的子命令选项，目录是 Android 路径，CLI 不解释也不改写；`checkpoint --leave-running` 保存后保持原运行/暂停状态；`restore --bundle` 与 run 相同 |
| `statefile [--list \| --get <键>] [--key <密钥>] <Mac 镜像文件>` | 本机读取 checkpoint 镜像头，参见[检查镜像](../runtime/checkpoint.md#检查镜像) |
| 参数写法 | `devtools --device SERIAL` / `devtools --device=SERIAL` 等价，Go 风格的 `-device` 也可用；`runsc` 的布尔选项可写 `--all=false` |
| `exec [--cwd <guest 目录>] [--env <名称=值>]… <ID> [--] <命令>` | 在容器内启动新进程，可覆盖工作目录和环境变量。ID 后的程序参数原样传递，包括程序自己的 `--device`、`--help` 和空参数 |
| 帮助 | `--help` / `-h`、`help [命令]`、`<命令> --help` 在本机输出用法并退出 0。`help platforms` 与 `help syscalls` 沿用上游拼写查询设备 |
| 参数错误 | 未知选项、错误位置、缺值或多余参数在本机报错并退出 2；运行或连接错误退出 1，guest 退出码沿原路径返回 |

本项目只接受实际支持的选项。上游的 `--platform`、`--root`、`--debug` 等没有对应的本地实现时会明确拒绝，`--network=host` 同样报错，不以忽略选项模拟支持；也不提供全局 `--bundle` 或 `-b` 别名。

bundle 的 `config.json` 由 Mac 读取；OCI 中 rootfs、bind 源和 guest 路径仍按原契约解释，宿主文件路径指向 Android，CLI 不猜测或自动改写成本机路径。信号名和数值采用 **Linux ABI**，不使用 Darwin 的信号编号。CLI、runner 与被测产物同次发布，没有设备版 CLI。

### state

`create`、`run`、`restore` 把读取 `config.json` 时使用的 Mac bundle 绝对路径放进 Sentry 的出生参数 `bundlePath`，随 Worker 记录保存在 Supervisor。`state` 用 `ISupervisor.find` 取得记录与出生参数，Sentry 活着时再调用 `ISentry.state()`；不要求 bundle 仍存在，也不读取 Mac 或 Android 上的配置文件。

| JSON 字段 | 来源与含义 |
|---|---|
| `ociVersion` | `features` 报告的最高支持 OCI 版本，不照抄输入配置的版本 |
| `id`、`status` | 容器 ID 即 Worker 名字；状态取自 `ISentry.state()`，Sentry 已退出时为 `stopped`；暂停时保留 OCI `running`，另输出 `paused: true` |
| `bundle` | 创建或恢复本容器时记录的 bundle 路径，不是 Android 上的 rootfs 路径 |
| `pid` | 对标 gVisor sandbox PID：Android Sentry 进程的 PID，不是 guest PID 或 Mac PID；Sentry 进程活着时才有此字段 |
| `annotations` | 创建或恢复时提交的 OCI 配置中的 annotations；无内容时省略 |
| `exitCode` | Rosetta 扩展，`stopped` 时为最终退出码；Sentry 退出后取自 Supervisor 的记录 |

`do` 和 `sandboxexec` 不使用 bundle；直接经 `ISupervisor.spawn` 创建的 Sentry 也可以不带 bundle。这些容器的 `state` 只输出 `id`、`status` 和 `exitCode`；状态名与 `list --format=json` 相同，包括 `paused`。

### spec

`spec` 用 OCI 类型生成起始配置：UID/GID 为 0、terminal 为 false、rootfs 只读，挂载 `/proc`、`/dev`、`/dev/pts` 与可写的 `/tmp`。PATH 包含标准 bin/sbin 目录，其他配置可直接编辑 JSON。rootfs 和程序由调用方事先提供，见 [rootfs](../runtime/rootfs.md)；Android 路径不会在 Mac 上查询或改写。参数错误退出 2，文件创建或写入错误退出 1，成功静默退出 0。

### sandboxexec

Mac 从 `--options` 读取上游 `SandboxOptions`（textproto 或二进制 Protobuf），生成 OCI 配置并沿用 `run --detach`。必须显式传入 Android 上的只读 rootfs 和 guest 程序绝对路径。`host_mount` 的源是 Android 绝对路径，默认只读；显式设置 `options.passthrough` 才允许写回。`sandbox_tmpfs_mount` 创建独立的临时文件系统。环境默认不从 Mac 继承；`value`、`FORWARD`、`UNSET` 按配置顺序应用，`FORWARD` 仅查找指定的 Mac 环境变量。

成功只输出容器 ID，不返回 Linux sandbox PID 或控制 socket。调用方通过 `exec`、`wait` 和 `delete` 管理容器。stdio 遵守分离模式。给出 `networking_options` 时与上游一致：`enable_external_networking` 选择 `sandbox` 或 `none` 网络，`port_mappings` 发布在 Android 的 `127.0.0.1` 上且要求开启外部网络，见[容器网络](../runtime/network.md#发布端口)；域名规则、`stdout_file`、`stderr_file`、`debug_options` 和 `start_timeout_ms` 会被拒绝。

### 分离模式

`start`、`run --detach` 与 `restore --detach` 的 stdin 立即 EOF，stdout/stderr 丢弃，不建立后台 Mac 转发进程。这些命令不向 Sentry 交付 stdio，由 Sentry 自建管道：stdin 写端立即关闭，输出读端由 Sentry 进程内的 goroutine 读出丢弃，生命周期与容器相同，Supervisor 更替不影响。前台的 CLI 转发同样交付管道，所以 checkpoint/restore 切换模式时宿主 FD 类型不变。需要日志时由 guest 程序按普通文件路径重定向。与本机上游 runsc 可继承宿主 FD 的分离模式不同，这些命令不保留 Mac stdio；不提供 TTY/console-socket，terminal 配置产生的宿主错误原样返回。

分离容器运行期间可以由后续 CLI 执行 `exec/ps/pause/resume/kill/wait`。init 退出后保留 stopped 状态和退出码供 `state/wait` 查询，直到显式 `delete`。`start` 失败保留原有容器记录，重复 create/start 报错且不删除原容器。CLI 断开不能撤销已经完成的 create/start；未收到成功回执时应查询 `state/list`，不重放已发送的业务请求。

### exec

`exec` 从容器创建时的 OCI `process` 继承环境变量、工作目录、UID/GID、附加组、capabilities 和 umask，不读取 init 后来修改的环境或工作目录。`--cwd` 指定 guest 内的绝对路径；可重复指定 `--env 名称=值`，同名时最后一个值覆盖容器默认值，`名称=` 表示设置为空。覆盖只影响本次 exec，不修改 init 或保存的配置。程序名不含 `/` 时，按本次 exec 的 guest `PATH` 查找，不额外插入 PATH；未设置 HOME 时沿用 gVisor 的 exec 用户 HOME 补全。`--user` 等身份覆盖选项不支持。

### port-forward

`devtools runsc port-forward <ID> 8080:80` 在 Mac 的 `127.0.0.1:8080` 监听，将每条 TCP 连接转发到该容器初始网络命名空间的 `127.0.0.1:80`。省略本机端口时使用相同的端口号，本机端口为 0 时由系统分配并打印监听地址。`devtools runsc port-forward --stream /tmp/client.sock <ID> 80` 连接 Mac 上已有的 Unix socket，转发单条连接。

Mac 在启动时固定 adb 设备。每条连接各用一个 gRPC 会话，数据和半关闭按原顺序传递。一端关闭写方向后，对端仍可发送数据。双方完成传输、连接出错或 CLI 结束时释放本次会话，容器 init 退出时关闭监听和活动连接。运行或暂停中的容器均可建立连接，暂停中的 guest 程序在恢复后继续处理数据。

UI 对容器的 `ISentry` 调用 `connect("tcp", "127.0.0.1:<端口>")`，直接读写返回的 socket FD。连接拒绝或 5 秒内未完成连接时，调用返回错误。checkpoint 会结束已有连接，容器继续运行时，Mac 监听端可接收新连接。连接边界见 [Binder](binder.md#容器连接) 和 [checkpoint](../runtime/checkpoint.md)。

### wait 与进程死亡

`wait` 复用容器退出通知，不创建或持有目标容器。已退出且管理记录仍存在的容器立即返回已保存的退出码；并发等待者各自获得结果。取消只解除本次订阅，容器继续运行。前台 `run` / `restore` 正常结束会自动删除容器，它们的独立 `wait` 要在记录删除前接入；不存在或已删除的 ID 报错。`wait --pid`、`--rootpid`、`--checkpoint` 等上游选项没有实现，会明确拒绝。

Sentry 进程在报告退出码之前意外死亡时，Supervisor 在它的死亡记录里写入 137，`wait` 返回它。`DevToolsRole` 的 `retainSelf` 为 `false`，Supervisor 进程死亡会让 AMS 立即销毁 `DevToolsRole` 并中断全部活跃 gRPC 流：前台 `run` 与 `wait`、`state`、`list` 等管理命令因连接断开或 `ISupervisor` 失效报错退出；业务 Start 已发送，不重连重放等待操作。`retainSelf` 为 `true` 的容器 Sentry 保持存活，Supervisor 重启认养后可继续查询或删除。

### ps

表格列为 `UID PID PPID PGID C TTY STIME TIME CMD`，含义与 gVisor `control.Processes` 相同；PID、父 PID 和进程组 ID 都属于 guest PID namespace，不是 Android Worker PID。查询不暂停容器，得到的是枚举时的进程快照；已创建但未运行、已退出或不存在的容器报错。

### 文件读取与调试

`read` 在 guest init 的挂载命名空间内按路径打开一次文件，遇到符号链接仍从该命名空间解析。特殊文件按非阻塞方式打开和读取。容器关闭或 checkpoint 会中止仍在进行的读取，避免文件传输拖住内核释放或保存。

`debug --log-level` 调用 `ISentry.setLogLevel()`，改变当前 Sentry 进程的日志级别。Go 日志继续写入 Android 的 `Sentry` 标签。`--stacks` 通过 `ISentry.dumpStacks()` 获取 Go goroutine 栈，`--ps` 复用 `ISentry.processes()`。文件和栈都经 [SharedByteStream](shared-byte-stream.md) 交付。

### profile

`profile` 在目标容器 Sentry 中采集 Go 运行时数据，运行与暂停状态均可查询。`cpu`、`block`、`mutex` 和 `trace` 的 `--duration` 默认 30 秒，`heap --delay` 默认立即采集，`goroutine` 立即输出栈。`cpu`、`heap`、`block` 和 `mutex` 输出供 `go tool pprof` 读取的数据；`trace` 输出供 `go tool trace` 读取的数据，包含 Sentry 的 guest 任务跟踪。采集范围是 Sentry 进程中的 Go 运行时，executor 侧执行时间由执行端工具测量。

默认写 stdout；`--output` 指定 Mac 上的文件。UI 调用 `ISentry.profile()` 时传入 `Envelope<ProfileRequest>`，并读取返回的 [SharedByteStream](shared-byte-stream.md)。关闭流或断开 CLI 会结束采集。同一 Sentry 中，同种定时采集一次只能进行一项。

### 指标

`metric-metadata` 和 `export-metrics` 查询运行或暂停容器的 Sentry，输出经 [SharedByteStream](shared-byte-stream.md) 返回。导出格式的指标名前缀默认为 `runsc_`，过滤表达式匹配加前缀前的 Prometheus 指标名。`sandbox` 标签是容器 ID，累计计数器从 Sentry 进程启动时开始记账。

`devtools --device SERIAL runsc metric-server` 默认在宿主回环 `127.0.0.1:8080` 监听；`--listen 127.0.0.1:0` 由系统选端口，实际指标 URL 写到 stdout。服务仅接受回环 IP，在前台运行，退出时结束抓取并关闭监听。每次请求重新枚举容器，并合并同名指标的样本。`?runsc-sandbox-metrics-filter=<正则>` 与单容器导出使用相同的匹配口径。设备查询失败、抓取超时或已有抓取进行时返回 HTTP 503，不返回部分结果。不使用 Linux 状态目录，也不提供上游的宿主指标或 profiling 端点。

### trace

`trace metadata <ID>` 从 Android Sentry 列出可用事件点、字段及 sink。`trace create --config <Mac JSON> [--force] <ID>` 创建会话；`trace list <ID>` 列出会话和各 sink 的 `dropped` 计数；`trace delete --name Default <ID>` 结束会话。管理命令针对运行或暂停的容器，会话随原 Sentry 存活，不写数据库或 checkpoint。

配置采用上游会话字段，例如 `{"name":"Default","points":[{"name":"sentry/execve"}],"sinks":[{"name":"remote"}]}`。每个容器支持一个 `Default` 会话与一个 sink：`null` 不交付事件，`remote` 由 Sentry 提供套接字，不接受配置中的 `endpoint`。`remote` 可选的 `retries`、`backoff` 与 `backoff_max` 仍由 gVisor 解释。

`trace stream <ID>` 独占读取 `remote` 事件，stdout 中每条记录为 **4 字节小端长度 + 上游完整数据包**（原 `wire.Header` 与事件 Protobuf）。长度不计自身。关闭读者不删除会话；后续读者可取套接字里尚未转发的事件，不重放已经读走的数据。删除或替换会话后，原读者读完待发事件便收到 EOF；容器退出结束会话和流。

Sentry 通过 `SharedByteStream` 转发。读者太慢时只有转发协程等槽位；塞满的非阻塞 Unix 数据包套接字由 gVisor `remote` sink 按原有重试、丢弃和计数规则处理。默认不重试；显式开启重试会让触发事件的任务短暂退避。`trace procfs` 和上游直接连接外部 Unix socket 的模式不在此接口中。

### CPU 特征与 syscall 表

`cpu-features` 和 `help syscalls` 可查询已创建、运行或暂停的容器。前者读取 gVisor 在 Android 宿主检测到的 CPU 特征，后者读取 Sentry 为执行架构注册的 syscall 表。表中的支持级别和说明来自 gVisor 的表项。当前表覆盖 `linux/arm64`，x64 程序经用户态兼容层使用这套内核 ABI。

### events

每次采样通过 `ISentry.stats().payload()` 取得 `ContainerStats`。CLI 沿用上游 `type: "stats"` 的 JSON 数据路径。

| 字段 | 口径 |
|---|---|
| `data.cpu.usage.total` | Sentry 记账的 guest CPU 累计纳秒 |
| `data.memory.usage.usage` | 与默认 [usage](../runtime/memory.md#容器内存用量) 相同的字节数 |
| `data.pids.current` | guest 当前任务数，包含线程 |
| `data.network_interfaces` | 初始 guest 网络命名空间各网卡的名称、收发包数和字节数 |

运行或暂停时可采样，采样间隔须为正整数秒。持续查询期间容器退出时，下一次采样报错并结束。CLI 断开即停止采样，容器继续由原调用方管理。

## 模块边界

| 模块 | 职责 |
|---|---|
| `devtools/android` 接入层 | `DevToolsProvider`（`:devtools` 进程）+ `SupervisorConnector` + `DevToolsRole`（`:workerN` 进程、`IDevTools.aidl`）+ 会话/命令/stdio 类型与 grpc-okhttp 依赖；只经公开 AIDL 使用 `framework/worker/runtime` 与 `runtime/core/android` |
| `framework/worker/runtime` / `runtime/core/android` 管理层 | `ISupervisor` 与 `ISentry`；Supervisor 不解释 CLI 引导参数，不感知 `devtools` 角色 |
| `contracts/proto` 生成代码 | 统一定义 `AttachResult`（含 `accepted`/`need_supervisor`/`error`）、`RunscEdge.Attach` RPC、`SupervisorConnected`、业务命令和 stdio（Java 包 `com.github.rosetta.devtools`） |
| `devtools/`（宿主 CLI · QuickJS + TypeScript Fat APE） | 设备运行时命令、启动请求的宿主动作、业务 Start 提交界限与专用隧道所有权 |
| 既有测试工具 | upstream runner、a64bench 调用本机 CLI，OCI 文件留本机；普通测试 ELF 与 rootfs 交付到设备 |

测试入口见[宿主 runsc 集成测试](../testing/overview.md#宿主-runsc-集成测试)，结果见[验收结果](../results/acceptance.md)。
