# runsc 参数、stdio 与取消

[接入架构](runsc-grpc.md) · [启动与控制接口](runsc-control.md) · [术语表](../guide/glossary.md)

**前台命令的标准输入输出由 Mac 持有；gRPC 保持二进制字节，Exit 消息决定 CLI 退出码。** 分离模式的 stdio 与容器生命周期见[命令与路径](runsc-grpc.md#命令与路径)。Provider 的同步回执不等待 guest 运行结束。

## 流与业务帧

单一源为 `contracts/proto/rosetta/runsc/runsc.proto`。服务保持 `RunscEdge.Attach(stream UpFrame) returns (stream DownFrame)`：Android 侧 `DevToolsRole`（`:workerN`）是 gRPC client，Mac 是 server，连接经 adb reverse 到 Mac loopback。

| 消息 | 字段 | 完整类型 | 含义 |
|---|---|---|---|
| DownFrame | start | `Start`，oneof | 首个业务帧；唯一命令分派来源及完整结构化参数 |
| DownFrame | stdin | Protobuf `bytes`，oneof | 原始输入分块 |
| DownFrame | stdin_eof | Protobuf `bool`，oneof | 必须为 true；关闭输入，继续接收输出 |
| UpFrame | stdout / stderr | Protobuf `bytes`，oneof | 各自的原始输出分块 |
| UpFrame | stdout_eof | Protobuf `bool`，oneof | TCP 转发中必须为 true。Mac 关闭连接写端，继续发送客户端的输入 |
| UpFrame | error | `EdgeError`，oneof | message 为 Protobuf string，可读错误；随后必须非零退出 |
| UpFrame | exit | `Exit`，oneof | code 为 Protobuf int32；有界排空后发送一次 |

认证 metadata 为 `x-rosetta-token`。`DevToolsProvider` 同步完成 `SupervisorService` 绑定与 `DevToolsRole` 派发后，由 `DevToolsRole` 建立认证流并发送 `SupervisorConnected`，Mac 确认后下发 `Start`（见[启动握手](runsc-control.md#grpc-启动消息)）。启动阶段的 EdgeError / Exit 同样有效；业务 Start 后不再接受启动控制消息。空帧、重复/提前 Start、乱序及未知值报错。

### `Start` 参数

| CLI 命令 | Start 的 oneof 字段 | 参数与完整类型 |
|---|---|---|
| run、do、sandboxexec | `run`（`Run`） | `container` 为 `ContainerConfig`，`detach` 为 bool。除 `run` 外，由 Mac 生成 ID 和 OCI 配置，不传 bundle 路径；`sandboxexec` 分离启动，`do` 在前台执行 |
| create | `create`（`ContainerConfig`） | `container_id`、`spec_json` 为字符串，`bundle_path` 为可选的 Mac 绝对路径 |
| start | start_container：`ContainerRef` | container_id：Protobuf string |
| exec | `exec`（`Exec`） | `container_id` 和共用的 `ExecRequest`，CLI 填其中的 `overrides`（`argv`、`cwd`、`env`），保留空格和空参数 |
| trace | `trace`（`Trace`） | `container_id` 和单个操作；创建请求使用 `TraceCreateRequest`。事件流格式见 [trace](runsc-grpc.md#trace) |
| port-forward | `port_forward`（`PortForward`） | `container_id` 和 guest TCP `port`。监听地址及 `--stream` 路径留在 Mac |
| kill | kill：`Kill` | container_id：Protobuf string；signal：Protobuf int32，Linux 编号；all：Protobuf bool |
| checkpoint | checkpoint：`Checkpoint` | container_id：Protobuf string；image_path：Protobuf string，Android 目录；leave_running：Protobuf bool |
| restore | `restore`（`Restore`） | `container`、`detach` 与 run 相同；`image_path` 是 Android 目录 |
| state/delete/pause/resume/wait | 各自同名字段：`ContainerRef` | container_id：Protobuf string |
| ps | ps：`Ps` | container_id：Protobuf string；format：Ps.Format，TABLE 或 JSON，未指定/未知枚举报错 |
| usage | memory_usage：`MemoryUsageRequest` | container_id：Protobuf string；full：Protobuf bool |
| read-control | read_control：`CgroupControlRef` | container_id、controller、path、name 均为 Protobuf string |
| write-control | write_control：`CgroupControlWrite` | file：`CgroupControlRef`；value：Protobuf string |
| update | update_pids_limit：`UpdatePidsLimit` | container_id：Protobuf string；limit：正 int64 |
| read | read_file：`ReadFile` | container_id、path：Protobuf string；offset、size：非负 int64 |
| debug | debug：`Debug` | container_id：Protobuf string；stacks、ps：bool；log_level：可选 int32 |
| profile | `profile`（`Profile`） | `container_id` 和 `ProfileRequest`。`--output` 由 Mac 处理 |
| metric-metadata | `metric_metadata`（`ContainerRef`） | `container_id` |
| export-metrics | `export_metrics`（`ExportMetrics`） | `container_id`、`prefix` 和 `filter` |
| cpu-features | `cpu_features`（`CpuFeaturesRequest`） | `container_id` 和 `bitmask` |
| help syscalls | `syscalls`（`SyscallsRequest`） | `container_id`、`os`、`arch` 和 `format`。`--filename` 由 Mac 处理 |
| events | events：`Events` | container_id：Protobuf string；stats：Protobuf bool，单次采样；interval_seconds：正 int32 |
| list | list_containers：`ListContainers` | format：`ListContainers.Format`，TEXT、JSON 或 IDS；未指定或未知枚举报错 |
| features | features：`FeaturesRequest` | 无字段 |
| help platforms | list_platforms：`ListPlatforms` | 无字段 |

命令与参数只传一次，随后只有 stdin/EOF。gRPC 统一承载命令、参数和结果，不将 OCI 或 argv 放进 shell/Bundle 引导调用，不维护第二套命令契约。OCI 原文是既定 JSON 例外。

## 作用域与 FD 所有权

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

`DevToolsProvider` 没有 Service `lifecycleScope`，仅在 `:devtools` 进程维护极薄的 `SupervisorConnector` 与 `IDevTools` 缓存，返回 `AttachResult` 后不遗留后台任务；全部活跃 CLI 会话、命令与 stdio 管道运行在 `:workerN` 的 `DevToolsRole` 内，作为 `WorkerService.lifecycleScope` 下的 `SupervisorJob` 子作用域受 `SupervisorService` 的 `BIND_IMPORTANT` 生命周期托管，既避免 Cached App Freezer 冻结，也不访问 Supervisor 的私有 Scope。进程被杀不保证 Java finally 执行。

| 资源 | 所有者与交接 |
|---|---|
| stdin 写端、stdout/stderr 读端 | 会话持有；EOF、取消或完成时关闭一次 |
| 交给 start/restore/exec 的 PFD | AIDL 调用层持有到调用返回，finally 关闭本层引用；接收方保留自己取得的引用 |
| gRPC channel / 有界队列 | 当前会话；结束即关闭，不建立心跳或额外查询 RPC |
| 前台 run / restore 创建的容器 | 成功创建后立即登记在当前任务；正常完成/断连清理时删除本次容器 |
| create / start / run --detach / restore --detach 的容器 | create 成功或分离启动/恢复成功后由 Supervisor 保留，不随 CLI 流结束删除；分离 run/restore 失败时删除本次容器 |
| 分离启动/恢复的 stdio | 命令层不建立 FD，以三路 null 调用 start/restore；Sentry 自建管道，见[命令与路径](runsc-grpc.md#命令与路径) |
| exec 会话 | 完成即释放；取消/断连时只终止本次未完成 exec，不删除容器 |
| wait 订阅 | 忽略 stdin，不建立 stdio FD；完成或取消时解除退出监听，不发送信号或删除目标容器 |
| read、debug 栈、profile、metric-metadata、export-metrics | 将 [SharedByteStream](shared-byte-stream.md) 的字节转为 stdout 帧。CLI 取消时关闭流 |
| port-forward socket | 会话持有容器 AIDL 交付的双向 FD。`stdin_eof` 关闭 Android socket 写端，`stdout_eof` 关闭 Mac socket 写端。会话完成或取消时关闭 FD |
| 查询/信号操作 | 不取得目标容器的生命周期 |

阻塞/I/O 类 Binder 调用通过 `AsyncReply` 以非阻塞协程交接执行并向远端穿透取消，Mutex 只保护短时会话状态，不包 RPC 或等待。进入挂起领域后不嵌套 runBlocking。取消不代表远端操作未开始或无副作用；存活接入对象记录已取得的资源并在 finally 清理，不自动重放业务操作。

## 流量、结束与故障

前台 stdio 使用 16KiB 分块、有界队列和挂起背压。公开 SDK AutoCloseInputStream/AutoCloseOutputStream 持有 FD，经 FileChannel 在 `runInterruptible` 中读写，使取消能中断并关闭通道。

TCP 转发发送 `stdout_eof` 后，通过 `DevToolsRole` 进程的 `QueuedWork` `MessageQueue` 接收 Android 的挂断事件。会话取消时先注销监听，再关闭 FD。

命令退出后，stdout/stderr 各最多排空 2 秒；超时关闭读端，避免后代持写端时永久等待。已入队输出先于 Exit 发送。没有任何 stdin 数据时 EOF 仍关闭写端。阻塞输入不能阻止发现连接死亡：会话独立观察专用 channel 的状态，失败时结束管道子任务。

CLI 只有收到合法 Exit 才使用其中的退出码；缺失 Exit、提前 EOF、协议错误或 ADB 断开均非零退出。Supervisor Binder 失效结束当前会话，不重试命令。接入所在进程被 SIGKILL 时不能保证主动删除已创建容器，仍由 Supervisor 的既有持久身份/恢复契约管理，不新增 CLI 恢复系统。

宿主 CLI 被 SIGKILL 时无法执行 finally，adbd 中的 reverse 不保证自动消失。测试运行器超时后先发 SIGTERM，让 CLI 关闭本次流和隧道；有界收尾仍不退出才 SIGKILL，结果始终记为超时，不将收尾改为通过。它只释放本次拥有的映射，不使用 remove-all。
