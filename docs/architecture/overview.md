# 总体架构

[文档目录](../README.md)

Rosetta 在一个普通 Android 应用里运行 Linux 容器：不需要宿主 root、硬件虚拟化或系统修改。gVisor 的 Sentry 提供 Linux 内核语义，Rust 执行端让 guest 的 arm64 指令在 Android AMS 管理的普通进程里执行。现行产品的 x86_64 路径仍由原版 Box64 提供；新 shim 的 x64rt 则把 Box64 的兼容层接到 shim 的单一 x64 执行引擎上。

## 执行端

执行端是 executor 进程里执行 guest 用户态指令的 Rust 模块，扮演上游 systrap 的 stub。产品正从旧模块 `a64shim/` 切换到新模块 `shim/`：

| | a64shim（旧） | shim（新） |
|---|---|---|
| APK 当前使用 | 否，保留作只读对照 | 是，workers 已接入；完整验收尚未完成 |
| 文档 | [旧执行端文档](../a64shim/README.md) | [shim 概览](../shim/overview.md) |
| 结束条件 | 切换并验收后，模块与文档一起删除 | 承接全部产品执行 |

新 shim 的 x86_64 指令由自身 x64 前端直接译码并生成 A64。`shim/x64rt` 使用 Box64 的兼容层（装载器、A64 库 wrapping、ABI、回调、信号和线程），但不构建 Box64 的解释器或 dynarec；每次 x64 执行都经唯一的 HLT gate 交给 shim；原版 Box64 CTest 34/34 已在独立 Hosted 真机通过。`/sys/kernel/x64rt/rosetta` 动态链接 A64 glibc，wrapped 库也由 shim 的 A64 前端执行，不使用 x64 动态链接器或 x64 glibc。原版 Box64 仍是产品旧路径和完整功能/性能对照，见 [Box64](../x64/box64.md)。

## 设计原则

| 原则 | 含义 |
|---|---|
| 框架与 App 解耦 | App 提供业务与执行输入,框架提供通用机制;不通过资源名、程序名或默认目录识别 App 场景。见[模块职责](modules.md)与[rootfs 输入](../runtime/rootfs.md) |
| gVisor 最小修改 | 补丁只保留无法在树外实现的接入点,按主题分别提交;binfmt、文件元数据等具体实现放在树外。宿主兼容包 `hostcompat` 是例外,它放在树内能让所有调用点直接使用。见 [gVisor 分支](../gvisor/fork.md) |
| systrap 协议不变 | Sentry 运行上游 systrap 平台;执行端在 executor 进程里复刻上游 stub 的执行环境。AMS 进程模型与原生 stub 的差异用 D-Bus 上的 ExecutorControl 补齐,不改共享消息与寄存器布局。见 [systrap 副本](../gvisor/systrap.md) |
| 正确性与透明性 | DBT 优化保持 guest 寄存器、内存、异常和信号语义；见[代码生成](../shim/codegen.md) |
| 性能第一 | 安全措施不能拖慢热路径。所有 Worker 共用应用 UID,只给 DBT 执行线程加轻量 seccomp。见 [安全模型](security.md) |
| 进程由 Android 管理 | 每个 Worker 是一个 AMS Service 进程,只装一个固定角色;Supervisor 是唯一 FGS,与 workers 的 CLI Provider 同处 `:supervisor`。见 [Worker 管理](../workers/management.md) |
| 从空数据部署 | 版本升级卸载重装,不写数据迁移、旧接口适配或旧目录清理 |

## 进程与角色

```mermaid
flowchart TB
    CLI["Mac runsc CLI"] <-->|"content 接入引导 / gRPC 命令与字节流<br/>adb reverse"| Edge
    UI["App UI"] --> API
    subgraph Supervisor[":supervisor · workers 框架"]
        Edge["RunscEdgeProvider<br/>会话 / 命令适配 / stdio"] --> API["公开 AIDL"]
        API --> SupService["SupervisorService<br/>唯一 FGS"]
        SupService --> M["WorkerManager<br/>出生快照 / 512 组件池"]
    end
    M --> S
    M --> E
    subgraph Workers["Worker"]
        S["sentry<br/>Go / gVisor Kernel + appfs"]
        E["executor ×N<br/>Rust 执行端"]
    end
    S <-->|"上游 systrap 共享内存 + D-Bus"| E
    Supervisor --> SupDB[("supervisor.db<br/>进程 / 容器")]
    S --> Files["appfs 原生 VFS<br/>宿主 FD / 元数据 / l2s"]
    Files --> FsDB[("filesystem.db<br/>文件元数据")]
    E --> Cache[("cache.db<br/>DBT 持久缓存")]
```

