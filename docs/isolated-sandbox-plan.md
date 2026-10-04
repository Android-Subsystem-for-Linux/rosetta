# 隔离改造完整方案（Review 版）

日期：2026-10-02。

状态：2026-10-03 用户明确要求“把 isolated-sandbox-plan.md 也一块做了再跑 baseline”，已纳入本次整体实施。主线和本专项完成后统一跑 baseline，不再先跑非 isolated 的完整 baseline。本专项统一进程分类、引入 isolated Sandbox、调整跨 UID 接线，并把磁盘缓存收敛到 Supervisor。

实施记录（2026-10-03）：注解已增加 isolated 参数；KSP 收集所有轮次的进程组，在 finish 一次输出 Manifest，拒绝组件、输出文件和实际展开后的进程名冲突。两个检查验证 System 128/Sandbox 512 的合并、隔离标志、exported=false、无第二个 FGS 及冲突拒绝；应用编译通过。当前产品仍是旧组，尚未切换两类 Service，不把生成器检查称为 isolated 运行通过。接下来收敛 ISystem/ISandbox、Binder 真实身份、控制端点及 Supervisor 缓存接线。

按用户明确的结构约定，进程组描述、冲突检查和 Manifest 构造均位于 RosettaProcessProcessor 内部；不保留 ProcessManifest.kt 或非工具性质的顶层函数。两项生成检查与应用编译已在归并后再次通过。

控制传输实施记录：依赖锁定 godbus v5.2.2、zbus 5.19.0（async-io/p2p）；Go 的 control.Client 接管预连接端点，执行 EXTERNAL Auth，不调用 Hello、不写空 destination，使用库的 serial/reply 匹配，限制 32 个未决请求并保留原始整数与 errno。宿主及 Android arm64 包编译、Rust 宿主依赖检查、arm64 应用/诊断 APK 联合构建通过。macOS 直接构建 Android 专用 probe 失败，不计为通过；实际 Android 构建通过。Rust 服务端和 Binder FD/实例接线尚未完成，Go↔Rust 互操作、跨 UID 授权及异常背压仍需执行验证。

随后在 runtime::sys 内实现 ControlServer/SandboxControl，检查端点创建 UID、只允许 EXTERNAL、五秒握手期限及本 PID 的原始 tgkill。Android arm64 的真实 Go/Rust 两进程 socketpair 检查通过：成功及 SIGCHLD、ESRCH、错误 tgid/信号的 EINVAL、64 并发、取消、断线和错误创建 UID 拒绝。使用同一产品 ControlServer；没有 daemon、路径 socket 或新共享线格式。证据为 isolated/control-interop-run-final.log，且原生 APK 与两个检查 ELF 均成功编译。此时两进程仍同属 shell UID，不能据此宣称 isolated 跨 UID/Binder 实例授权已通过；服务/Engine 生命周期接线和实际 isolated 验证继续实施。

2026-10-04 接续实施：两组 Service 和 ISystem/ISandbox 已接通；Supervisor 在 Binder 入向登记真实 UID/PID/instanceId，并在恢复中核对不可变实例。Rust 控制服务纳入 Engine 生命周期，Go 代理同时覆盖 NotifyInterrupt 和 interruptStub 的实际宿主调用，线程优先级在 Sandbox 原生线程本地设置。缓存为两个类型化 CacheKey FD 方法，路径与治理留在 Supervisor，Rust 只编解码和读写已授权 FD。真实 isolated UID 下的 Exec、Pause/Resume、fork/wait4、35 秒无门铃后的 Supervisor 认养及部分死亡清理已通过。源码映射的宿主 EXEC 权限与正常停止次序已据失败日志修复。权限/FD 授权全矩阵、未响应停止、API 26、完整缓存治理、性能、baseline 和长稳仍未完成。精确版本、产物哈希及证据见 [接续记录](dbt-continuation.md) 和 [原始需求对账](dbt-requirements.md)。

## 1. 已确定的设计

