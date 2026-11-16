# 总体架构

[文档目录](../README.md) · [术语表](../guide/glossary.md)

Rosetta 在一个普通 Android 应用里运行 Linux 容器：不需要宿主 root、硬件虚拟化或系统修改。gVisor 的 Sentry 提供 Linux 内核语义，Rust 执行端让 guest 的 arm64 指令在 Android AMS 管理的普通进程里执行。x86_64 程序经 xta64 运行：Box64 的兼容层负责装载、动态链接、wrapping 与 ABI，所有 x64 指令由 shim 直接执行。

## 执行端

guest 是容器内运行的 Linux 程序，host 是承载它的 Android 系统。Sentry 是 gVisor 的用户态内核：处理系统调用、进程、内存与文件系统。executor 是执行 guest 指令的 Worker 进程，内部的 shim 将指令翻译成 A64 机器码，这种机制称为动态二进制翻译（DBT）。

| 输入 | 执行路径 |
|---|---|
| arm64 Linux 程序 | Sentry 装载 ELF → shim A64 前端 → A64 机器码 |
| x86_64 Linux 程序 | Sentry 识别 ELF → xta64 装载与库兼容 → shim x64 前端 → A64 机器码 |
| x64 调用已包装的系统库 | xta64 转换调用约定 → A64 库 → shim A64 前端 |

ELF 是 Linux 可执行文件格式。xta64 使用 Box64 的兼容层，但所有 guest 指令均由 shim 执行；详细分工见 [shim 概览](../shim/overview.md)与 [Box64 兼容层](../x64/box64.md)。

## 设计原则

| 边界 | 当前做法 |
|---|---|
| App 与框架 | App 提供界面、程序和配置；workers/core/shim 提供通用运行机制，见[模块职责](modules.md) |
| Android 与进程 | Android 管理所有 Worker Service；Supervisor 负责创建、绑定与回收，每个进程固定一个角色 |
| gVisor 与执行端 | 保留上游 systrap 共享协议，Android 进程模型的差异放在 hosted 接入与 executor |
| 文件与资源 | rootfs 由调用方提供；运行时资源由统一 Resources 抽象读取，见[rootfs](../runtime/rootfs.md)与[运行资源](../runtime/assets.md) |
| 安全 | 所有 Worker 共用应用 UID，只对执行线程安装轻量 seccomp，见[安全模型](security.md) |
| 升级 | 从空数据部署，不提供跨版本数据迁移 |

## 进程与角色

```mermaid
flowchart TB
    CLI["Mac runsc"] -->|gRPC| Edge["RunscEdgeProvider：CLI 接入"]
    UI["App 界面"] --> Sup["Supervisor：容器与进程管理"]
    Edge -->|公开 AIDL| Sup
    Sup --> S["Sentry Worker：Linux 内核语义"]
    Sup --> E["executor Worker：指令执行"]
    S <-->|systrap 共享现场| E
    S --> F["同进程 decorfs：宿主文件与虚拟属性"]
    E --> Shim["shim：A64 / x64 翻译与恢复"]
```

| 角色 | 职责 |
|---|---|
| Supervisor | 容器编排、Worker 出生与回收;通用管理 AIDL 与 FGS |
| RunscEdgeProvider | workers 框架的 CLI 接入组件，位于 :supervisor；只绑定并使用公开 AIDL，无独立 FGS |
| sentry | 一个容器的 gVisor Kernel；在同一进程运行 decorfs 原生 VFS，并持有 executor 地址空间集合 |
| executor | 一个 guest 地址空间(对应上游 systrap 的一个 stub 进程);guest 线程在它的原生线程间迁移 |
| 空闲 stub | 暂时没有 guest 使用者的 executor,按[上游 available 策略](../workers/executor-pool.md)留在所属 sentry 复用 |

新角色实现 `Role` 和带 `@AutoService(RoleFactory::class)` 的 Factory 即可接入。见 [角色与 Factory](../workers/roles.md)。

## 从启动到系统调用

