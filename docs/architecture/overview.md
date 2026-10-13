# 总体架构

[文档目录](../README.md)

Rosetta 在一个普通 Android 应用里运行 arm64 Linux 容器:不需要 root、不需要虚拟化,也不修改系统。gVisor 的 Sentry 提供 Linux 内核语义,纯 Rust 的 DBT(a64shim)让 guest 指令在 Android AMS 管理的普通进程里执行。

## 设计原则

| 原则 | 含义 |
|---|---|
| gVisor 最小修改 | 补丁只保留无法在树外实现的接入点,按主题分别提交;binfmt、文件元数据等具体实现放在树外。宿主兼容包 `hostcompat` 是例外,它放在树内能让所有调用点直接使用。见 [gVisor 分支](../gvisor/fork.md) |
| systrap 协议不变 | Sentry 运行上游 systrap 平台;a64shim 在 executor 进程里复刻上游 stub 的执行环境。AMS 进程模型与原生 stub 的差异用 D-Bus 上的 ExecutorControl 补齐,不改共享消息与寄存器布局。见 [systrap 副本](../gvisor/systrap.md) |
| 性能第一 | 安全措施不能拖慢热路径。所有 Worker 共用应用 UID,只给 DBT 执行线程加轻量 seccomp。见 [安全模型](security.md) |
| 进程由 Android 管理 | 每个 Worker 是一个 AMS Service 进程,只装一个固定角色;Supervisor 是唯一的前台服务。见 [Worker 管理](../workers/management.md) |
| 从空数据部署 | 版本升级卸载重装,不写数据迁移、旧接口适配或旧目录清理 |

## 进程与角色

```mermaid
flowchart TB
    CLI["runsc CLI<br/>adb shell / 宿主工具"] <-->|"gRPC 双向流"| Edge
    subgraph Supervisor["Supervisor · Kotlin / Room · 唯一 FGS"]
        Edge["RunscEdge"] --> M["WorkerManager<br/>出生快照 / 512 组件池"]
    end
    M --> S
    M --> G
    M --> E
    subgraph Workers["Worker · 普通 Android Service 进程"]
        S["sentry<br/>Go / gVisor Kernel"]
        G["gofer<br/>Go / LISAFS 文件服务"]
        E["executor ×N<br/>Rust / a64shim DBT"]
    end
    S <-->|"上游 LISAFS"| G
    S <-->|"上游 systrap 共享内存 + D-Bus"| E
    Supervisor --> DB[("rosetta.db<br/>进程 / 容器 / 文件元数据")]
    S --> Files["FileBackend 文件后端<br/>directfs / 同源保留路径"]
    G --> Files
    Files --> DB
    E --> Cache["a64shim 直接管理<br/>App 共享缓存文件"]
```

| 角色 | 职责 |
|---|---|
| Supervisor | 容器编排、Worker 出生与回收、runsc 接入;唯一的前台服务 |
| sentry | 一个容器的 gVisor Kernel;持有文件系统前端和地址空间池；文件系统目标见专题契约 |
| gofer | 与 sentry 一对一；文件系统目标中交付挂载 FD，并承担原 LISAFS 保留路径 |
| executor | 一个 guest 地址空间(对应上游 systrap 的一个 stub 进程);guest 线程在它的原生线程间迁移；a64shim 后台直接读写 App 共享缓存文件 |
| 空闲 stub | 暂时没有 guest 使用者的 executor,留在所属 sentry 的池里复用,最多 4 个 |

新角色(例如以后的 GPU)实现 `Role` 和带 `@AutoService(RoleFactory::class)` 的 Factory 即可接入,不需要中央登记。见 [角色与 Factory](../workers/roles.md)。

## 一条 guest 指令的路径

```mermaid
sequenceDiagram
    participant C as runsc CLI
    participant Sup as Supervisor
    participant S as sentry
    participant E as executor
    C->>Sup: Attach(run/exec)
    Sup->>S: 启动容器
    S->>Sup: 需要地址空间
    Sup->>E: 出生或认养 Worker
    S->>E: 上游 sysmsg / context queue
    E->>E: DBT 翻译并执行 guest 代码
    E->>S: syscall / 缺页 / 信号
    S-->>E: 结果,继续执行
```