| 角色 | 职责 |
|---|---|
| Supervisor | 容器编排、Worker 出生与回收;通用管理 AIDL 与 FGS |
| RunscEdgeProvider | workers 框架的 CLI 接入组件，位于 :supervisor；只绑定并使用公开 AIDL，无独立 FGS |
| sentry | 一个容器的 gVisor Kernel；在同一进程运行 appfs 原生 VFS，并持有 executor 地址空间集合 |
| executor | 一个 guest 地址空间(对应上游 systrap 的一个 stub 进程);guest 线程在它的原生线程间迁移 |
| 空闲 stub | 暂时没有 guest 使用者的 executor,按[上游 available 策略](../workers/executor-pool.md)留在所属 sentry 复用 |

新角色(例如以后的 GPU)实现 `Role` 和带 `@AutoService(RoleFactory::class)` 的 Factory 即可接入,不需要中央登记。见 [角色与 Factory](../workers/roles.md)。

## 一条 guest 指令的路径

```mermaid
sequenceDiagram
    participant C as runsc CLI
    participant P as workers Provider
    participant Sup as Supervisor
    participant S as sentry
    participant E as executor
    C->>P: content attach 引导；gRPC Start/stdio
    P->>Sup: 公开 AIDL run/exec
    Sup->>S: 启动容器
    S->>Sup: 需要地址空间
    Sup->>E: 出生或认养 Worker
    S->>E: 上游 sysmsg / context queue
    E->>E: DBT 翻译并执行 guest 代码
    E->>S: syscall / 缺页 / 信号
    S-->>E: 结果,继续执行
```

guest 的 syscall、缺页和信号全部交回 Sentry 处理,executor 只负责执行用户态指令。地址、TPIDR 与 syscall 的虚拟化见[代码生成](../shim/codegen.md)，与 Sentry 的交接见 [Hosted 执行](../shim/hosted.md)。

模块与目录职责集中在[模块与 KSP](modules.md)。

## 跨语言边界

| 边界 | 机制 | 契约 |
|---|---|---|
| Mac CLI ↔ workers Provider | adb content 接入引导；命令、参数与 stdio 统一走 gRPC；Provider 通过公开 AIDL 使用 Supervisor | [runsc 接入](../ipc/runsc-grpc.md) |
| Kotlin ↔ Go | gomobile;集合类数据用同源 Protobuf 批量传递 | [参数与 FD](../ipc/native-bindings.md) |
| Kotlin ↔ Rust | UniFFI;引导消息是同源 Protobuf，Context.dataDir 直接传字符串 | [Executor 引导](../ipc/executor-bootstrap.md) |
| 进程之间 | Binder 传代理和 FD,不传原生堆指针 | [Binder 接口](../ipc/binder.md) |
| sentry ↔ executor | 上游 systrap 共享内存与 futex;差异部分走 D-Bus | [ExecutorControl](../ipc/executor-control.md)、[映射文件](../ipc/mapping-files.md) |

Protobuf schema 只在顶层 `proto/` 定义一次,Go、JVM、Rust 都从它生成。见 [Protobuf 生成](../development/protobuf.md)。

## 专题契约

| 领域 | 文档 |
|---|---|
| Worker | [角色与 Factory](../workers/roles.md) · [管理与身份](../workers/management.md) · [生命周期](../workers/lifecycle.md) · [空闲 stub](../workers/executor-pool.md) |
| 内存 | [动态 memfd 与 JIT arena](../runtime/memory.md) |
| 内核装配 | [root mount、虚拟 cgroup/NIC、PTY](../runtime/kernel-capabilities.md) |
| 宿主文件系统 | [统一架构](../storage/filesystem/architecture.md) · [appfs 宿主操作](../storage/filesystem/backend.md) · [所有权与权限](../storage/metadata/overview.md) · [link2symlink](../storage/hardlinks/architecture.md) · [固定桶并发](../storage/hardlinks/locking.md) · [验收](../development/validation.md#宿主文件系统验收) |
| 资源 | [APK assets / embed 与只读 guest 挂载](../runtime/assets.md) |
| 数据库 | [Room 与表所有权](../storage/database.md) |

## 已知限制

- 验收结果属于旧执行端的 APK，见[验收结果](../results/acceptance.md)；shim 切换后重新验收。
- 只验收 4 KiB 页设备。
- TTY 降级不做,真实的宿主 ioctl 错误原样返回。
- 不支持 48 TiB 的 `MAP_FIXED` 地址;实验性的 io_uring 与 nftables 保持关闭。
- 安全模型接受普通应用 UID 的权限共享:native 代码被攻破后,不保证 App 数据与其他容器的隔离。
- 每次 guest fork 若没有空闲 stub,就要等一个 Worker 进程出生（耗时见[构建](../development/building.md#发布构建)）；复用已经生效（1000 次 fork 只出生约 11 个 executor）。复用 executor 的 fork 在真机 Hosted 每次约 2.5–9 ms，原生约 0.5 ms（同一程序，随 CPU 掩码与设备温度变化）。剩余成本是 gVisor 的写时复制与页分配/回收，以及每次缺页映射的一次跨进程往返；100 线程并发 fork 的 `sigstop_test` 第四项在真机 Hosted 约 74 s，在 API36.1 模拟器 debug APK、Jobs2 下约 254 s。同一进程内 fork 互斥与原生 Linux 相同，不是额外成本来源。
