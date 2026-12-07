# runsc 启动握手、流协议与取消契约

[文档目录](../../README.md) · [DevTools CLI 概览](overview.md) · [Binder 协议](../ipc/binder.md) · [术语表](../../guide/glossary.md)

**先由极薄 `:devtools` 进程中的 `DevToolsProvider` 完成 Supervisor 绑定与 `DevToolsRole` 派发，再由 `:workerN` 内的 `DevToolsRole` 建立唯一一条认证 gRPC 流。** 冷启动时 `content read` 同步返回 `AttachResult.need_supervisor`，由宿主机 CLI 执行 `adb shell am start-foreground-service` 后退避重试；暖路径只需一次 `content read` 与一条 gRPC 流。前台命令的 stdio 由宿主机持有，gRPC 保持二进制字节，`Exit` 消息决定 CLI 退出码。

---

## 启动握手与 `content` 入口

```mermaid
sequenceDiagram
    participant C as 宿主 devtools runsc · gRPC server
    participant P as DevToolsProvider (:devtools)
    participant A as Android AMS
    participant S as SupervisorService (:supervisor)
    participant D as DevToolsRole (:workerN)
    C->>P: content read /attach/<port>/<token>
    alt 已持有或短探测取得有效 ISupervisor
        P->>S: find / spawn("devtools:worker")
        P->>D: IDevTools.attach(port, token, ISupervisor)
        P-->>C: AttachResult{accepted}
    else Supervisor 尚未连接
        P-->>C: AttachResult{need_supervisor}
        C->>A: adb shell am start-foreground-service
        A->>S: 启动并交付 onServiceConnected(ISupervisor)
        C->>P: 退避重试 content read /attach/<port>/<token>
        P->>S: find / spawn("devtools:worker")
        P->>D: IDevTools.attach(port, token, ISupervisor)
        P-->>C: AttachResult{accepted}
    end
    D->>C: Attach，metadata 认证
    D->>C: SupervisorConnected
    C->>D: Start，随后 stdin / EOF
    D->>S: 原公开 AIDL，内部仍等待 readyGate
    D-->>C: stdout / stderr / Exit
```

| 项目 | 契约 |
|---|---|
| Provider | `devtools/android` 的 `DevToolsProvider`，独立运行在极薄 `:devtools` 进程；不依赖 Hilt、不建立 gRPC、返回 `AttachResult` 后进程内零后台任务，允许 Android 冻结或回收 |
| Role | `devtools/android` 的 `DevToolsRole`（`RoleKey("devtools")`、顶层命名 `devtools:worker`、`retainSelf=false`、`persistentArguments=null`），按需运行于 `:workerN` 并受 `SupervisorService` `BIND_IMPORTANT` 保活，免受 Cached App Freezer 冻结 |
| authority | `${applicationId}.devtools`；既定 CLI 使用 `com.github.rosetta.app.devtools` |
| FGS | `SupervisorService` 是唯一 FGS；冷启动时 Provider 返回 `need_supervisor`，由宿主机执行既定 shell `am` 命令 |
| 绑定 | Application Context、`flags=0`；整个 `:devtools` 进程共用一条逻辑 `ServiceConnection`，不使用 `BIND_AUTO_CREATE` |
| 初始化等待 | `ISupervisor` 等现有方法内部等待 `readyGate`；`SupervisorConnected` 确认 `DevToolsRole` 已持有效 `ISupervisor` 且流就绪 |
| 权限 | Provider 导出并声明 `DUMP`；同步入口先捕获并核对实际 Binder UID 再进入协程；`IDevTools.attach` 通过 `Role.asyncBinder` 在 Binder 线程同步核对同应用 UID |

