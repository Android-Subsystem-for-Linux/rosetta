# runsc 启动握手与 Service 重绑

[接入架构](runsc-grpc.md) · [命令、stdio 与取消](runsc-stream.md)

**先建立 gRPC，再协商启动 FGS 和绑定 Supervisor。** content 只唤起 Provider；Provider 不以已有 Binder 为连接 gRPC 的前提。Supervisor 的内部初始化仍由原管理调用等待，不增加 AIDL。

```mermaid
sequenceDiagram
    participant C as Mac runsc · gRPC server
    participant P as workers Provider · gRPC client
    participant A as Android AMS
    participant S as SupervisorService
    C->>P: content attach(port + token)，正常一次
    P-->>C: accepted=true
    P->>C: Attach，metadata 认证
    alt 已持有有效 Supervisor Binder
        P->>C: SupervisorConnected
    else 尚未连接
        P->>C: StartSupervisor
        C->>A: adb shell am start-foreground-service
        C-->>P: SupervisorStartResult
        P->>A: 等待已有绑定；死绑定解除后重绑
        A-->>P: onServiceConnected(ISupervisor)
        P->>C: SupervisorConnected
    end
    C->>P: Start，随后 stdin / EOF
    P->>S: 原公开 AIDL，内部仍等待 readyGate
    P-->>C: stdout / stderr / Exit
```

## 组件与职责

| 项目 | 契约 |
|---|---|
| Provider | workers 模块，位于 `:supervisor`；会话、命令适配和 stdio 同属 workers |
| authority | `${applicationId}.runsc`；既定 CLI 使用 `com.github.rosetta.app.runsc` |
| FGS | SupervisorService 是唯一 FGS；Provider 通过 gRPC 请求 Mac 执行既定 shell am 命令 |
| 绑定 | Application Context、flags=0；整个 Provider 共用一条逻辑绑定，不使用 BIND_AUTO_CREATE |
| 初始化等待 | ISupervisor 等现有方法内部等待 readyGate；SupervisorConnected 只确认 Binder 连接 |
| 权限 | Provider 导出并声明 DUMP；同步入口先捕获并核对实际 Binder UID，再进入协程 |

## content 入口

唯一方法为 `attach`，`arg` 必须为空。输入与输出直接使用 Bundle 的键值，不编码 Protobuf 或 Base64。它只报告是否接受 gRPC 接入，不查询 Supervisor 状态，不包含业务命令。

| 方向 | 键 | 完整类型 | 含义 |
|---|---|---|---|
| extras 输入 | port | Android Bundle Long | Android 端专用 reverse 端口，范围1～65535 |
| extras 输入 | token | Android Bundle String | 本次CLI的非空随机认证令牌 |
| 返回Bundle | accepted | Android Bundle Boolean | 是否接受本次gRPC接入 |
| 返回Bundle | error | Android Bundle String | 仅失败时出现，给出原因 |

Mac 调用使用 `--extra port:l:<端口> --extra token:s:<令牌>`。成功回执只有 `accepted=true`；失败回执为 `accepted=false` 与非空 `error`。缺项、类型错误、矛盾或非法回执不能当成成功。端口统一使用Long，避免API26的content命令将i类型写入Long的行为差异；通过范围校验后才转为内部Int。

accepted=true 后由 gRPC 推进全部启动流程，不再轮询 content。非法参数、非法回执和明确拒绝直接失败；不通过忽略错误进入业务阶段。

## gRPC 启动消息

**只保留原有 `RunscEdge.Attach` RPC；新增下表三个启动消息，不新增 RPC 或 AIDL 方法。** 所有类型在顶层 runsc.proto 定义。启动与绑定失败通过既有 EdgeError / Exit 回传，不建立第二条控制连接。

| 方向 | 消息 | 参数与完整类型 | 用途 |
|---|---|---|---|
| Android → Mac | StartSupervisor | 无字段 | 请求 Mac 启动既定 Supervisor FGS |
| Mac → Android | SupervisorStartResult | success：Protobuf bool；error：Protobuf string | 返回 am 启动请求结果；成功时 error 为空，失败时必须给出原因 |
| Android → Mac | SupervisorConnected | 无字段 | 当前已取得有效 ISupervisor Binder，可发送业务 Start |

暖路径直接发送 SupervisorConnected；冷路径增加启动请求/结果。每条认证流同时最多一个未完成的启动请求；允许幂等启动请求重试；缺少对应请求的结果、乱序或矛盾消息报错。成功结果只表示 am 请求成功，不能代替 onServiceConnected。

