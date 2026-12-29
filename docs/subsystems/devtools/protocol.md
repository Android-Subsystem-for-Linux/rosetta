# DevTools 启动握手、流协议与取消契约

[文档目录](../../README.md) · [DevTools CLI 概览](overview.md) · [Binder 协议](../ipc/binder.md) · [术语表](../../guide/glossary.md)

> 对应代码：`devtools/python/cli/` · `devtools/kotlin/` · `contracts/proto/asl/devtools/`

**宿主机 `devtools`（`runsc` / `display`）先经 `content read /attach` 唤醒 `:supervisor` 进程内的 `DevToolsProvider`，再由设备端经 `adb reverse` 反向连向宿主机建立唯一认证 h2c gRPC 流（`DevToolsEdge.Attach`）。** 暖路径 0 ms 复用已有 `Supervisor` 绑定或 100 ms 短探测接入已运行实例，冷启动经 `StartSupervisor` 通知宿主机拉起 FGS；前台命令 stdio 归宿主机，`Exit` 帧决定 CLI 退出码。

```mermaid
sequenceDiagram
    participant C as 宿主 devtools · gRPC server
    participant P as DevToolsProvider · :supervisor
    participant A as Android AMS
    participant S as SupervisorService · :supervisor
    C->>P: content read /attach/{port}/{token}
    P-->>C: AttachResult{accepted}
    P->>C: Attach 流（x-asl-token 认证）
    alt Supervisor 尚未绑定
        P->>C: StartSupervisor
        C->>A: adb shell am start-foreground-service
        A->>S: 启动并交付 onServiceConnected
        C-->>P: SupervisorStartResult{ok}
    end
    P->>C: SupervisorConnected
    C->>P: Start，随后 stdin / EOF
    P->>S: 公开 Binder RPC（等待就绪门）
    P-->>C: stdout · stderr · Exit
```

---

## `/attach` 入口与 `SupervisorConnector` 绑定状态机

