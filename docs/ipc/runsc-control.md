# runsc 启动握手与 Service 重绑

[接入架构](runsc-grpc.md) · [命令、stdio 与取消](runsc-stream.md) · [术语表](../guide/glossary.md)

**先由极薄 `:devtools` Provider 完成 Supervisor 绑定与 `DevToolsRole` 派发，再由 `:workerN` 内的 `DevToolsRole` 建立唯一一条认证 gRPC 流。** 冷启动时 `content read` 同步返回 `AttachResult.need_supervisor`，由 Mac 执行 `adb shell am start-foreground-service` 后重试；暖路径只需一次 `content read` 与一条 gRPC 流。Supervisor 内部初始化仍由原公开 AIDL 调用等待，不增加状态 AIDL。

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

## 组件与职责

| 项目 | 契约 |
|---|---|
| Provider | `devtools/android` 的 `DevToolsProvider`，独立运行在极薄 `:devtools` 进程；不依赖 Hilt、不建立 gRPC、返回 `AttachResult` 后进程内零后台任务，允许 Android 冻结或回收 |
| Role | `devtools/android` 的 `DevToolsRole`（`RoleKey("devtools")`、顶层命名 `devtools:worker`、`retainSelf=false`、`persistentArguments=null`），按需运行于 `:workerN` 并受 `SupervisorService` `BIND_IMPORTANT` 保活，免受 Cached App Freezer 冻结 |
| authority | `${applicationId}.devtools`；既定 CLI 使用 `com.github.rosetta.app.devtools` |
| FGS | `SupervisorService` 是唯一 FGS；冷启动时 Provider 返回 `need_supervisor`，由 Mac 执行既定 shell `am` 命令 |
| 绑定 | Application Context、`flags=0`；整个 `:devtools` 进程共用一条逻辑 `ServiceConnection`，不使用 `BIND_AUTO_CREATE` |
| 初始化等待 | `ISupervisor` 等现有方法内部等待 `readyGate`；`SupervisorConnected` 确认 `DevToolsRole` 已持有效 `ISupervisor` 且流就绪 |
| 权限 | Provider 导出并声明 `DUMP`；同步入口先捕获并核对实际 Binder UID，再进入协程；`IDevTools.attach` 通过 `Role.asyncBinder` 在 Binder 线程同步核对同应用 UID |

## content 入口