guest 的 syscall、缺页和信号全部交回 Sentry 处理,executor 只负责执行用户态指令。DBT 的地址虚拟化、TPIDR 虚拟化和 syscall 改写见 [DBT 执行](../dbt/execution.md)。

## 仓库结构

| 目录 | 内容 |
|---|---|
| `app/` | Compose 控制台与测试夹具 |
| `workers/` | Supervisor、WorkerService、各角色的 Kotlin 部分与 AIDL |
| `annotations/`、`ksp/` | 生成 512 个 Worker Service 组件与索引的 KSP 处理器 |
| `core/` | Go:gVisor 接入、sentry/gofer 角色、systrap 副本、hosted 接缝、runsc CLI |
| `a64shim/` | Rust:executor 的 DBT、systrap stub 复刻、UniFFI 绑定 |
| `proto/` | 顶层 Protobuf schema 与 JVM 生成模块 |
| `third_party/gvisor` | gVisor 分支(子模块),见 [gVisor 分支](../gvisor/fork.md) |
| `tests/` | 上游 syscall 测试接入与 a64bench 基准 |
| `ci/`、`tools/` | 质量检查、自定义 lint 规则与锁定版本的工具模块 |

模块划分与 KSP 的细节见 [模块与 KSP](modules.md)。

## 跨语言边界

| 边界 | 机制 | 契约 |
|---|---|---|
| CLI ↔ Supervisor | gRPC 双向流 | [runsc gRPC](../ipc/runsc-grpc.md) |
| Kotlin ↔ Go | gomobile;集合类数据用同源 Protobuf 批量传递 | [参数与 FD](../ipc/native-bindings.md) |
| Kotlin ↔ Rust | UniFFI;引导消息是同源 Protobuf，Context.dataDir 直接传字符串 | [Executor 引导](../ipc/executor-bootstrap.md) |
| 进程之间 | Binder 传代理和 FD,不传原生堆指针 | [Binder 接口](../ipc/binder.md) |
| sentry ↔ executor | 上游 systrap 共享内存与 futex;差异部分走 D-Bus | [ExecutorControl](../ipc/executor-control.md)、[映射文件](../ipc/mapping-files.md) |

Protobuf schema 只在顶层 `proto/` 定义一次,Go、JVM、Rust 都从它生成。见 [Protobuf 生成](../development/protobuf.md)。

## 专题契约

| 领域 | 文档 |
|---|---|
| Worker | [角色与 Factory](../workers/roles.md) · [管理与身份](../workers/management.md) · [生命周期](../workers/lifecycle.md) · [空闲 stub](../workers/executor-pool.md) |
| 内存 | [动态 memfd、JIT arena 与缓存文件](../runtime/memory.md) |
| 内核装配 | [root mount、虚拟 cgroup/NIC、PTY](../runtime/kernel-capabilities.md) |
| DBT 缓存 | [共享文件架构](../storage/cache/architecture.md) · [目录与包格式](../storage/cache/storage.md) · [并发与回收](../storage/cache/concurrency.md) |
| 宿主文件系统 | [统一架构](../storage/filesystem/architecture.md) · [directfs/后端](../storage/filesystem/backend.md) · [所有权与权限](../storage/metadata/overview.md) · [l2s](../storage/hardlinks/architecture.md) · [固定桶并发](../storage/hardlinks/locking.md) · [实现与验收](../storage/filesystem/implementation.md) · [操作恢复](../storage/filesystem/recovery.md) |
| 资源 | [APK assets / embed 与只读 guest 挂载](../resources/assets.md) |
| 数据库 | [Room 与表所有权](../storage/database.md) |

## 已知限制

- 只支持 arm64 guest;x64(Box64)相关工作需要另行决定。
- 只验收 4 KiB 页设备。
- TTY 降级不做,真实的宿主 ioctl 错误原样返回。
- 不支持 48 TiB 的 `MAP_FIXED` 地址;实验性的 io_uring 与 nftables 保持关闭。
- 安全模型接受普通应用 UID 的权限共享:native 代码被攻破后,不保证 App 数据与其他容器的隔离。
- 每次 guest fork 若没有空闲 stub,就要等一个 Worker 进程出生(真机 release 包约 300 ms),fork 密集的负载明显慢于原生。
