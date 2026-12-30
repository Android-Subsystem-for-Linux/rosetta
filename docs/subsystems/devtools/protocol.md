# DevTools 启动握手、流协议与取消契约

[文档目录](../../README.md) · [DevTools CLI 概览](overview.md) · [Binder 协议](../ipc/binder.md) · [术语表](../../guide/glossary.md)

> 对应代码：`devtools/python/cli/` · `devtools/kotlin/` · `contracts/proto/asl/devtools/`

**宿主机 `devtools`（`runsc` / `display`）连接设备分两步：先通过 `content read /attach` 唤醒设备 `:supervisor` 进程内的 `DevToolsProvider`，再由设备端经 `adb reverse` 反向连回宿主机。** 双方据此建立唯一一条带认证的明文 HTTP/2（h2c）gRPC 双向流（`DevToolsEdge.Attach`）。暖路径 0 ms 直接复用已绑定的 `Supervisor`，未绑定时先做 100 ms 短探测接入已运行实例，冷启动则发送 `StartSupervisor` 通知宿主机拉起前台服务（FGS）；前台命令的 stdio 直接对接宿主机终端，最终 CLI 退出码由 `Exit` 帧决定。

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

接入 URI 格式为 `content://com.github.asl.rosetta.devtools/attach/{port}/{token}`（authority 为 `{applicationId}.devtools`；`/host/devtools` 与 `/help` 路由见[宿主工具资产](../kernel/assets-and-rootfs.md#宿主工具资产与-ui-字体)）：

- **权限校验与回执**：只接受只读模式 `r`。Provider 声明了 `DUMP` 权限并在同步入口校验 `Binder.getCallingUid() ∈ {App UID, SHELL_UID(2000), root(0)}`，拒绝非规范路径、尾斜杠、query 参数与 fragment。`openFile` 通过管道返回序列化后的 `AttachResult`（`oneof { Empty accepted; string error; }`）。注意：即使 Provider 抛异常，`content` 命令仍会返回退出码 0，所以成功与否唯一以 stdout 能否解码为 `accepted` 为准（错误信息绝不回显 `token`）。
- **单连接绑定（`SupervisorConnector`）**：`DevToolsProvider` 以 Application Context 和 `flags = 0`（不传 `BIND_AUTO_CREATE`）维护全进程唯一的 `ServiceConnection`，主线程串行处理 SDK 回调，调用方在协程内挂起等待。迟到的旧连接回调按对象身份直接丢弃；遇 `onNullBinding` 或 `SecurityException` 时立刻释放连接，并回传 `EdgeError` + `Exit(1)`。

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

唯一 schema 定义在 `contracts/proto/asl/devtools/edge.proto`，核心 RPC 为 `DevToolsEdge.Attach(stream UpFrame) returns (stream DownFrame)`。建链时由设备端 `DevToolsProvider` 作 client、宿主机 CLI 作 server，通过 `adb reverse` 并携带 metadata `x-asl-token` 完成鉴权。宿主机收到 `accepted` 与 `SupervisorConnected` 后才发送唯一的业务 `Start` 帧；发过 `Start` 后不再接受任何启动控制帧，遇空帧、重复/提前 `Start`、帧乱序及未知枚举一律报错。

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
| 生命周期（`run`/`do`/`sandboxexec`/`create`/`start`/`restore`/`checkpoint`/`state`/`delete`/`pause`/`resume`/`wait`/`kill`） | `do` / `sandboxexec` 由宿主机生成 ID 与 OCI spec（不传 `bundle_path`）；`kill` 传 Linux ABI `signal: int32`；`checkpoint` / `restore` 的 `image_path` 为 Android 绝对目录 |
| 进程与调试（`exec`/`ps`/`debug`/`profile`/`trace`） | `exec` 复用 `bindings.proto` `ExecRequest`；`ps` 的 `format`（`TABLE`/`JSON`）严格校验；`profile --output` 留在宿主机写文件；`trace` 复用 `TraceCreateRequest` |
| 指标与文件（`usage`/`events`/`*-control`/`update`/`read`/`metric-*`） | 严格校验正数 `limit` / `interval_seconds` 与非负 `offset` / `size` |
| 转发与能力查询（`port-forward`/`list`/`features`/`help platforms`/`cpu-features`/`help syscalls`） | `port-forward` 只传 `container_id` 与 guest TCP `port`（本机监听与 `--stream` 留在宿主机）；`list` / `help syscalls` 严格校验 `format`，`--filename` 留在宿主机 |
| 显示控制（`display open`/`close`） | 通过 `BinderDiscovery.invoke(DisplayExtensionBinder)` 调用主进程发布的 `DisplayExtension` |

### 跨进程端点发现（`BinderDiscovery`）

`DisplayExtension` 基于 `framework/binder/discovery` 实现无中心动态发现（底层广播与因果栅栏机制见[去中心化跨进程服务发现](../ipc/binder.md#去中心化跨进程服务发现frameworkbinderdiscovery)）：

- **主进程发布**：安装 `split_devtools` 时，主进程 `MainFragment` 通过 `MainFragmentContributor` SPI 加载 `app/devtools` 的 `DevToolsFragmentContributor`，调用 `BinderDiscovery.instance.publish(owner.lifecycleScope, DisplayExtensionBinder, impl)` 发布端点。端点随 `viewLifecycleOwner.lifecycleScope` 自动注销，不会触发 `:supervisor` 的绑定或启动。
- **远程调用与后台冻结限制**：`DevToolsCommand` 通过 `BinderDiscovery.instance.invoke(DisplayExtensionBinder)` 发起协程 RPC；缺 `split_graphics`、未注册或超时都会回传 `EdgeError` 并以非零退出码结束。`display open` 先由宿主机执行 `am start -W MainShellActivity` 拉起前台；`display close` 不拉起页面，如果主进程退后台已被系统冻结，会在 2 s 查询栅栏超时后报错。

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
| 会话 stdio 管道与移交 PFD | 会话持有 stdin 写端和 stdout/stderr 读端，遇 EOF、取消或结束时只关闭一次；交给 `start` / `restore` / `exec` 的 PFD 在 Binder 调用 `finally` 里立刻关闭本层引用，接收方持有自己的独立副本 |
| 前台 vs 分离容器 | 前台 `run` / `restore` 登记在当前会话下，结束或断连时自动删除；`create` / `start` 与 `--detach` 成功后归 Supervisor 保留（失败删除），分离模式 stdio 传三路 `null` 由 Sentry 自建管道 |
| `exec` / `wait` / 流式诊断 / `port-forward` | 取消 `exec` 只停 exec 不删容器；取消 `wait` 只退订；取消流式诊断关闭 `SharedReadableChannel`；`port-forward` 按 `stdin_eof` / `stdout_eof` 双向半关闭，结束时关掉 socket FD |

### 期限、背压与故障处理

- **90 秒总引导期限**：从 `content` 引导、拉起 FGS 重试到 gRPC 建连，宿主机与设备端共用一条 90 s 总期限（重试不重置计时）。`Start` 发出前允许瞬时断线重连；发出后拒绝任何替代流，也不重放命令。
- **背压与取消**：前台 stdio 按 16 KiB 分块，配以有界队列和挂起背压，并通过 `FileChannel` 在 `runInterruptible` 中读写以响应取消；TCP 转发发完 `stdout_eof` 后借 `:supervisor` `QueuedWork` `MessageQueue` 监听挂断。阻塞中的 Binder RPC 通过 `BinderReplyRouter` 的 `TX_CANCEL` 穿透取消，会话表只用短时 `synchronized` 保护。
- **退出排空与隧道清理**：命令退出后，stdout 与 stderr 各自最多排空 2 s（防止后代进程仍占着写端卡死），已入队输出先于 `Exit` 发送。CLI 只有在收到合法 `Exit` 帧时才采用其退出码，否则一律非零退出。每次 CLI 只清理自己建立的 `adb reverse`（不调 `remove-all`，也不重启 ADB server）；测试超时时先发 `SIGTERM` 让 CLI 有界收尾，超时后再发 `SIGKILL`。
