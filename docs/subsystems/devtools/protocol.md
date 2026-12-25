# DevTools 启动握手、流协议与取消契约

[文档目录](../../README.md) · [DevTools CLI 概览](overview.md) · [Binder 协议](../ipc/binder.md) · [术语表](../../guide/glossary.md)

> 对应代码：`devtools/python/cli/` · `devtools/kotlin/` · `contracts/proto/asl/devtools/`

**宿主机 `devtools`（`runsc` / `display`）通过 `content read /attach` 触发设备端 `DevToolsProvider`，再经 `adb reverse` 建立唯一一条认证 h2c gRPC 流（`DevToolsEdge.Attach`）。** 暖路径直接复用已有 `Supervisor` 绑定或 100 ms 短探测取得已运行的 `SupervisorService`，冷启动时通过 `StartSupervisor` 通知宿主机拉起前台服务；前台命令的 stdio 由宿主机持有，`Exit` 帧决定 CLI 退出码（进程归属见[概览](overview.md)）。

---

## 启动握手与 `content` 入口

```mermaid
sequenceDiagram
    participant C as 宿主 devtools · gRPC server
    participant P as DevToolsProvider (:supervisor)
    participant A as Android AMS
    participant S as SupervisorService (:supervisor)
    C->>P: content read /attach/{port}/{token}
    P-->>C: AttachResult{accepted}
    P->>C: Attach，metadata 认证
    alt Supervisor 尚未绑定
        P->>C: StartSupervisor
        C->>A: adb shell am start-foreground-service
        A->>S: 启动并交付 onServiceConnected(Supervisor)
        C-->>P: SupervisorStartResult{ok}
    end
    P->>C: SupervisorConnected
    C->>P: Start，随后 stdin / EOF
    P->>S: 公开 Binder RPC，内部等待 Supervisor 就绪门
    P-->>C: stdout / stderr / Exit
```