接入路径为 `/attach/<端口>/<令牌>`，`mode` 必须为 `r`。`openFile` 将序列化后的 `AttachResult` 写进新管道并返回读端，宿主机通过 `adb shell -T content read --uri 'content://com.github.rosetta.app.devtools/attach/<端口>/<令牌>'` 顺序读到 EOF 后反序列化。路径必须为规范形式（拒绝 `/attach//1/t`、尾斜杠、query 与 fragment）；Provider 的 `/host/devtools` 与 `/help` 路由见[宿主工具资产](../kernel/assets-and-rootfs.md#宿主工具资产assetshostdevtools)。

| 方向 | 项目 | 类型 | 含义 |
|---|---|---|---|
| 路径段 | `port` | 十进制整数（1～65535） | Android 端专用 `adb reverse` 端口 |
| 路径段 | `token` | 非空随机认证令牌 | 本次 CLI 的 gRPC 认证令牌（错误信息不输出令牌） |
| 回执 oneof | `accepted` | `AttachAccepted` | `DevToolsRole` 已接手并启动 gRPC 会话 |
| 回执 oneof | `need_supervisor` | `AttachNeedSupervisor` | `SupervisorService` 尚未就绪，需宿主机执行 `am start-foreground-service` 后退避重试 |
| 回执 oneof | `error` | `string` | 完整 Java 异常文本，含消息与堆栈 |

`content` 命令在 Provider 抛异常时仍退出 0，成功与否只看 stdout 是否为合法 `AttachResult`（oneof 未设置、空回执或无法解析一律失败）。仅在收到 `need_supervisor` 或业务提交前发生传输层断连时重试 `attach`；非法参数、非法回执和 `error` 直接失败。

### `SupervisorConnector` 绑定与重绑

绑定逻辑归 `:devtools` 的 `SupervisorConnector`，在主线程串行处理 SDK 绑定与回调、协程内等待，整个 `:devtools` 进程共享唯一 `ServiceConnection` 与等待结果（单 CLI 取消不影响其他会话），不复用带 `IWorker` 出生/停止语义的 `ServiceBinding`。

| 事件 | 处理 |
|---|---|
| 已连接且 Binder 有效 | 复用原引用，0 ms 返回，不重绑 |
| 尚未收到回调的有效绑定 | 首次探测等待 250 ms，超时保持原绑定登记并返回 `need_supervisor`；宿主机拉起 FGS 后的重试在同一绑定上等待最多 5 s 直到 `onServiceConnected` |
| Binder 失效早于系统回调 | 检测到 `isBinderAlive == false` 时主动解绑并返回 `need_supervisor` |
| `bindService` 返回 false | 释放连接记录并返回 `need_supervisor`，待宿主机启动 FGS 后以新连接重试 |
| `onServiceDisconnected` | 清除 endpoint 并标记断连；250 ms 短探测窗口等待系统重交付，超时未重交付（例如 `START_STICKY` 重建后 `flags=0` 不再自动重连）时解除旧绑定并立即重绑 |
| `onBindingDied` | 解除原绑定，下次接入建立新绑定 |
| `onNullBinding` / `SecurityException` | 释放已登记绑定，经 `AttachResult.error` 立即返回错误，不无限重试 |
| 旧绑定的迟到回调 | 按 `ServiceConnection` 对象身份校验，旧回调不替换新引用 |
| `DevToolsRole` 死亡或缓存失效 | 捕获 `DeadObjectException` 清缓存；`find("devtools:worker")` 遇 `DEAD` 记录时先 `stopWorker` 再 `spawn` 重建并重试一次 |
| Provider 关闭 | 取消进程作用域并解除绑定；已派发至 `:workerN` 的会话继续独立运行 |

以上规则严格遵循 Android [`ServiceConnection`](https://developer.android.com/reference/android/content/ServiceConnection) 与 [`Context.bindService`](https://developer.android.com/reference/android/content/Context#bindService(android.content.Intent,%20android.content.ServiceConnection,%20int)) 契约。

---

## gRPC 双向流与业务帧

唯一 schema 为 `contracts/proto/rosetta/runsc/runsc.proto`。服务为 `RunscEdge.Attach(stream UpFrame) returns (stream DownFrame)`（运行于 h2c）：Android 侧 `DevToolsRole`（`:workerN`）是 gRPC client，宿主机 CLI 是 server，经 `adb reverse` 连接宿主机回环。认证 metadata 为 `x-rosetta-token`。

启动控制只保留单条就绪帧 `SupervisorConnected`（Android → 宿主机，无字段）：宿主机只有在 `content` 返回 `accepted`、gRPC 认证通过并收到 `SupervisorConnected` 后，才提交唯一业务 `Start`。业务 `Start` 后不再接受启动控制消息；空帧、重复/提前 `Start`、乱序及未知值报错。

| 消息 | 字段 | 类型 | 含义 |
|---|---|---|---|
| `DownFrame` | `start` | `Start`（oneof） | 首个业务帧；唯一命令分派来源及完整结构化参数 |
| `DownFrame` | `stdin` | `bytes`（oneof） | 原始输入分块 |
| `DownFrame` | `stdin_eof` | `bool`（oneof） | 必须为 `true`；关闭输入，继续接收输出 |
| `UpFrame` | `supervisor_connected` | `SupervisorConnected`（oneof） | `DevToolsRole` 已持有效 `ISupervisor` 且认证流就绪 |
| `UpFrame` | `stdout` / `stderr` | `bytes`（oneof） | 各自的原始输出分块 |
| `UpFrame` | `stdout_eof` | `bool`（oneof） | TCP 转发中必须为 `true`；宿主机关闭连接写端，继续发送客户端输入 |
| `UpFrame` | `error` | `EdgeError`（oneof） | 可读错误消息，随后必须非零退出 |
| `UpFrame` | `exit` | `Exit`（oneof） | `code: int32`；有界排空后发送一次 |

### `Start` 参数映射

| CLI 命令 | `Start` oneof 字段 | 参数与类型 |
|---|---|---|
| `run`、`do`、`sandboxexec` | `run`（`Run`） | `container: ContainerConfig`、`detach: bool`（`do`/`sandboxexec` 由宿主机生成 ID 和 OCI 配置，不传 `bundle_path`） |
| `create` | `create`（`ContainerConfig`） | `container_id`、`spec_json`、可选宿主机绝对路径 `bundle_path` |
| `start` | `start_container`（`ContainerRef`） | `container_id` |
| `exec` | `exec`（`Exec`） | `container_id` 与共用 `ExecRequest`（CLI 填 `overrides`：`argv`/`cwd`/`env`，保留空格与空参数） |
| `trace` | `trace`（`Trace`） | `container_id` 与单个操作（创建使用 `TraceCreateRequest`） |
| `port-forward` | `port_forward`（`PortForward`） | `container_id` 与 guest TCP `port`（本机监听地址与 `--stream` 路径留在宿主机） |
| `kill` | `kill`（`Kill`） | `container_id`、`signal: int32`（Linux 编号）、`all: bool` |
| `checkpoint` | `checkpoint`（`Checkpoint`） | `container_id`、`image_path`（Android 目录）、`leave_running: bool` |
| `restore` | `restore`（`Restore`） | `container`、`detach`、`image_path`（Android 目录） |
| `state` / `delete` / `pause` / `resume` / `wait` | 各自同名字段（`ContainerRef`） | `container_id` |
| `ps` | `ps`（`Ps`） | `container_id`、`format: TABLE \| JSON`（未指定或未知报错） |
| `usage` | `memory_usage`（`MemoryUsageRequest`） | `container_id`、`full: bool` |
| `read-control` / `write-control` | `read_control` / `write_control` | `CgroupControlRef`（`container_id`/`controller`/`path`/`name`）及可选 `value` |
| `update` | `update_pids_limit`（`UpdatePidsLimit`） | `container_id`、`limit: int64`（正数） |
| `read` | `read_file`（`ReadFile`） | `container_id`、`path`、`offset`、`size`（非负 `int64`） |
| `debug` | `debug`（`Debug`） | `container_id`、`stacks`/`ps: bool`、可选 `log_level: int32` |
| `profile` | `profile`（`Profile`） | `container_id` 与 `ProfileRequest`（`--output` 由宿主机处理） |
| `metric-metadata` / `export-metrics` | `metric_metadata` / `export_metrics` | `container_id` 及可选 `prefix`/`filter` |
| `cpu-features` / `help syscalls` | `cpu_features` / `syscalls` | `container_id`、`bitmask` 或 `os`/`arch`/`format`（`--filename` 由宿主机处理） |
| `events` | `events`（`Events`） | `container_id`、`stats: bool`、`interval_seconds: int32`（正数） |
| `list` | `list_containers`（`ListContainers`） | `format: TEXT \| JSON \| IDS`（未指定或未知报错） |
| `features` / `help platforms` | `features` / `list_platforms` | 无字段 |

---

## 作用域、FD 所有权与故障语义

```mermaid
flowchart TB
    P["DevToolsProvider（:devtools 进程）"] --> B["共享 Supervisor 绑定与派发"]
    W["DevToolsRole（:workerN · WorkerService.lifecycleScope）"] --> S["每 CLI 一个会话子 Job（SupervisorJob）"]
    S --> G["认证 gRPC 流"]
    S --> C["命令与本次资源"]
    S --> IO["stdin / stdout / stderr 子任务"]
    S --> End["完成 / 取消 / 断连 / Binder 失效"]
    End --> Close["关闭 FD / 结束流 / 释放本次资源"]
```

多个 CLI 共用 `:devtools` 唯一 `ISupervisor` 绑定与 `:workerN` 唯一 `DevToolsRole` 实例；`DevToolsRole` 按 `(port, token)` 幂等去重，并在独立 `SupervisorJob` 子作用域并发执行各会话，单会话故障不影响其他 CLI。`ISupervisor` 经 Binder 传给 `:workerN` 后内核直接维护 `:workerN → :supervisor` 引用，`:devtools` 随后被 Cached App Freezer 冻结或 LMK 回收均不影响正在运行的会话。

| 资源 | 所有者与交接 |
|---|---|
| stdin 写端、stdout/stderr 读端 | 会话持有；EOF、取消或完成时关闭一次 |
| 交给 `start`/`restore`/`exec` 的 PFD | AIDL 调用层持有到调用返回，`finally` 关闭本层引用；接收方保留自己取得的引用 |
| gRPC channel / 有界队列 | 当前会话；结束即关闭，不建立心跳或额外查询 RPC |
| 前台 `run`/`restore` 创建的容器 | 创建后立即登记在当前任务；正常完成或断连清理时删除本次容器 |
| `create`/`start`/`run --detach`/`restore --detach` 的容器 | 创建或分离启动成功后由 Supervisor 保留，不随 CLI 结束删除；分离 `run`/`restore` 失败时删除容器 |
| 分离启动/恢复的 stdio | 命令层不建 FD，以三路 `null` 调用 `start`/`restore`，由 Sentry 自建管道 |
| `exec` 会话 / `wait` 订阅 | `exec` 取消时只终止未完成 exec，不删除容器；`wait` 取消只解除监听 |
| `read`/`debug --stacks`/`profile`/`metric-*` | 将 [`SharedByteStream`](../ipc/binder.md#共享内存字节流sharedbytestream) 转为 stdout 帧；CLI 取消时关闭流 |
| `port-forward` socket | 会话持有双向 FD；`stdin_eof` 关闭 Android 写端，`stdout_eof` 关闭宿主机写端，结束时关闭 FD |

### 期限、背压与故障处理

- **总引导期限**：`content` 引导、FGS 启动重试与 gRPC 建连共用 90 秒总期限（`BOOTSTRAP_DEADLINE_MS`），重试不重新计时。业务 `Start` 首次尝试发送前瞬时断线允许重新接入；首次尝试发送 `Start` 后拒绝替代流，不重放命令。
- **流量与取消**：前台 stdio 使用 16 KiB 分块、有界队列和挂起背压，经 `FileChannel` 在 `runInterruptible` 中读写以确保取消能及时中断。TCP 转发发完 `stdout_eof` 后通过 `DevToolsRole` 进程 `QueuedWork` `MessageQueue` 监听挂断事件。阻塞/I/O 类 Binder 调用统一走 `AsyncReply` 穿透取消，Mutex 只保护短时会话状态，不嵌套 `runBlocking`。
- **退出排空与退出码**：命令退出后，stdout/stderr 各最多排空 2 秒（防止后代持写端永久卡住），已入队输出先于 `Exit` 发送。CLI 仅在收到合法 `Exit` 时使用其中退出码；缺失 `Exit`、提前 EOF、协议错误或 ADB 断连均非零退出。
- **隧道清理**：每次 CLI 只建立并清理自己创建的 `adb reverse`，不使用 `remove-all`，不重启 ADB server。测试运行器超时先发 `SIGTERM` 让 CLI 清理流和隧道，有界收尾仍未退出才 `SIGKILL`（结果仍记为超时）。