| 项目 | 决定 |
|---|---|
| 管理者 | **Supervisor**，唯一 FGS |
| 受信任内核组件 | **System**，Sentry、Gofer 等共享 128 个非 isolated 组件槽 |
| guest 执行端 | **Sandbox**，512 个 isolated 组件槽，只承载 a64shim 和 guest |
| 组件分配 | 仅 Kotlin 理解槽位，按需启动，不预加载进程 |
| guest 执行 | 保留主线 DBT、安全点、地址平移和任务与原生线程解绑调度 |
| syscall／现场协议 | 保留上游 systrap 共享布局和调度协议 |
| 跨 UID 信号 | 传递原始 `tgkill(tgid, tid, signo)` 参数，由 Sandbox 本地代办 |
| 信号控制传输 | Go `github.com/godbus/dbus/v5` ↔ Rust `zbus`，D-Bus P2P，预连接 `SOCK_STREAM` socketpair |
| 磁盘缓存 | Supervisor 统一管理，按 key 提供读 FD、写管道 FD |
| 缓存 API | 两个方法，无 COW、无缓存对象、无显式提交 |
| Sandbox 路径权限 | 不交付 dataDir、cacheDir 或宿主文件路径 |

isolated Service 使用独立身份，不继承应用权限；System 拥有应用本身的权限，仍受 Android 应用沙箱约束。[Android Service 文档](https://developer.android.com/guide/topics/manifest/service-element)

**128／512 表示可分配组件数，不承诺设备能同时维持这么多进程。**

## 2. 架构图

### 2.1 进程、管理与数据路径

```mermaid
flowchart TB
    Client["UI / runsc"] -->|"授权管理入口"| Sup

    subgraph Trusted["受信任侧 · 应用 UID"]
        Sup["Supervisor<br/>唯一 FGS<br/>编排、台账、缓存管理"]
        Sentry["System：Sentry<br/>gVisor 内核与 systrap 调度"]
        Gofer["System：Gofer<br/>宿主文件服务"]
        Disk["应用私有目录<br/>缓存持久化与统一淘汰"]

        Sup --> Disk
        Sup -->|"管理 Binder"| Sentry
        Sup -->|"管理 Binder"| Gofer
        Sentry <-->|文件服务| Gofer
    end

    subgraph Isolated["isolated UID · 不受信任侧"]
        Sandbox["Sandbox Service<br/>薄 Kotlin 接口"]
        Engine["Rust a64shim<br/>DBT、内存、信号、线程调度"]
        Guest["guest 指令"]
        Sandbox <-->|UniFFI 同进程调用| Engine
        Engine --> Guest
    end

    Sup <-->|"启动／管理 Binder<br/>缓存 FD 申请"| Sandbox
    Sentry <-->|"共享队列、现场、futex<br/>有序映射 FD 通道"| Engine
    Sentry -->|"预连接 D-Bus P2P<br/>tgkill 代理请求"| Engine
```

引用关系明确为：

- Supervisor 持有 System、Sandbox 的管理 Binder。
- Sentry 持有其 Sandbox 控制对象及原生通信端点。
- Sandbox 在初始化时取得 Supervisor 的受限宿主 Binder，调用缓存方法。
- Sandbox 不取得 Sentry、Gofer 的管理 Binder。
- Go／Rust 对象仍留在创建它们的进程；Binder 传递远程接口引用和数据。

### 2.2 AMS 生命周期绑定

```mermaid
flowchart TB
    Sup["Supervisor · FGS"]
    S["System：Sentry"]
    G["System：Gofer"]
    B["Sandbox"]

    Sup -.重要 Service 绑定.-> S
    Sup -.重要 Service 绑定.-> G
    Sup -.重要 Service 绑定.-> B
    S -.已有的子进程保留绑定.-> G
    S -.已有的子进程保留绑定.-> B
```

这些是实际的 `ServiceConnection`。Binder 对象引用本身不能替代 AMS 绑定。

统一登记每条绑定的持有者。正常运行保持重要绑定；拆除时撤销全部绑定；Supervisor 更替时，System 已有的子进程绑定继续保留。`BIND_IMPORTANT` 用于提高被绑定进程的重要性，但不保证进程永远不会被系统回收。[Android Context 文档](https://developer.android.com/reference/android/content/Context#BIND_IMPORTANT)

## 3. 命名与 KSP

### 正式命名

代码、日志、管理面和中文文档统一使用：

- `SupervisorService`
- `SystemService`
- `SandboxService`

System 的角色为 `Sentry`、`Gofer`，以后可扩展其他内核组件。Sandbox 只有 a64shim 一种用途，不再需要通用角色分派。

上游的 `sysmsgThread`、`ThreadContext` 等协议术语保留。

### 注解

```kotlin
@RosettaProcess(
    count = 128,
    name = "system",
    isolated = false,
)
abstract class SystemService

@RosettaProcess(
    count = 512,
    name = "sandbox",
    isolated = true,
)
abstract class SandboxService
```

KSP 改动：

1. 增加 `isolated` 参数。
2. 生成独立的 System、Sandbox 组件索引表。
3. 所有进程组汇总后，一次生成完整 Manifest。
4. 检查组件名、进程名前缀和生成文件冲突。
5. 两组生成组件均 `exported=false`。
6. Supervisor 保持唯一 FGS。

**当前处理器逐组写同一个 Manifest，会被后一次覆盖，这项必须修复。**

Go 保存进程类别、角色、身份和宿主返回的不透明绑定标识；不解析组件槽号。

## 4. AIDL 与语言职责

### 接口收敛

| 接口 | 职责 |
|---|---|
| `ISupervisor` | 授权管理操作、缓存两个方法 |
| `ISystem` | System 身份、初始化、生命周期和内核角色入口 |
| `ISentry`／`IGofer` | 各自已有的内核业务操作 |
| `ISandbox` | Sandbox 初始化、原生线程创建／启动、停止 |
| 现有容器／执行会话接口 | 保留其业务职责，去掉重复进程管理逻辑 |

将当前通用执行端壳和地址空间角色接口收敛为 `ISandbox`。Sandbox 不再需要 `role()`。

不新增缓存服务或每个 key 的缓存 Binder 对象。缓存方法加入现有 Supervisor 接口。

### 权限

Supervisor 服务端逐方法鉴权：

- 授权 UI／runsc 和可信 System 可以调用管理操作。
- 已登记 Sandbox 只能调用获准的宿主方法，例如缓存。
- 不能靠“客户端包装只暴露缓存方法”限制底层 Binder。

### Go／Kotlin／Rust

| 层 | 职责 |
|---|---|
| Kotlin | Android Service、Binder、组件槽位、实际绑定、FD 所有权交接、调用者身份采集 |
| Go | Supervisor 编排和台账、缓存存储策略、Sentry／Gofer 业务 |
| Rust | Sandbox 执行线程、DBT、映射、信号、原生通信及缓存编解码 |

Sandbox 保持薄 Kotlin 层，不初始化 Go 内核运行时。原生 FFI 边界继续通过现有生成工具维护。

## 5. 身份、初始化与跨 UID FD 接线

### 初始化顺序

1. Supervisor 分配对应类别的组件，建立重要绑定。
2. 完成实例身份和运行代际登记。
3. Binder 入向注册时，可信端记录驱动提供的调用 UID、PID。
4. 通过现有初始化握手交付配置、FD 和受限宿主 Binder。
5. Sandbox 的 Rust 初始化成功后返回实际容量和原生线程信息。

不能把 Sandbox 自报的 UID 当成授权依据。身份采集必须在 Binder 入向线程上完成，再传给 Go 决策层。

Sandbox 不接收：

- dataDir／cacheDir；
- OCI 配置全文；
- Gofer 接口；
- 任意宿主文件路径；
- Android 组件槽号。

### FD 通道

现有“对端 UID 必须等于自身 UID”的判断改为：

- 核对已授权的可信端身份；
- 通道与具体 Sandbox 实例绑定；
- FD 所有权和失败自动关闭规则保留。

`socketpair` 的 `SO_PEERCRED` 反映创建时身份，不能用它推断端点传递后的持有者身份。Binder 身份登记与通道授权需要配合使用。

映射 FD 通道继续保持有序 `SCM_RIGHTS`，不为每次 MapFile 增加 Binder 调用。

tgkill 控制通道另外创建一对 `SOCK_STREAM` socketpair。控制端点的 FD 沿用现有 `ParcelFileDescriptor` 初始化交付、dup／detach 和失败关闭规则；改变的是其上运行的协议，不需要路径 socket、监听地址或 `connect`／`accept`。中间转交副本用完关闭，避免残留副本延迟 EOF／HUP。映射通道和控制通道各自只有一个读取者，不能让 D-Bus 与原来的裸消息解析器同时读取同一端点。

## 6. tgkill 代理：最小宿主接缝

### 保留原始语义

Sentry 继续使用原版逻辑：

```text
设置 Context.Interrupt
→ 读取 ThreadID
→ 查 sysmsgThreads
→ 得到 tgid、tid、signo
```

只替换最后的宿主调用：

```text
System 发出原始 tgkill 参数
    ↓
Sandbox Rust 控制线程接收
    ↓
执行本进程 tgkill(tgid, tid, signo)
    ↓
回传实际结果
```

**不增加 context 重定位，不重新选择 TID。**

### 传输

采用 **D-Bus peer-to-peer（P2P）控制连接**，Go 使用 `github.com/godbus/dbus/v5`，Rust 使用 `zbus`。库负责消息编码、分帧、serial／reply-serial、并发请求与回复匹配；应用不再维护 `requestId`、待回复 map 或自定义线格式。底层仍是专用的预连接端点：

```text
socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC)
    System Go 客户端端点 ←→ Sandbox Rust 服务端端点
```

不启动 dbus-daemon，不连接桌面的 system/session bus，不依赖 `DBUS_*` 环境变量，不调用总线 `Hello`／`RequestName`，不增加 Sandbox 的目录访问。D-Bus 的流式 framing 由库处理；不能继续用 `SOCK_SEQPACKET` 套接字让流式解码器分段读取包。[zbus P2P 与预连接示例](https://z-galaxy.github.io/zbus/connection.html)、[Builder API](https://docs.rs/zbus/latest/zbus/connection/struct.Builder.html)

#### 库接线与初始化

1. System 创建 socketpair，并保留 Go 客户端一端。另一端按 §5 的既有 Binder FD 路径交付给已登记 Sandbox，连接绑定其实际实例及运行代际。
2. Go 把自身端点转换为 `net.Conn`，通过 `dbus.NewConn` 包装，显式执行 `Auth`；不使用会自动调用 `Hello` 的 `Connect`／`ConnectSystemBus`。`net.FileConn` 会复制 FD，转换后关闭原 `os.File`，由 D-Bus 连接持有复制后的端点。[godbus 连接与请求跟踪源码](https://github.com/godbus/dbus/blob/master/conn.go)、[Go net.FileConn](https://pkg.go.dev/net#FileConn)
3. Rust 接管自身 FD，转换为 `std::os::unix::net::UnixStream`，使用 `Builder::async_io_unix_stream(stream).server(guid)?.p2p().serve_at(path, control)?.build().await`。启用 `p2p` 与所选 `async-io` 特性，GUID 按连接生成；接口在握手完成前登记。zbus 的 I/O executor 持续运行，控制方法在原生控制任务执行，不进入 guest 线程或等待 mmap 锁。
4. 服务端启动握手与客户端 `Auth` 必须并行推进。不能在同步初始化 Binder 调用中等服务端握手结束，而让 System 等 Binder 返回后才发起 `Auth`。握手超时或失败关闭连接；双方确认接口就绪后才允许进入执行阶段。

认证方向固定为 **System 客户端 → Sandbox 服务端**。默认只启用 `EXTERNAL`：Go 使用自己的实际 UID，Rust 在构建连接前核对端点记录的可信应用 UID，并结合 Binder 已登记的实例身份。socketpair 由 System 创建且客户端端点始终留在 System，创建时的 UID 在这一方向上与客户端 UID一致；它仍不能证明转交后的 Sandbox PID／UID。D-Bus 的 GUID、sender/destination 名称和消息体自报身份都不替代 Binder 授权。不尝试 cookie 文件认证，也不静默回退匿名认证。[zbus 认证处理](https://github.com/dbus2/zbus/blob/main/zbus/src/connection/handshake/server.rs)、[unix(7) 凭据语义](https://man7.org/linux/man-pages/man7/unix.7.html)

#### 控制方法

固定对象路径与版本化接口，例如：

```text
path      = /com/github/rosetta/Sandbox
interface = com.github.rosetta.SandboxControl1
Tgkill(tgid: int32, tid: int32, signo: int32) -> errno: int32
```

- `errno=0` 表示实际调用成功，其他值为正的 Linux errno；Go 按原调用约定还原错误。格式、接口或连接错误使用 D-Bus／库错误，不能混成成功。
- Go 侧封装类型化 `Tgkill`，由 godbus 跟踪调用。P2P 可以省略 `DESTINATION`；若用 `Conn.SendWithContext` 构造这个标准方法消息，仍由库分配 serial 和匹配回复。不要直接使用 `Object("", path)` 发送空 destination 字符串，因为 godbus 的 Object 会实际写入该字段；需要采用省略字段的薄封装或核对兼容的合法 peer destination。
- `requestId` 不进入业务参数。D-Bus 协议本身仍有 serial／reply-serial，其生命周期由库管理。[D-Bus 消息头规范](https://dbus.freedesktop.org/doc/dbus-specification.html#message-protocol-header-fields)、[godbus Object 构造](https://github.com/godbus/dbus/blob/master/object.go)
- 控制连接独立于映射通道，建立一次并复用；不为每次 tgkill 经过 Binder，不等待 mmap 锁。
- 接收端要求 `tgid` 等于自身 PID。
- 中断请求返回实际结果，保留 `ESRCH` 等错误语义。
- 保留握手／调用期限、队列和未决调用上限、背压及断线处理。调用超时／取消不证明对端没有执行；结果不明确时不自动重发信号。库的请求匹配不能替代这些业务语义。
- 会终结代理自身的停止操作采用 D-Bus `NO_REPLY_EXPECTED` 的单向方法和既有死亡确认，不等待无法产生的回复。写入控制连接成功也不表示 Sandbox 已死亡。
- System 不通过这条 P2P 连接导出 Sentry／Gofer 的可信管理业务；它是已授权 Sandbox 的宿主控制接缝，不替代管理 Binder。

#### FD 边界与可行性结论

**可行的是“把控制 socketpair FD 交付后，由两库在其上运行 D-Bus P2P”。** 不是“让 godbus.NewConn 顺便传映射 FD”。当前 godbus 的 `NewConn` 使用通用 transport，其 `SupportsUnixFDs()` 返回 false，不执行 Unix FD 协商；这不妨碍三项整数参数的 tgkill 方法，但不能据此宣称 D-Bus 消息支持 `SCM_RIGHTS`。映射 FD 继续走原有有序通道，缓存 FD 继续走 Supervisor Binder；控制 socketpair 的 FD 本身也通过 Binder 交付。[godbus 通用 transport](https://github.com/godbus/dbus/blob/master/transport_generic.go)

2026-10-02 已核对公开 API、客户端／服务端握手和请求跟踪源码，支持以上设计。尚未引入 Go／Cargo 依赖，未做 Go↔Rust 互操作或 isolated Android 运行验证。实施时锁定具体版本，先完成 arm64 编译，再按本专项统一执行握手、并发、FD 所有权、断线及性能验证。

`tgkill` 成功表示信号已提交，不表示 handler 已经处理完成。[Linux tgkill 文档](https://man7.org/linux/man-pages/man2/tgkill.2.html)

### 修改范围

| 项目 | 改动 |
|---|---|
| sysmsg／ThreadContext 布局 | 无 |
| 共享队列、寄存器、futex 协议 | 无 |
| 中断目标选择 | 无 |
| guest 与原生线程解绑调度 | 无 |
| 宿主信号调用 | 增加代理接缝 |

还需核对 Sandbox 本地代发后的发送者 PID／UID 变化，以及 Rust 对定向 `SIGCHLD` 的处理是否保留原版抢占行为。

跨 UID 的线程优先级调整也应由 Sandbox 本地执行；不能继续假定 System 可以直接对 Sandbox TID 调用 `setpriority`。

## 7. 缓存：两个 FD 方法

```aidl
@nullable ParcelFileDescriptor openCacheRead(in CacheKey key);
@nullable ParcelFileDescriptor openCacheWrite(in CacheKey key);
```

### 读取

- Supervisor 返回已发布缓存文件的只读 FD。
- 未命中返回空。
- Sandbox 正常读取，用完关闭。
- 读缓存校验不通过时，丢弃该缓存并重新翻译。

### 写入

```mermaid
sequenceDiagram
    participant B as Sandbox
    participant S as Supervisor
    participant D as 缓存目录

    B->>S: openCacheWrite(key)
    S-->>B: 管道写端 FD
    B->>S: 顺序写入完整缓存记录
    B->>B: 关闭写端
    S->>S: 收到 EOF，检查完整性与限制
    S->>D: 原子入库
```

Sandbox 不取得持久文件的可写 FD：

- 不完整、超限、超时或校验失败：丢弃暂存内容。
- 完整记录：原子替换对应 key，旧缓存不会被半次写入破坏。
- 所有写端关闭后才出现 EOF。[pipe 文档](https://man7.org/linux/man-pages/man7/pipe.7.html)
- 关闭 FD 表示上传结束，不承诺已经持久化。
- 入库失败只损失缓存，不影响 guest 正确执行。

缓存写入保持后台进行。读取发生在冷翻译路径，运行中的缓存块和普通 syscall 不进入 Binder。

### Supervisor 内部管理

Supervisor 统一负责：

- 固定格式 key，不接收文件路径；
- 记录大小、并发上传、超时和总容量限制；
- LRU 淘汰和失败暂存回收；
- 调用者授权及缓存读写范围。

客户端只传 key，不传 Sentry、容器或目录信息。

**内部仍阻止一个容器上传的机器码直接供其他容器执行。** 这由 Supervisor 根据已有启动台账自动限制，不需要 Sentry 参与缓存管理。校验和只能检查完整性，不能证明机器码可信。

已交付的只读 FD 可以在缓存淘汰后继续读取；空间回收策略需要考虑仍存活的引用。

## 8. Sandbox 宿主访问面与安全边界

| 访问面 | 处理 |
|---|---|
| 磁盘缓存路径操作 | 全部迁入 Supervisor |
| 已授权 FD 的读取、查询、映射 | 保留，审计权限和暴露范围 |
| 匿名内存、memfd、可执行映射、`mprotect` | Sandbox 内保留 |
| 线程、TLS、信号、altstack、futex、计时 | Sandbox 内保留 |
| UniFFI／JNA／动态库加载 | 确认不依赖私有目录解包 |
| 日志和 Binder | 核对 isolated 下所需权限 |
| guest 文件、网络 syscall | 继续由 System 中的 Sentry 处理 |

主线完成后，以最终代码重新审计，不能仅依据当前快照断言访问面已经齐全。

### 必须收紧的能力

isolated 仍允许使用经 IPC 交付的已打开文件，因此 FD 和 Binder 引用都是实际授权。[AOSP isolated 策略](https://android.googlesource.com/platform/system/sepolicy/+/refs/heads/main/private/isolated_app_all.te)

本专项审计：

- 整份 memoryFile FD 暴露的数据范围；
- 可写、可截断 FD 是否超出用途；
- System 对 Sandbox 可修改共享字段的处理；
- Sandbox 是否能调用可信管理接口；
- 缓存上传是否能影响其他授权范围。

**DBT 热路径维持不做地址边界检查。可信进程仍负责其 IPC、FD 和共享协议输入的必要校验。**

未来 Wine／DXVK 的 GPU 接入需要留出 System 侧代理位置；不能默认 isolated Sandbox 可以直接访问宿主 GPU 驱动。本专项不启动 x64 工作。

## 9. 停止、死亡和 Supervisor 更替

### 正常停止

1. 请求 Sandbox 停止。
2. Rust 停止执行线程、控制线程和缓存后台任务。
3. Sandbox 自行退出。
4. 可信侧观察 Binder 死亡及原生哨兵。
5. 确认死亡后回收资源、复用组件。

### 不响应或异常

- 可信宿主撤销所有登记的 Service 绑定。
- 依靠 AMS 的 isolated 生命周期回收机制。
- 不把跨 UID `Process.killProcess(pid)` 当成可靠兜底。
- 未确认死亡时，不复用组件，不提前回收仍被执行端使用的共享资源。

### Supervisor 更替

- System 保留现有内核及子进程绑定。
- 新 Supervisor 按台账与实际实例身份恢复管理。
- Sandbox 不重新初始化执行端。
- 缓存接口暂时失联时，继续使用内存缓存和本地翻译。
- 恢复后通过已有管理握手更新宿主引用。
- 缓存上传失败或中断，允许重新生成。

isolated 的恢复不依赖跨 UID `/proc/<pid>/cmdline` 读取；采用 Binder、实例登记和运行代际。不能接受新进程冒充原有实例。

## 10. 实施顺序与验收

### 实施顺序

1. **保存主线成果**：源码快照、产物和针对性验证证据；继续完成 DBT 欠账。完整 baseline 推迟至 isolated 接通并完成整体实现后。
2. 统一命名，完成 KSP 和两类 Manifest。
3. 收敛 AIDL、身份登记、绑定生命周期及权限检查。
4. 接通预连接 socketpair 上的 godbus↔zbus D-Bus P2P tgkill 代理及独立跨 UID 映射 FD 通道。
5. 接通 Supervisor 两方法缓存，删除 Sandbox 路径访问。
6. 完成宿主访问面和共享资源授权审计。
7. 全量编译后统一执行验证。

这是工作顺序，不交付半接通的运行架构。

### 验收要求

| 类别 | 验收 |
|---|---|
| 组件 | 128 System、512 Sandbox 正确生成；角色分配不串组 |
| 身份 | Sandbox 真实 isolated UID；登记不能靠自报字段伪造 |
| 权限 | 私有路径、直接网络出口及可信管理调用按预期受限 |
| 原生运行 | 库加载、执行内存、FD 映射、信号及 TLS 正常 |
| 中断 | Go↔Rust P2P 握手、并发回复匹配、超时／取消及断线正确；零 syscall 循环及时暂停；参数和 errno 保持原义；无漏通知 |
| 缓存 | 完整／部分上传、并发同 key、断线、超限、淘汰及 FD 生命周期正确 |
| 生命周期 | 不响应停止、System 死亡、Supervisor 更替、组件复用正确 |
| 回归 | 不低于主线最终 arm64 baseline，通过项目逐项零回退 |
| 性能 | 对比中断 p50/p95/p99、fork、冷缓存、热缓存及普通 syscall |
| 稳定性 | 按主线既定长时间运行门槛验证，无资源泄漏和重复实例 |

设备验证覆盖 API 26 基线及较新 Android、4 KiB 页设备。所需隔离能力不成立时，明确报告兼容性失败，不静默退回非 isolated。

**最终方案：Supervisor 管编排和缓存；System 承载可信内核组件；Sandbox 承载不可信执行端。共享 systrap 协议保持原样，跨 UID 的宿主操作由 Sandbox 代办；缓存只保留读文件 FD、写管道 FD 两个方法。**