```mermaid
sequenceDiagram
    participant C as runsc CLI
    participant P as Provider
    participant Sup as Supervisor
    participant S as sentry
    participant E as executor
    C->>P: 接入、Start 与字节流
    P->>Sup: 公开 AIDL run/exec
    Sup->>S: 启动容器
    S->>Sup: 需要地址空间
    Sup->>E: 连接 Worker
    S->>E: 共享现场与队列
    E->>E: 翻译并执行
    E->>S: syscall / 缺页 / 信号
    S-->>E: 结果,继续执行
```

guest 的系统调用、需要内核处理的缺页与信号由 Sentry 处理。shim 内部用于代码写保护和暂停的通知先在执行端处理；x64 系统调用还须经过 xta64 的调用约定转换。地址、TPIDR 与 syscall 的虚拟化见[代码生成](../shim/codegen.md)，与 Sentry 的交接见 [Hosted 执行](../shim/hosted.md)。

模块与目录职责集中在[模块与 KSP](modules.md)。

## 跨语言边界

| 边界 | 机制 | 契约 |
|---|---|---|
| Mac CLI ↔ workers Provider | adb content 接入引导；命令、参数与 stdio 统一走 gRPC；Provider 通过公开 AIDL 使用 Supervisor | [runsc 接入](../ipc/runsc-grpc.md) |
| Kotlin ↔ Go | gomobile;集合类数据用同源 Protobuf 批量传递 | [参数与 FD](../ipc/native-bindings.md) |
| Kotlin ↔ Rust | UniFFI;引导消息是同源 Protobuf，Context.dataDir 直接传字符串 | [Executor 引导](../ipc/executor-bootstrap.md) |
| 进程之间 | Binder 传代理和 FD,不传原生堆指针 | [Binder 接口](../ipc/binder.md) |
| sentry ↔ executor | 上游 systrap 共享内存与 futex;差异部分走 D-Bus | [MappingControl](../ipc/executor-control.md)、[映射文件](../ipc/mapping-files.md) |

Protobuf schema 只在顶层 `proto/` 定义一次,Go、JVM、Rust 都从它生成。见 [Protobuf 生成](../development/protobuf.md)。

## 专题契约

| 领域 | 文档 |
|---|---|
| Worker | [角色与 Factory](../workers/roles.md) · [管理与身份](../workers/management.md) · [生命周期](../workers/lifecycle.md) · [空闲 stub](../workers/executor-pool.md) |
| 内存 | [动态 memfd 与 JIT arena](../runtime/memory.md) |
| 内核装配 | [root mount、虚拟 cgroup/NIC、PTY](../runtime/kernel-capabilities.md) |
| 宿主文件系统 | [统一架构](../storage/filesystem/architecture.md) · [decorfs 宿主操作](../storage/filesystem/implementation.md) · [所有权与权限](../storage/metadata/overview.md) · [link2symlink](../storage/hardlinks/architecture.md) · [固定桶并发](../storage/hardlinks/locking.md) · [验收](../development/validation.md#宿主文件系统验收) |
| 资源 | [APK assets / embed 与只读 guest 挂载](../runtime/assets.md) |
| 数据库 | [Room 与表所有权](../storage/database.md) |

## 已知限制

| 限制 | 影响 |
|---|---|
| 只支持 4 KiB 页设备 | 16 KiB 页的设备不能运行 |
| TTY 降级不做 | 宿主拒绝的 ioctl 原样返回错误 |
| 地址窗口 256 GiB | 不支持 48 TiB 处的 `MAP_FIXED`；实验性的 io_uring 与 nftables 保持关闭 |
| 安全模型 | 所有 Worker 共用应用 UID；native 代码被攻破后不保证 App 数据与其他容器的隔离，见[安全模型](security.md) |
| fork 成本 | 无空闲 executor 时需要等待 Android 创建进程；复用仍有映射与页管理成本。并发 fork 的时限结果见[验收结果](../results/acceptance.md#arm64-baseline) |
| 文件元数据操作 | stat、open 仍须逐级重验宿主路径，并在锁内核对共享属性版本；名字与属性操作仍比原生慢数十倍，见[宿主文件系统成本](../results/filesystem.md) |
| x86_64 | 能力边界取决于 Box64 兼容层与 shim x64 前端，见 [Box64](../x64/box64.md#已核实的上游行为) 与 [shim 能力边界](../shim/overview.md#能力边界) |
