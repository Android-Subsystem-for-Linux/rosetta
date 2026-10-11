# runsc gRPC 接入

[文档目录](../README.md) · [实现范围](../development/protobuf.md)

**CLI 是 gRPC 服务端；Supervisor 内的 RunscEdge 回拨 CLI，使用一个双向流交付命令和 stdio。** 容器操作仍由 Supervisor 的本地 API 完成。

```mermaid
sequenceDiagram
    participant CLI as 设备 runsc · Go gRPC server
    participant AMS as Android AMS
    participant Sup as Supervisor · RunscEdge
    CLI->>CLI: 解析命令行、读取 bundle;用法错误直接退出
    CLI->>CLI: 监听 127.0.0.1 随机端口
    CLI->>AMS: 门铃：port + token
    AMS->>Sup: 唤起 SupervisorService
    Sup->>Sup: 等待就绪门
    Sup->>CLI: Attach(UpFrame 流)，metadata 带 token
    CLI->>CLI: 验证 token，再独占本次会话
    CLI-->>Sup: DownFrame.Start(结构化命令)
    par 标准输入
        CLI-->>Sup: DownFrame.stdin / stdin_eof
    and 标准输出
        Sup->>CLI: UpFrame.stdout / stderr
    end
    Sup->>CLI: 输出有界排空后 UpFrame.Exit(code)
    CLI->>CLI: 关闭会话，以 code 退出
```

## 服务方法

唯一源文件为顶层 proto 模块的 `proto/src/main/proto/rosetta/runsc/v1/runsc.proto`，保留 `RunscEdge.Attach` 的历史服务名与流方向。

| 项目 | 完整类型与含义 |
|---|---|
| 调用者 | Kotlin RunscEdge，gRPC client |
| 接收者 | Go runsc CLI，gRPC server |
| 请求参数 | `stream UpFrame`：Supervisor → CLI 的输出、退出和错误 |
| 返回结果 | `stream DownFrame`：CLI → Supervisor 的启动参数和输入 |
| gRPC metadata | `x-rosetta-token`：字符串，当前门铃生成的随机令牌；验证通过前不占会话、不发送命令 |
| 连接 | `127.0.0.1` 的明文 HTTP/2；只接一个通过验证的会话，不提供远程服务 |

门铃仍使用 SupervisorService 的 `rosetta.edge.port` 和 `rosetta.edge.token`。等待接入期限 90 秒，每 3 秒重响；命令开始后不套用这项启动期限。令牌用于匹配本次接入，不改变普通应用 UID 的安全边界。

## 消息字段

| 消息 | 字段 | Protobuf 类型 | 含义 |
|---|---|---|---|
| Start | command | oneof:Run、Exec、Kill、State/Delete/Pause/Resume(ContainerRef)、ListContainers、ListWorkers | CLI 解析后的命令;Supervisor 只按类型分派,不解析命令行 |
| Run | container_id / spec_json | string | 容器 ID 与 bundle 中 config.json 的原文(CLI 以 shell 用户读取) |
| Exec | container_id / argv | string / repeated string | 容器内命令;空格与空参数保留 |
| Kill | container_id / signal / all | string / int32 / bool | 信号数值(CLI 接受数字或名称,缺省 SIGTERM) |
| DownFrame | start | Start，oneof | 第一个返回消息，只发送一次 |
| DownFrame | stdin | bytes，oneof | 输入分块，保持原始字节 |
| DownFrame | stdin_eof | bool，oneof | 值为 true；关闭输入写端，输出流继续接收 |
| UpFrame | stdout | bytes，oneof | 输出分块 |
| UpFrame | stderr | bytes，oneof | 错误输出分块 |
| UpFrame | exit | Exit，oneof | 命令终态；在 stdio 有界排空后发送一次 |
| UpFrame | error | EdgeError，oneof | 命令失败说明；CLI 写 stderr，随后接收非零 Exit |
| Exit | code | int32 | CLI 退出码 |
| EdgeError | message | string | 可读错误说明 |

每个 Frame 的 oneof 只携带一种内容。全局旗标与上游 runsc 兼容:CLI 只解释 `--bundle`,其余旗标跳过;Start 不定义未消费的 env 参数或新的管理 RPC。`workers` 命令的 JSON 是 stdout 展示文本，按原始字节传递。

## 流与生命周期

```mermaid
flowchart LR
    Root[SupervisorService.lifecycleScope] --> Session[Attach 会话子任务]
    Session --> Input[stdin 泵 / EOF]
    Session --> Command[本地容器命令]
    Session --> Output[stdout / stderr 泵]
    Output --> Drain[有界排空后发送 Exit]
    Session --> Close[取消 / 断连：关闭流与管道]
    Close --> Cleanup[run 删除本次容器<br/>exec 终止本次进程]
```

Kotlin 使用 grpc-kotlin 协程存根与 OkHttp transport；会话、命令和泵均挂在 Service 的父 Job 下。单个发送通路使用有界队列和挂起发送，发送失败结束会话；不忽略 `trySend` 失败。stdio 沿用 16KiB 分块，避免把整段输出攒成一个消息。即使没有收到任何 stdin 数据，EOF 也关闭写端。

收到 Start 后，同时监听本次专用 ManagedChannel 的连接状态；连接离开 READY 时关闭管道并取消会话。这个通知不依赖响应 Flow 消费，避免 guest 不读 stdin、输入队列满时延迟发现 CLI 断连；不增加心跳或 RPC。

stdio 使用公开 SDK 的 AutoCloseInputStream/AutoCloseOutputStream 持有管道 FD，经 FileChannel 读写，在 `runInterruptible` 中响应父 Job 取消。FileChannel 支持线程中断并关闭对应通道；普通阻塞流仅套 `runInterruptible` 不具备同一保证。不设置非阻塞标志，不使用 poll、fcntl 或 JNA；guest 端保持原管道语义。

命令退出后，stdout/stderr 每个泵沿用 2 秒的有界排空；超时关闭读端并结束泵，避免后代仍持写端而无限等待 EOF。已排入发送队列的输出先于 Exit 发送，然后关闭流。断连或父作用域取消保留现有命令清理：`run` 删除本次容器，`exec` 终止本次 exec；查询命令只关闭会话。传输失败使用 gRPC 错误结束，CLI 返回非零，不伪造已收到 Exit。