Mac 只有在 content 接受接入、gRPC 认证通过并收到 SupervisorConnected 后，才尝试发送唯一业务 Start。Supervisor 内部初始化仍由原 AIDL 调用等待，握手不读取其内部状态。

## 绑定与重绑

| 事件 | 处理 |
|---|---|
| 已连接且 Binder 有效 | 复用原引用，不重绑 |
| 尚未收到回调的有效绑定 | 等待原 onServiceConnected；FGS 启动成功不等于立刻收到 Binder |
| bind 返回 false | 释放该次连接记录；请求 FGS 后重新尝试，采用退避并受总期限约束 |
| onServiceDisconnected | 清除 endpoint；原绑定仍有效，等待 Android 再次交付，不盲目叠加 bind |
| onBindingDied | 解除原绑定，再建立新绑定 |
| onNullBinding / SecurityException | 释放已登记的绑定，报告明确错误，不无限重试 |
| 旧绑定的迟到回调 | 根据该 ServiceConnection 对象是否仍为当前绑定判断；旧回调不替换新引用 |
| Provider 关闭 | 取消会话与等待任务，解除自身登记的绑定 |

普通断连保留连接记录，死绑定则需要解绑重绑；空 Binder 对应的绑定不会再变得可用，遵循 [ServiceConnection 契约](https://developer.android.com/reference/android/content/ServiceConnection)。每次绑定尝试都负责释放自身连接记录，包括返回 false 或抛出权限异常的情况，遵循 [Context.bindService 契约](https://developer.android.com/reference/android/content/Context#bindService(android.content.Intent,%20android.content.ServiceConnection,%20int))。

绑定逻辑归 Provider 内部，使用主线程串行处理 SDK 绑定与回调；等待在协程中完成。不复用带 IWorker 出生/停止语义的 ServiceBinding，不修改 Worker 管理链。整个进程只有一个当前绑定与一个共享等待结果；多个 CLI 不创建各自的 ServiceConnection。单个 CLI 取消不取消其他会话仍需使用的共享绑定。

## 期限、并发与失败

- gRPC 建连、FGS 请求和重绑共用原有 90 秒总期限；重试不重新计时，退避最大 1 秒。
- 同一 CLI 同时只接受一条认证流。业务 Start 首次尝试发送前，瞬时断线允许重新认证；Mac 仅在此阶段释放旧流占用。第一次尝试发送 Start 后，拒绝替代流，不重放命令。
- 多个 CLI 共用唯一 Supervisor 绑定和等待结果；一方取消不解除其他会话仍在使用的绑定。启动请求可幂等重复，Mac 不将旧的启动成功当成服务永久存活的凭证；不引入启动主节点、租约或持久账本。
- 解绑、重绑和回调交接在主线程串行完成；等待使用协程，不持 Mutex 等待 RPC、I/O 或回调。旧 ServiceConnection 的迟到回调不能接管新绑定。
- 绑定、权限、组件与启动拒绝通过既有 EdgeError 及非零 Exit 返回；未知消息、错误阶段的消息或提前 EOF 都不能当作成功。
- Supervisor 与 Provider 同进程，整个进程死亡会终止当前流。未尝试发送业务 Start 时，Mac 可在原期限内重新触发 Provider；已提交业务时立即失败，不自动续跑旧命令。
- 每次 CLI 只建立自己的 reverse；冲突只在业务提交前处理。结束只移除自己创建的映射，不使用 remove-all，不重启 ADB server。ADB 不可用时明确失败，不伪装完成。

## 验证

API26/API36 均覆盖冷启动、暖连接、普通断连、死绑定重绑、迟到回调、并发 CLI、启动方取消、权限拒绝、空 Binder、ACK 丢失和总期限；还要覆盖业务 Start 首次发送前后断线的不同处理。独立 SDK 探针只验证启动顺序，不能代替产品协程、重试、命令所有权与 baseline 验收。

产品 APK 的 API26/API36 验证区分真实 AMS 启动、受控 SDK 回调和 gRPC 故障注入，结果见[验证边界](runsc-grpc.md#验证边界)。启动 ACK 丢失后两条流恢复为一次业务 Start；Supervisor 在业务提交后死亡则原命令失败，新 CLI 通过原公开 AIDL 管理，不重放旧命令。