接入 URI 为 `content://com.github.asl.rosetta.devtools/attach/<port>/<token>`（authority `${applicationId}.devtools`），`/host/devtools` 与 `/help` 路由见[宿主工具资产](../kernel/assets-and-rootfs.md#宿主工具资产与-ui-字体)：

- **权限与路径校验**：打开模式必须为 `r`，Provider 声明 `DUMP` 权限并在同步入口校验 `Binder.getCallingUid() ∈ {App UID, SHELL_UID(2000), root(0)}`，拒绝非规范路径、尾斜杠、query 与 fragment。
- **回执交付**：`openFile` 将序列化的 `AttachResult` 写入新管道并返回读端，宿主机顺序读到 EOF 后反序列化。

| 方向 | 项目 | 类型 | 含义 |
| --- | --- | --- | --- |
| 路径段 | `port` | 十进制整数（1～65535） | Android 端专用 `adb reverse` 端口 |
| 路径段 | `token` | 非空随机认证令牌 | 本次 CLI 的 gRPC 认证令牌，错误信息不输出令牌 |
| 回执 oneof | `accepted` | `google.protobuf.Empty` | Provider 已登记并启动 gRPC 会话 |
| 回执 oneof | `error` | `string` | 完整 Java 异常文本，含消息与堆栈 |

`content` 命令在 Provider 抛异常时仍退出 0，成功与否只看 stdout 是否为合法 `AttachResult`。遇到非法参数、非法回执或 `error` 时直接失败，重试与总期限见[期限、背压与故障处理](#期限背压与故障处理)。

### `SupervisorConnector` 绑定与重绑

`DevToolsProvider` 通过 `SupervisorConnector` 使用 Application Context 和 `flags=0`（不用 `BIND_AUTO_CREATE`）维护全进程唯一的 `ServiceConnection`。SDK 绑定与回调在主线程串行处理，调用方在协程内等待（单 CLI 取消不影响其他会话），不复用带 `EmployeeControl` 语义的 `ServiceBinding`。

```mermaid
stateDiagram-v2
    [*] --> Unbound
    Unbound --> Probing: bindService(flags=0) 成功
    Unbound --> Unbound: bindService=false / 250ms 后重试
    Probing --> Connected: ≤100ms 收到 onServiceConnected
    Probing --> ColdStarting: 100ms 超时 → 发 StartSupervisor
    ColdStarting --> Connected: ≤5s 收到 onServiceConnected
    ColdStarting --> Unbound: 5s 超时 → 解绑重建
    Connected --> Connected: 后续接入且 isBinderAlive=true（0ms 复用）
    Connected --> Disconnected: onServiceDisconnected
    Disconnected --> ColdStarting: 下次接入未自动重交付 → 发 StartSupervisor（等 5s）
    Connected --> Unbound: onBindingDied / onNullBinding / isBinderAlive=false
    Disconnected --> Unbound: onBindingDied / 5s 超时
```

- **按连接身份防错乱**：迟到的旧 `ServiceConnection` 回调按对象身份校验丢弃，不覆盖新引用。
- **确定性失败**：`onNullBinding` 与 `SecurityException` 立即释放绑定并经 gRPC `EdgeError` + `Exit(1)` 返回错误，不无限重试；Provider 关闭时取消进程作用域并解绑。
- **契约遵循**：遵循 Android [`ServiceConnection`](https://developer.android.com/reference/android/content/ServiceConnection) 与 [`Context.bindService`](https://developer.android.com/reference/android/content/Context#bindService(android.content.Intent,%20android.content.ServiceConnection,%20int)) 契约；`Supervisor` 各方法内部等待 `CompletableDeferred<EmployeeTree>` 就绪门。

---

## gRPC 双向流与业务帧

唯一 schema 为 `contracts/proto/asl/devtools/edge.proto`（`package asl.devtools`）。服务 `DevToolsEdge.Attach(stream UpFrame) returns (stream DownFrame)` 运行在 h2c 上：Android 侧 `DevToolsProvider` 作为 client，宿主机 CLI 作为 server，经 `adb reverse` 连向宿主机回环并以 metadata `x-asl-token` 认证。

宿主机在收到 `content` 的 `accepted`、完成 gRPC 认证并收到 `SupervisorConnected` 后才提交唯一业务 `Start`；`Start` 之后不再接受启动控制帧，空帧、重复或提前 `Start`、乱序及未知值一律报错。

| 方向 | 帧（oneof） | 含义 |
| --- | --- | --- |
| 宿主机 → Android（`DownFrame`） | `supervisor_start_result` | 答复 `StartSupervisor`（`oneof result { Empty ok; string error; }`） |
| 宿主机 → Android（`DownFrame`） | `start` | 首个且唯一的业务分派帧，携带完整结构化参数 |
| 宿主机 → Android（`DownFrame`） | `stdin` / `stdin_eof` | 原始输入分块 / `google.protobuf.Empty` 关闭输入并继续收输出 |
| Android → 宿主机（`UpFrame`） | `start_supervisor` / `supervisor_connected` | 请求宿主机执行 `am start-foreground-service` / 确认已持有效 `Supervisor` |
| Android → 宿主机（`UpFrame`） | `stdout` / `stderr` / `stdout_eof` | 原始输出分块 / TCP 转发关闭宿主机连接写端 |
| Android → 宿主机（`UpFrame`） | `error` / `exit` | 可读 `EdgeError`（随后非零退出）/ 有界排空后发送一次 `Exit{code}` |

### `Start` 命令分派约定

`Start` oneof 将每个远程 CLI 子命令直接映射为强类型消息，几条关键宿主机/设备分工如下：

| 命令组 | 关键参数与边界约定 |
| --- | --- |
| 创建与生命周期（`run` / `do` / `sandboxexec` / `create` / `start` / `restore` / `checkpoint` / `state` / `delete` / `pause` / `resume` / `wait` / `kill`） | `do` / `sandboxexec` 由宿主机生成 ID 与 OCI spec，不传 `bundle_path`；`kill` 传 Linux ABI `signal: int32`；`checkpoint` / `restore` 的 `image_path` 均为 Android 目录 |
| 进程与调试（`exec` / `ps` / `debug` / `profile` / `trace`） | `exec` 复用 `bindings.proto` 的 `ExecRequest`（CLI 填 `overrides` 保留空格与空参数）；`ps` 的 `format`（`TABLE` / `JSON`）未指定或未知报错；`profile --output` 留宿主机写文件；`trace` 复用 `TraceCreateRequest` |
| 指标与文件（`usage` / `events` / `read-control` / `write-control` / `update` / `read` / `metric-metadata` / `export-metrics`） | `update` 要求正数 `limit`、`read` 要求非负 `offset` / `size`、`events` 要求正数 `interval_seconds` |
| 网络与能力查询（`port-forward` / `list` / `features` / `help platforms` / `cpu-features` / `help syscalls`） | `port-forward` 只传 `container_id` 与 guest TCP `port`（本机监听地址与 `--stream` 留宿主机）；`list` 与 `help syscalls` 的 `format` 同上严格校验，`--filename` 留宿主机写文件 |
| 显示控制（`display`：`open` / `close`） | 经 `BinderDiscovery.invoke(DisplayExtensionBinder)` 调用主进程发布的 `DisplayExtension` |

### 跨进程端点发现（`BinderDiscovery`）

`DisplayExtension` 的发布与发现基于 `framework/binder/discovery`，底层无中心广播、快照栅栏与一致性机制详见[去中心化跨进程服务发现](../ipc/binder.md#去中心化跨进程服务发现frameworkbinderdiscovery)：

- **主进程端点发布**：装有 `split_devtools` 时，主进程 `MainStage` 经 `MainStageContributor` SPI 加载 `app/devtools` 的 `DevToolsStageContributor`，调用 `BinderDiscovery.instance.publish(activity.lifecycleScope, DisplayExtensionBinder, impl)` 发布 `DisplayExtension`，随 `lifecycleScope` 销毁自动注销，不触发 `:supervisor` 绑定或启动。
- **远程调用与前台边界**：`DevToolsCommand` 经 `BinderDiscovery.instance.invoke(DisplayExtensionBinder)` 发起协程 RPC（异常、未注册、缺 `split_graphics` 或超时均经 `EdgeError` + 非零退出码回传宿主机）。`display open` 先由宿主机执行 `am start -W MainActivity` 确保主进程处于前台；`display close` 不拉起页面——若主进程退后台已被系统冻结，缓存未命中或重试将在 2 s 查询栅栏超时后返回失败。

---

## 作用域、FD 所有权与故障语义

```mermaid
flowchart TB
    P["DevToolsProvider（:supervisor 进程）"] --> B["共享 Supervisor 绑定"]
    P --> S["每 CLI 一个会话子 Job（SupervisorJob）"]
    S --> G["认证 gRPC 流"]
    S --> C["命令与本次资源"]
    S --> IO["stdin / stdout / stderr 子任务"]
    S --> End["完成 / 取消 / 断连 / Binder 失效"]
    End --> Close["关闭 FD / 结束流 / 释放本次资源"]
```

多个 CLI 共享 `DevToolsProvider` 的唯一 `Supervisor` 绑定；Provider 按 `(port, token)` 幂等去重，并在独立 `SupervisorJob` 子作用域并发执行各会话，单会话故障不影响其他 CLI。

| 资源 | 所有者与交接 |
| --- | --- |
| stdin 写端、stdout / stderr 读端 | 会话持有；EOF、取消或完成时关闭一次 |
| 交给 `start` / `restore` / `exec` 的 PFD | 公开 Binder RPC 调用层持有到调用返回，`finally` 关闭本层引用；接收方保留自持引用 |
| gRPC channel / 有界队列 | 当前会话；结束即关闭，不建心跳或额外查询 RPC |
| 前台 vs 分离容器 | 前台 `run` / `restore` 登记在当前会话，结束或断连时删除；`create` / `start` 与 `--detach` 成功后由 Supervisor 保留（启动失败则删除），分离 stdio 以三路 `null` 由 Sentry 自建管道 |
| `exec` / `wait` / `SharedReadableChannel` / `port-forward` | `exec` 取消仅终止 exec 不删容器；`wait` 取消仅解除监听；流式诊断取消关闭 `SharedReadableChannel`；`port-forward` 按 `stdin_eof` / `stdout_eof` 双向半关闭并在结束时关闭 socket FD |

### 期限、背压与故障处理

- **90 秒总引导期限**：`content` 引导、FGS 启动重试与 gRPC 建连共用 90 秒总期限（宿主机 `_BOOTSTRAP_DEADLINE_SEC = 90.0`，Android 侧 `STARTUP_TIMEOUT = 90.seconds`），重试不重新计时。首次尝试发送 `Start` 前瞬时断连允许重新接入；发出后拒绝替代流、不重放命令。
- **流量与取消**：前台 stdio 使用 16 KiB 分块、有界队列与挂起背压，经 `FileChannel` 在 `runInterruptible` 中读写以响应取消。TCP 转发发完 `stdout_eof` 后通过 `:supervisor` 进程 `QueuedWork` `MessageQueue` 监听挂断事件。阻塞/I/O 类 Binder 调用走 `framework/binder` 的 `BinderReplyRouter` / `TX_CANCEL` 穿透取消，会话登记用短时 `synchronized` 保护，不嵌套 `runBlocking`。
- **退出排空与退出码**：命令退出后 stdout / stderr 各最多排空 2 秒（防止后代持写端卡死），已入队输出先于 `Exit` 发送。CLI 仅在收到合法 `Exit` 时采用其退出码；缺失 `Exit`、提前 EOF、协议错误或 ADB 断连均非零退出。
- **隧道清理**：每次 CLI 只建立并清理自己创建的 `adb reverse`，不用 `remove-all`，不重启 ADB server。测试运行器超时先发 `SIGTERM` 让 CLI 清理流和隧道，有界收尾仍未退出才 `SIGKILL`。