接入的路径为 `/attach/<端口>/<令牌>`，`mode` 必须为 `r`。`openFile` 把序列化后的 `AttachResult` 写进一个新管道，返回读端；CLI 顺序读到 EOF 后反序列化。路径必须是规范形式：段数、端口与令牌的顺序，以及 `uri.path` 本身都要与约定一致，因此 `/attach//1/t`、`/attach/1/t/` 这类省略空段的写法会被拒绝；query 与 fragment 一律不接受。Provider 的全部路径（含 `/host/devtools` 与 `/help`）见[宿主工具资产](../runtime/assets.md#宿主工具资产)。

| 方向 | 项目 | 类型 | 含义 |
|---|---|---|---|
| 路径段 | port | 十进制整数，范围 1～65535 | Android 端专用 reverse 端口 |
| 路径段 | token | 非空随机认证令牌 | 本次 CLI 的 gRPC 认证令牌 |
| 回执 oneof | accepted | `AttachAccepted` 空消息 | `DevToolsRole` 已接手并启动 gRPC 会话 |
| 回执 oneof | need_supervisor | `AttachNeedSupervisor` 空消息 | `SupervisorService` 尚未就绪，需宿主执行 `am start-foreground-service` 后退避重试 |
| 回执 oneof | error | Protobuf string | 完整 Java 异常文本，含消息与堆栈 |

Mac 使用 `adb shell -T content read --uri 'content://com.github.rosetta.app.devtools/attach/<端口>/<令牌>'`。Provider 校验调用者 UID、路径规范形式、端口范围和非空令牌；`openFile` 通过管道交付回执，CLI 读到 EOF 后反序列化。`content` 命令在 Provider 抛异常时仍退出 0，成功与否只看 stdout 是否为一个合法 `AttachResult`：oneof 未设置、空回执或无法解析都不能当成成功；stderr 只作诊断，错误信息不输出令牌。

返回 `accepted` 时 `IDevTools.attach` 已成功派发至 `:workerN`，随后由 gRPC 推进业务执行；仅在收到 `need_supervisor` 或业务提交前发生传输层断连时重试 `attach`。非法参数、非法回执和 `error` 回执直接失败；不通过忽略错误进入业务阶段。

## gRPC 启动消息

**只保留 `RunscEdge.Attach` RPC 与单条就绪帧 `SupervisorConnected`，冷启动协商不在 gRPC 流内往返。** 所有类型在顶层 `contracts/proto/rosetta/runsc/runsc.proto` 定义。启动与命令失败统一通过 `EdgeError` / `Exit` 回传，不建立第二条控制连接。

| 方向 | 消息 | 参数与完整类型 | 用途 |
|---|---|---|---|
| Android → Mac | `SupervisorConnected` | 无字段 | `DevToolsRole` 已持有效 `ISupervisor` 且认证流就绪，可下发业务 `Start` |

Mac 只有在 `content` 返回 `accepted`、gRPC 认证通过并收到 `SupervisorConnected` 后，才提交唯一业务 `Start`。Supervisor 内部初始化仍由原公开 AIDL 调用等待，握手不读取其内部状态。

## 绑定与重绑

| 事件 | 处理 |
|---|---|
| 已连接且 Binder 有效 | 复用原引用，0 ms 返回，不重绑 |
| 尚未收到回调的有效绑定 | 首次探测等待 250 ms，超时保持原绑定登记并返回 `need_supervisor`；宿主拉起 FGS 后的重试在同一绑定上等待最多 5 s 直到 `onServiceConnected` |
| Binder 失效早于系统回调 | 检测到 `isBinderAlive == false` 时主动解绑失效注册并返回 `need_supervisor`，避免等待已完成的 `Deferred` |
| bind 返回 false | 释放该次连接记录并返回 `need_supervisor`，宿主启动 FGS 后以新连接重试 |
| `onServiceDisconnected` | 清除 endpoint 并标记断连；短探测窗口（250 ms）内复用原绑定等待系统重交付，超时未重交付（例如 `START_STICKY` 重建后 `flags=0` 连接不再自动重连）时解除旧绑定并立即建立新绑定 |
| `onBindingDied` | 解除原绑定，下次接入建立新绑定 |
| `onNullBinding` / `SecurityException` | 释放已登记的绑定，经 `AttachResult.error` 立即返回错误，不无限重试 |
| 旧绑定的迟到回调 | 根据该 `ServiceConnection` 对象是否仍为当前绑定判断；旧回调不替换新引用 |
| `DevToolsRole` 死亡或缓存失效 | 捕获 `DeadObjectException` 清缓存；`find("devtools:worker")` 遇 `DEAD` 记录时先 `stopWorker` 再 `spawn` 重建并重试一次 |
| Provider 关闭 | 取消进程作用域并解除自身登记的绑定；已派发至 `:workerN` 的会话继续独立运行 |

普通断连保留连接记录，死绑定则需要解绑重绑；空 Binder 对应的绑定不会再变得可用，遵循 [ServiceConnection 契约](https://developer.android.com/reference/android/content/ServiceConnection)。

每次绑定尝试都负责释放自身连接记录，包括返回 false 或抛出权限异常的情况，遵循 [Context.bindService 契约](https://developer.android.com/reference/android/content/Context#bindService(android.content.Intent,%20android.content.ServiceConnection,%20int))。

绑定逻辑归 `:devtools` 的 `SupervisorConnector`，使用主线程串行处理 SDK 绑定与回调；等待在协程中完成。不复用带 `IWorker` 出生/停止语义的 `ServiceBinding`，不修改 Worker 管理链。整个 `:devtools` 进程只有一个当前绑定与一个共享等待结果；多个 CLI 不创建各自的 `ServiceConnection`。单个 CLI 取消不取消其他会话仍需使用的共享绑定。

## 期限、并发与失败

- `content` 引导、FGS 启动重试与 gRPC 建连共用原有 90 秒总期限（`BOOTSTRAP_DEADLINE_MS`）；重试不重新计时。
- 同一 CLI 同时只接受一条认证流。业务 `Start` 首次尝试发送前，瞬时断线允许重新接入；Mac 仅在此阶段释放旧流占用。第一次尝试发送 `Start` 后，拒绝替代流，不重放命令。
- 多个 CLI 共用 `:devtools` 的唯一 `ISupervisor` 绑定与 `:workerN` 的唯一 `DevToolsRole` 实例；`DevToolsRole` 按 `(port, token)` 幂等去重，并在独立 `SupervisorJob` 子作用域并发执行各会话，单会话故障不影响其他 CLI。
- `ISupervisor` 宿主在 `:supervisor`，经 Binder 传给 `:workerN` 后内核直接维护 `:workerN → :supervisor` 引用；`:devtools` 随后被 Android Cached App Freezer 冻结或 LMK 回收均不影响 `:workerN` 上正在运行的会话。
- `DevToolsRole` 的 `retainSelf` 为 `false`，仅受 `SupervisorService` 绑定保活；Supervisor 进程死亡会让 AMS 立即销毁 `DevToolsRole` 并终止其全部活跃流。未尝试发送业务 `Start` 时，Mac 可在原期限内重新引导；已提交业务时立即失败，不自动续跑旧命令。
- 每次 CLI 只建立自己的 reverse；冲突只在业务提交前处理。结束只移除自己创建的映射，不使用 remove-all，不重启 ADB server。ADB 不可用时明确失败，不伪装完成。