接入 URI 为 `content://com.github.asl.rosetta.devtools/attach/{port}/{token}`（authority `{applicationId}.devtools`；`/host/devtools` 与 `/help` 路由见[宿主工具资产](../kernel/assets-and-rootfs.md#宿主工具资产与-ui-字体)）：

- **权限与回执**：仅接受只读模式 `r`，Provider 声明 `DUMP` 权限并在同步入口核验 `Binder.getCallingUid() ∈ {App UID, SHELL_UID(2000), root(0)}`，拒绝非规范路径、尾斜杠、query 与 fragment。`openFile` 将序列化 `AttachResult`（`oneof { Empty accepted; string error; }`）经管道返回；`content` 命令在 Provider 抛异常时仍退出 0，成功与否唯一取决于 stdout 是否解码为 `accepted`（错误信息绝不回显 `token`）。
- **单连接绑定（`SupervisorConnector`）**：`DevToolsProvider` 以 Application Context 和 `flags = 0`（不用 `BIND_AUTO_CREATE`）维护全进程唯一的 `ServiceConnection`，主线程串行处理 SDK 回调，调用方在协程内等待。迟到的旧连接回调按对象身份丢弃；`onNullBinding` 与 `SecurityException` 立即释放并回传 `EdgeError` + `Exit(1)`。

```mermaid
stateDiagram-v2
    [*] --> Unbound
    Unbound --> Probing: bindService(flags=0) 成功
    Unbound --> Unbound: bindService=false，250 ms 后重试
    Probing --> Connected: 100 ms 内 onServiceConnected
    Probing --> ColdStarting: 100 ms 超时，发 StartSupervisor
    ColdStarting --> Connected: 5 s 内 onServiceConnected
    ColdStarting --> Unbound: 5 s 超时，解绑重建
    Connected --> Connected: 后续会话且 isBinderAlive=true（0 ms 复用）
    Connected --> Disconnected: onServiceDisconnected
    Disconnected --> ColdStarting: 未自动重交付，发 StartSupervisor（等 5 s）
    Connected --> Unbound: onBindingDied / onNullBinding / Binder 失效
    Disconnected --> Unbound: onBindingDied / 5 s 超时
```

---

## gRPC 双向流与业务帧

唯一 schema 为 `contracts/proto/asl/devtools/edge.proto`（`DevToolsEdge.Attach(stream UpFrame) returns (stream DownFrame)`），由设备端 `DevToolsProvider` 作 client、宿主机 CLI 作 server 经 `adb reverse` 与 metadata `x-asl-token` 建链。宿主机收到 `accepted` 与 `SupervisorConnected` 后才提交唯一业务 `Start`；`Start` 后不再接受启动控制帧，空帧、重复/提前 `Start`、乱序及未知枚举一律报错。

| 方向 | 帧（oneof） | 语义 |
|---|---|---|
| 宿主机 -> Android（`DownFrame`） | `supervisor_start_result` | 答复 `StartSupervisor`（`ok` / `error`） |
| 宿主机 -> Android（`DownFrame`） | `start` | 首个且唯一的强类型业务分派帧 |
| 宿主机 -> Android（`DownFrame`） | `stdin` / `stdin_eof` | 原始输入分块 / 关闭输入并继续收输出 |
| Android -> 宿主机（`UpFrame`） | `start_supervisor` / `supervisor_connected` | 请求宿主机拉起 FGS / 确认持有有效 `Supervisor` |
| Android -> 宿主机（`UpFrame`） | `stdout` / `stderr` / `stdout_eof` | 原始输出分块 / TCP 转发关闭宿主机写端 |
| Android -> 宿主机（`UpFrame`） | `error` / `exit` | 可读 `EdgeError`（随后非零退出）/ 有界排空后发送一次 `Exit{code}` |

### `Start` 命令分派边界

| 命令组 | 宿主机 / 设备分工契约 |
|---|---|
| 生命周期（`run`/`do`/`sandboxexec`/`create`/`start`/`restore`/`checkpoint`/`state`/`delete`/`pause`/`resume`/`wait`/`kill`） | `do`/`sandboxexec` 由宿主机生成 ID 与 OCI spec（不传 `bundle_path`）；`kill` 传 Linux ABI `signal: int32`；`checkpoint`/`restore` 的 `image_path` 为 Android 绝对目录 |
| 进程与调试（`exec`/`ps`/`debug`/`profile`/`trace`） | `exec` 复用 `bindings.proto` `ExecRequest`；`ps` 的 `format`（`TABLE`/`JSON`）严格校验；`profile --output` 留宿主机写文件；`trace` 复用 `TraceCreateRequest` |
| 指标与文件（`usage`/`events`/`*-control`/`update`/`read`/`metric-*`） | 严格校验正数 `limit`/`interval_seconds` 与非负 `offset`/`size` |
| 转发与能力查询（`port-forward`/`list`/`features`/`help platforms`/`cpu-features`/`help syscalls`） | `port-forward` 仅传 `container_id` 与 guest TCP `port`（本机监听与 `--stream` 留宿主机）；`list`/`help syscalls` 严格校验 `format`，`--filename` 留宿主机 |
| 显示控制（`display open`/`close`） | 经 `BinderDiscovery.invoke(DisplayExtensionBinder)` 调用主进程发布的 `DisplayExtension` |

### 跨进程端点发现（`BinderDiscovery`）

`DisplayExtension` 基于 `framework/binder/discovery` 实现无中心动态发现（底层广播与因果栅栏契约见[去中心化跨进程服务发现](../ipc/binder.md#去中心化跨进程服务发现frameworkbinderdiscovery)）：

- **主进程发布**：安装 `split_devtools` 时，主进程 `MainFragment` 经 `MainFragmentContributor` SPI 加载 `app/devtools` 的 `DevToolsFragmentContributor`，调用 `BinderDiscovery.instance.publish(owner.lifecycleScope, DisplayExtensionBinder, impl)` 发布端点，随 `viewLifecycleOwner.lifecycleScope` 自动注销，不触发 `:supervisor` 绑定或启动。
- **远程调用与冻结边界**：`DevToolsCommand` 经 `BinderDiscovery.instance.invoke(DisplayExtensionBinder)` 发起协程 RPC（缺 `split_graphics`、未注册或超时均以 `EdgeError` + 非零退出回传）。`display open` 先由宿主机 `am start -W MainShellActivity` 拉起前台；`display close` 不拉起页面，若主进程退后台已被系统冻结将在 2 s 查询栅栏超时后报错。

---

## 作用域、FD 所有权与故障语义

```mermaid
flowchart TB
    P["DevToolsProvider（:supervisor 进程）"] --> B["共享 SupervisorConnector 单连接"]
    P --> S["每 CLI 独立会话 SupervisorJob（按 port+token 去重）"]
    S --> G["认证 h2c gRPC 流 · 命令执行 · stdio 子任务"]
    G --> End["完成 · 取消 · 断连 · Binder 失效 -> 确定性关闭 FD 与流"]
```

| 资源 | 所有者与交接契约 |
|---|---|
| 会话 stdio 管道与移交 PFD | 会话持有 stdin 写端与 stdout/stderr 读端，EOF/取消/完成关闭一次；交给 `start`/`restore`/`exec` 的 PFD 在 Binder 调用 `finally` 关闭本层引用，接收方持自用副本 |
| 前台 vs 分离容器 | 前台 `run`/`restore` 登记在当前会话，结束或断连时自动删除；`create`/`start` 与 `--detach` 成功后归 Supervisor 保留（失败删除），分离 stdio 以三路 `null` 由 Sentry 自建管道 |
| `exec` / `wait` / 流式诊断 / `port-forward` | `exec` 取消仅停 exec 不删容器；`wait` 取消仅退订；流式诊断取消关闭 `SharedReadableChannel`；`port-forward` 按 `stdin_eof`/`stdout_eof` 双向半关闭并在结束时关闭 socket FD |

### 期限、背压与故障处理

- **90 秒总引导期限**：`content` 引导、FGS 拉起重试与 gRPC 建连在宿主机与设备端共用 90 s 总期限（重试不重置）。`Start` 发出前允许瞬时断连重连；发出后拒绝替代流、不重放命令。
- **背压与取消**：前台 stdio 用 16 KiB 分块、有界队列与挂起背压，经 `FileChannel` 在 `runInterruptible` 中读写以响应取消；TCP 转发发完 `stdout_eof` 后经 `:supervisor` `QueuedWork` `MessageQueue` 监听挂断。阻塞 Binder RPC 经 `BinderReplyRouter`/`TX_CANCEL` 穿透取消，会话表仅用短时 `synchronized` 保护。
- **退出排空与隧道清理**：命令退出后 stdout/stderr 各最多排空 2 s（防后代持写端卡死），已入队输出先于 `Exit` 发送；CLI 仅在收到合法 `Exit` 时采用其退出码，否则一律非零退出。每次 CLI 仅清理自身建立的 `adb reverse`（不用 `remove-all`，不重启 ADB server）；测试超时先发 `SIGTERM` 让 CLI 有界收尾后再 `SIGKILL`。
