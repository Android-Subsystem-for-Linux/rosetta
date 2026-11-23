# Binder 方法与数据类型

[文档目录](../README.md) · [Kotlin ↔ Go](native-bindings.md) · [Executor 引导](executor-bootstrap.md) · [术语表](../guide/glossary.md)

**AIDL 只承载低频的管理与引导：容器管理、Worker 出生与连接、executor 引导。** guest 执行走原 systrap 共享内存，中断走[信号 pipe](executor-signals.md)，映射 FD 走 [D-Bus](executor-control.md)，持久缓存由执行端自己读写，都不经过 Binder。

## 接口与调用方向

```mermaid
flowchart TB
    UI["UI"] --> Sup["ISupervisor / IContainer / IExecSession"]
    CLI["Mac runsc · gRPC server"] <-->|"adb reverse / Attach"| Bridge["workers RunscEdgeProvider<br/>:supervisor"]
    Bridge --> Sup
    Sup --> WM["WorkerManager"]
    WM --> W["IWorker<br/>共同连接 / 自终止"]
    W --> C["WorkerConnection<br/>描述 + 标准业务Binder"]
    C --> S["ISentry"]
    C --> E["IExecutor"]
    S --> H["ISentryHost<br/>仅本 sentry 的子实例申请"]
```

| 接口 | 调用方向 | 方法与职责 |
|---|---|---|
| ISupervisor | UI/Provider/插件 → Supervisor | create/get/list 容器；`listPlatforms()` → `List<String>`；listWorkers → WorkerInfo[]；stopWorker(WorkerId)；`plugin(name)` → 同进程[插件](../workers/management.md#supervisor-插件)的 Binder |
| IContainer / IExecSession | 客户端 → Supervisor / sentry | start/exec、信号、暂停/恢复、`state()` → `ContainerState`、processes() → ProcessList、`memoryUsage(full)` → `MemoryUsage`、`stats()` → `ContainerStats`、[cgroup 控制](../runtime/kernel-capabilities.md#cgroup-控制)、[加入的网卡与路由](../runtime/kernel-capabilities.md#加入的网卡)、退出订阅和删除 |
| IWorker | 管理端 → WorkerService | connect() → WorkerConnection；oneway stop(expectedId：WorkerId) → void，匹配出生 ID 后关闭本实例，不等待会因进程退出丢失的回复 |
| ISentry | Supervisor → sentry 角色 | initialize(ISentryHost) → SentryState，一次；reconnectHost(ISentryHost) → SentryState；children() → SentryChildren；trimIdleExecutors()；进程和[内存](../runtime/memory.md#容器内存用量)快照；运行/exec/状态控制 |
| IExecutor | sentry / 管理端 → executor 角色 | attach(ExecutorBootstrap, memoryFD, controlFD, killFD) → ExecutorReady，一次；createThread(sysmsgId, interruptFD) → tid；startThread(sysmsgId) |
| ISentryHost | sentry → Supervisor | spawnAddressSpace(ExecutorBootstrap, memoryFD, controlFD, killFD) → ExecutorBinding；containerExited(exitCode) |
| GPU | 具体功能定义 | 专用角色接口，复用 IWorker 的共同生命周期 |

IWorker 只承载进程层的两个共同动作，不接受任意 role 字符串、JSON 命令或通用 execute。角色业务不堆入 IWorker；AIDL 不要求角色接口继承 IWorker。WorkerConnection 用共同传输结构携带业务 Binder，再由该 Factory.asInterface 适配专属接口；没有中央 endpoint 联合分支。Binder 底层序列化细节不成为业务命令入口。

```mermaid
sequenceDiagram
    participant S as Supervisor
    participant M as WorkerManager
    participant A as AMS
    participant W as WorkerService
    S->>M: 固定 WorkerLaunch + 角色初始化动作
    M->>M: 事务占组件、登记 worker 与角色
    M->>A: 绑定普通 Worker 组件
    A->>W: 首次 onBind(WorkerLaunch)
    W->>W: 冻结身份，只构造选定角色的 Kotlin 壳
    W-->>M: IWorker
    M->>W: connect()
    W-->>M: 固定描述与角色业务Binder
    M->>M: 核对出生，再在事务外引导该角色
    M->>M: 条件提交 READY
```

stop 放在共同 IWorker，不为每个角色复制进程退出协议；角色内部 close 为挂起函数，随后 WorkerService 终结自身。executor 的整进程退出不等待原生引擎 join，详见[最终退役](../workers/executor-pool.md#最终退役)。ISentry.stop 仍表示停止容器 Kernel 的业务动作，随后按 Worker 生命周期退役；它不是另一套组件回收接口。

executor 的 Sentry 绑定同时承担共享页回收前的死亡确认，管理停止不能提前释放它；原 Binder 死亡回调负责移除和解绑。等待期间不持有管理器锁或 Room 事务。

executor 只获得执行引导 FD、原 systrap 和 native D-Bus，不接收 ISupervisor、ISentryHost 或注册 Binder。WorkerService 向管理端提供自身 IWorker，不等于向 executor 交付其他 Worker 的管理能力。

OCI root/bind 由 Sentry 内的 decorfs 直接固定和挂载，不经过 Binder、挂载批次或独立文件进程。

Provider 维护共享绑定并在失效时按 SDK 规则重绑；FGS 由 Mac 按 gRPC 请求启动，见[启动握手](runsc-control.md)。RunscEdge 的 gRPC 方向与全部消息见[CLI 接入](runsc-grpc.md)。Kotlin ↔ Go 的直接参数、批量 PB 和 JSON 例外见[原生参数边界](native-bindings.md)；PB 的数字 FD 只在同进程 FFI 交接，跨 Binder 使用 ParcelFileDescriptor。

## 消息传输

AIDL 用 `Envelope<T>` 传递跨 Binder 的载荷，当前实际载荷都是生成的 Protobuf 消息。例如 `memoryUsage(full)` 返回 `Envelope<MemoryUsage>`，调用方通过 record 生成的 `payload()` 读取消息字段。类型上界只到 `Serializable`，`Envelope` 不含业务语义：消息的真实类型由 AIDL 的类型参数规定，结构与默认值由 `proto/` 中的 schema 定义，共用的 `CREATOR` 通过 `readSerializable()` 读回实际类型。跨 Binder 的载荷统一走这条通道，不为单次调用另加 parcelable 或手写 `Parcel` 读写。

`IContainer.cpuFeatures()` 和 `syscallCompatibility()` 返回 `Envelope<CpuFeatures>` 与 `Envelope<SyscallCompatibility>`。两项都可以在容器启动前查询。数据口径见 [CPU 特征与 syscall 表](runsc-grpc.md#cpu-特征与-syscall-表)。

`ISupervisor.createContainer()` 的 `ContainerParams` 可带 `bundlePath`。它是调用方已读取的配置所在的绝对目录，只作状态元数据，不用于 Android 挂载。可选的 `rootfs` 是 protobuf `Rootfs`，与 containerd `CreateTaskRequest.rootfs` 相同，描述由镜像层组成的根；给出时 spec 的 `root.path` 不使用，见[分层 rootfs](../runtime/rootfs.md#分层-rootfs)。`IContainer.state()` 返回 `ContainerState`，包含 `ContainerInfo`、可空的 `sentryPid` 与 `bundlePath`，以及从保存配置读取的 annotations；不调用 Sentry。`ISupervisor.listContainers()` 仍返回 `List<ContainerInfo>`，用于只需基本信息的列表。

`IContainer.createTrace()` 接收 `Envelope<TraceCreateRequest>`，`listTrace()` 返回 `Envelope<TraceSessionList>`；`traceMetadata()` 和 `streamTrace()` 返回由调用方关闭的 `SharedByteStream`。关闭流不删除会话，`deleteTrace()` 才结束会话。事件格式、Sentry 生命周期与丢弃规则见 [trace](runsc-grpc.md#trace)。

## 容器输出流

`IContainer.readFile()`、`dumpStacks()`、`profile()`、`metricMetadata()` 和 `exportMetrics()` 通过 AIDL 交付 `SharedByteStream`，由调用方读取和关闭。协议和 FD 所有权见 [共享内存字节流](shared-byte-stream.md)。

## 容器连接

`IContainer.connect(network, address)` 返回 Unix socket 的 `ParcelFileDescriptor`：`tcp` 是双向流，调用方用 `shutdown(SHUT_WR)` 发送 EOF 后仍可读取响应；`udp` 是 `SOCK_SEQPACKET`，每条消息一个报文。Sentry 持有另一端并从容器的初始网络命名空间连接 `address`，Supervisor 转交接收的 FD，关闭 FD 会回收转发。`redirect` 是反方向的转发。两者的行为与保存边界见[连接与转发](../runtime/kernel-capabilities.md#连接与转发)。

## 出生与连接

| 类型 | 字段与完整含义 |
|---|---|
| WorkerId | value：字符串，一次进程出生的唯一 ID |
| RoleKey | value：字符串，由 Role 实现声明的稳定 ID，不使用混淆类名 |
| WorkerLaunch | id：WorkerId；role：RoleKey；arguments：该角色的 Parcelable 值对象 |
| SentryRole.Arguments | containerId、specJson：字符串 |
| ExecutorRole.Arguments | ownerSentryId：WorkerId；nativeThreads：有符号 32 位整数 |
| WorkerDescription | launch：WorkerLaunch；instanceToken：固定出生字符串；pid/uid：有符号 32 位整数 |
| WorkerConnection | description：WorkerDescription；roleEndpoint：标准 Android Binder 接口引用 |
| WorkerRef | launch：WorkerLaunch；component：组件名字符串；service：IWorker 管理引用；instanceToken：固定出生字符串 |

RoleFactoryRegistry 按 RoleKey 查已缓存 Factory；在进程创建/连接边界匹配参数类型。框架内部处理标准 Binder 传输，Factory.asInterface 将它适配为专属 AIDL 类型；业务代码不进行 role 字符串/裸 Binder 命令分派。

固定描述和原 Binder 用于生命周期匹配；PID/UID/出生令牌不作为恶意同 UID 代码的安全凭证。arguments 不包含资源 FD、Binder 或原生指针，资源由角色接口交付。参数快照的存储只属于 Supervisor，不要求 Role 懂 Room。

## 角色资源与结果

Role 从 Context 取得 dataDir；ISentry.initialize 只接收 ISentryHost，不另传目录配置。decorfs 在同一 Sentry 中初始化共享存储，文件属性按真实 inode 共享，不含容器分区身份。

| 类型 | 字段 / 用途 |
|---|---|
| ExecutorBootstrap | configuration：原生成 ExecutorBootstrap PB 对象；只作 Parcelable 包装，不镜像消息字段；[全部字段与类型](executor-bootstrap.md) |
| ExecutorReady | metadata：原生成 ExecutorReady PB 对象；容量、PID/TID 在同源 schema 定义 |
| SentryState | 状态、退出码、已协商容量 |
| ProcessList | snapshot：原生成 ProcessList PB 对象，包含 guest 进程快照；[字段与生命周期](native-bindings.md#批量方法) |
| ExecutorBinding | worker：WorkerRef；service：IExecutor；ready：ExecutorReady |
| ExecutorSnapshot | binding：ExecutorBinding；usage：Active/Cleaning/Idle/Retiring |
| SentryChildren | executors：ExecutorSnapshot 数组 |
| WorkerInfo | id：WorkerId；role：RoleKey；component/状态/归属摘要；可空 executor usage |

ExecutorRole 从 Context 读取 dataDir，在本进程 UniFFI 初始化时直接传给执行端；它不进入 WorkerLaunch、ExecutorBootstrap PB 或 Binder 资源参数。

出生线程配置固定，专属 Bootstrap 不重配。createThread/startThread 的 sysmsgId 传输为有符号 64 位整数，取值限原无符号 32 位共享栈 ID；createThread 返回有符号 32 位 TID，startThread 返回 void。memory/control/kill/interrupt 均为 ParcelFileDescriptor。信号 FD 的绑定和所有权见[执行端信号](executor-signals.md)。

绑定与快照仍是当前容器业务契约，新增角色可有自己的专属接口/返回值；共同 WorkerConnection 无需添加它的分支。usage 按需查询，不逐次写 Room，不参加出生与认养授权。FD/Binder 不入启动快照或 DB，不传原生堆指针。
