# Binder 方法与数据类型

[文档目录](../README.md)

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
    C --> G["IGofer"]
    C --> E["IExecutor"]
    S --> H["ISentryHost<br/>仅本 sentry 的子实例申请"]
```

| 接口 | 调用方向 | 方法与职责 |
|---|---|---|
| ISupervisor | UI/Provider → Supervisor | create/get/list 容器；listWorkers → WorkerInfo[]；stopWorker(WorkerId) |
| IContainer / IExecSession | 客户端 → Supervisor / sentry | start/exec、信号、暂停/恢复、状态、退出订阅和删除 |
| IWorker | 管理端 → WorkerService | connect() → WorkerConnection；oneway stop(expectedId：WorkerId) → void，匹配出生ID后关闭本实例，不等待会因进程退出丢失的回复 |
| ISentry | Supervisor → sentry 角色 | initialize(ISentryHost) → SentryState，一次；reconnectHost(ISentryHost) → SentryState；children() → SentryChildren；trimIdleExecutors()；原运行/exec/状态控制；releaseGofer(WorkerId) |
| IGofer | sentry / 管理端 → gofer 角色 | attachMounts(in byte[] request) → MountDelivery，一次；请求为 MountBatchRequest PB，结果为 MountBatchMetadata 对象 + PFD[] |
| IExecutor | sentry / 管理端 → executor 角色 | attach(ExecutorBootstrap, memoryFD, controlFD, killFD) → ExecutorReady，一次；createThread(sysmsgId, interruptFD) → tid；startThread(sysmsgId) |
| ISentryHost | sentry → Supervisor | spawnGofer() → GoferBinding；spawnAddressSpace(ExecutorBootstrap, memoryFD, controlFD, killFD) → ExecutorBinding；containerExited(exitCode) |
| GPU | 具体功能定义 | 专用角色接口，复用 IWorker 的共同生命周期 |

IWorker 只承载进程层的两个共同动作，不接受任意 role 字符串、JSON 命令或通用 execute。角色业务不堆入 IWorker；AIDL 不要求角色接口继承 IWorker。WorkerConnection用共同传输结构携带业务Binder，再由该Factory.asInterface适配专属接口；没有中央endpoint联合分支。Binder底层序列化细节不成为业务命令入口。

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

ISentry.releaseGofer 是同步 void 管理方法，返回前完成该 gofer 的所有者绑定释放，管理端继续保留重要绑定直到死亡。executor 的 Sentry 绑定同时承担共享页回收前的死亡确认，管理停止不能提前释放它；原 Binder 死亡回调负责移除和解绑。等待期间不持有管理器锁或 Room 事务。

executor 只获得执行引导 FD、原 systrap 和 native D-Bus，不接收 ISupervisor、ISentryHost 或注册 Binder。WorkerService 向管理端提供自身 IWorker，不等于向 executor 交付其他 Worker 的管理能力。

gofer 一次 attachMounts 交付原 LISAFS 文件源；无数据库引导或元数据 RPC。文件属性由两侧同源 FileBackend 在实际文件操作层访问同一 DB。AIDL 只负责低频管理/引导；执行使用原 systrap，信号使用绑定原身份的 pipe，映射 FD 交付使用 native D-Bus。缓存后台直接读写 App 共享文件，不经过 Binder 或 Go。没有内存后端选择接口或 probe AIDL。

Provider 维护共享绑定并在失效时按 SDK 规则重绑；FGS 由 Mac 按 gRPC 请求启动，见[启动握手](runsc-control.md)。AIDL 方法保持现有集合。RunscEdge 的 gRPC 方向与全部消息见[CLI 接入](runsc-grpc.md)。Kotlin ↔ Go 的直接参数、批量 PB 和 JSON 例外见[原生参数边界](native-bindings.md)；PB 的数字 FD 只在同进程 FFI 交接，跨 Binder 使用 ParcelFileDescriptor。

## 出生与连接

| 类型 | 字段与完整含义 |
|---|---|
| WorkerId | value：字符串，一次进程出生的唯一ID |
| RoleKey | value：字符串，由Role实现声明的稳定ID，不使用混淆类名 |
| WorkerLaunch | id：WorkerId；role：RoleKey；arguments：该角色的Parcelable值对象 |
| SentryRole.Arguments | containerId、specJson：字符串 |
| GoferRole.Arguments | ownerSentryId：WorkerId；不含文件属性分区参数 |
| ExecutorRole.Arguments | ownerSentryId：WorkerId；nativeThreads：有符号32位整数 |
| WorkerDescription | launch：WorkerLaunch；instanceToken：固定出生字符串；pid/uid：有符号32位整数 |
| WorkerConnection | description：WorkerDescription；roleEndpoint：标准Android Binder接口引用 |
| WorkerRef | launch：WorkerLaunch；component：组件名字符串；service：IWorker管理引用；instanceToken：固定出生字符串 |

RoleFactoryRegistry按RoleKey查已缓存Factory；在进程创建/连接边界匹配参数类型。框架内部处理标准Binder传输，Factory.asInterface将它适配为专属AIDL类型；业务代码不进行role字符串/裸Binder命令分派。

固定描述和原Binder用于生命周期匹配；PID/UID/出生令牌不作为恶意同UID代码的安全凭证。arguments不包含资源FD、Binder或原生指针，资源由角色接口交付。参数快照的存储只属于Supervisor，不要求Role懂Room。

## 角色资源与结果

Role 从 Context 取得 dataDir；ISentry.initialize 只接收 ISentryHost，不另传目录配置或 SentryBootstrap。文件属性按真实 inode 共享，Gofer 的出生参数不含文件属性分区身份。全部调用方同次构建修改，无旧签名兼容。

| 类型 | 字段 / 用途 |
|---|---|
| ExecutorBootstrap | configuration：原生成 ExecutorBootstrap PB 对象；只作 Parcelable 包装，不镜像消息字段；[全部字段与类型](executor-bootstrap.md) |
| ExecutorReady | metadata：原生成 ExecutorReady PB 对象；容量、PID/TID 在同源 schema 定义 |
| MountDelivery | metadata：生成的 MountBatchMetadata；descriptors：ParcelFileDescriptor 数组，按请求源顺序一一对应；Parcelize 使用 PB 的 java.io.Serializable 支持，业务字段仅在顶层 proto 定义 |
| SentryState | 状态、退出码、已协商容量；无MemoryBackend |
| GoferBinding | worker：WorkerRef；service：IGofer；唯一子引用 |
| ExecutorBinding | worker：WorkerRef；service：IExecutor；ready：ExecutorReady |
| ExecutorSnapshot | binding：ExecutorBinding；usage：Active/Cleaning/Idle/Retiring |
| SentryChildren | gofer：可空GoferBinding；executors：ExecutorSnapshot数组 |
| WorkerInfo | id：WorkerId；role：RoleKey；component/状态/归属摘要；可空executor usage |

ExecutorRole 从 Context 读取 dataDir，在本进程 UniFFI 初始化时直接传给 Rust。缓存路径不进入 WorkerLaunch、ExecutorBootstrap PB 或 Binder 资源参数。

出生线程配置固定，专属Bootstrap不重配。createThread/startThread的sysmsgId传输为有符号64位整数，取值限原无符号32位共享栈ID；createThread返回有符号32位TID，startThread返回void。memory/control/kill/interrupt均为ParcelFileDescriptor。信号 FD 的绑定和所有权见[执行端信号](executor-signals.md)。

绑定与快照仍是当前容器业务契约，新增角色可有自己的专属接口/返回值；共同WorkerConnection无需添加它的分支。usage按需查询，不逐次写Room，不参加出生与认养授权。FD/Binder不入启动快照或DB，不传原生堆指针。
