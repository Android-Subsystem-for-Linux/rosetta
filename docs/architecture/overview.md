# 总体架构

[文档目录](../README.md) · [模块职责](modules.md) · [安全模型](security.md) · [术语表](../guide/glossary.md)

**Rosetta 在一个普通 Android 应用里运行 Linux 容器，不需要宿主 root、硬件虚拟化或系统修改。** gVisor 的 Sentry 提供 Linux 内核语义；Rust 执行端 shim 把 guest 指令翻译成 A64 机器码，在 Android AMS 管理的普通进程里执行。x86_64 程序经 xta64 运行：Box64 的兼容层负责装载、动态链接、库包装与 ABI，所有 x64 指令由 shim 直接执行。

guest 是容器内运行的 Linux 程序，host 是承载它的 Android 系统。Sentry 是 gVisor 的用户态内核，处理系统调用、进程、内存与文件系统。executor 是执行 guest 指令的 Worker 进程，内部的 shim 做动态二进制翻译（DBT）。

## 进程与角色

```mermaid
flowchart TB
    CLI["devtools runsc"] -->|"content read：接入派发"| P["DevToolsProvider（:devtools 进程）"]
    CLI <-->|gRPC| Edge["DevToolsRole Worker：CLI 会话"]
    Docker["Mac docker CLI"] -->|"Docker API 隧道"| Eng["engine Worker：dockerd + containerd"]
    UI["App 界面"] --> Sup["Supervisor：Worker 进程树"]
    P -->|ISupervisor / IDevTools| Sup
    Edge -->|ISupervisor| Sup
    Sup -.->|常驻角色| Eng
    Sup -.->|按需角色| Edge
    Edge -->|"ISentry（命名的顶层 Sentry）"| S
    Eng -->|"ISentry（子进程）"| S["Sentry Worker：Linux 内核语义"]
    S -->|"IWorkerHost.spawn"| E["executor Worker：指令执行"]
    S <-->|systrap 共享现场| E
    S --> F["同进程 decorfs：宿主文件与虚拟属性"]
    E --> Shim["shim：A64 / x64 翻译与恢复"]
```

| 角色 | 职责 |
|---|---|
| Supervisor | Worker 进程树：创建、停止、父进程死亡时级联回收、组件压力与常驻角色；唯一的 FGS，不认识容器 |
| DevToolsProvider / DevToolsRole | `devtools/android` 的 CLI 接入层：`DevToolsProvider` 独立运行在极薄 `:devtools` 进程（资产下载、`/help` 与按需派发，不拉起 `:supervisor` 或主进程）；`DevToolsRole` 为按需命名的顶层 Worker（`devtools:worker`），在 `:workerN` 受 Supervisor `BIND_IMPORTANT` 保活以免疫 Cached App Freezer，经公开 AIDL 把 runsc 容器创建为以容器 ID 命名的顶层 Sentry |
| engine | 常驻角色，运行 dockerd 与内嵌的 containerd；每个 task 是它的一个 Sentry 子进程，见[容器引擎](../engine/overview.md) |
| sentry | 一个容器的 gVisor Kernel；同一进程运行 decorfs 原生 VFS，executor 是它的子进程 |
| executor | 一个 guest 地址空间，对应上游 systrap 的一个 stub 进程；guest 线程在它的原生线程间迁移 |
| 空闲 stub | 暂时没有 guest 使用者的 executor，按[上游 available 策略](../workers/executor-pool.md)留在所属 sentry 复用 |

所有 Worker 都是普通应用 UID 的 Service 进程，每个进程固定一个角色。宿主 Linux 显示名分别是 dockerd、runsc-sandbox、guest leader comm 与 swapper；AMS 组件名及 Supervisor 身份仍不变，见[进程显示名](../workers/roles.md#linux-进程显示名)。新角色实现 `Role` 和带 `@AutoService(RoleFactory::class)` 的 Factory 即可接入，见[角色与 Factory](../workers/roles.md)。

## 指令怎样执行

| 输入 | 执行路径 |
|---|---|
| arm64 Linux 程序 | Sentry 装载 ELF → shim A64 前端 → A64 机器码 |
| x86_64 Linux 程序 | Sentry 识别 ELF → xta64 装载与库兼容 → shim x64 前端 → A64 机器码 |
| x64 调用已包装的系统库 | xta64 转换调用约定 → A64 库 → shim A64 前端 |

ELF 是 Linux 可执行文件格式。shim 的组成见 [shim 概览](../shim/overview.md)，x64 程序的装载见 [Box64 兼容层](../x64/box64.md)。

```mermaid
sequenceDiagram
    participant C as runsc CLI
    participant P as Provider
    participant Sup as Supervisor
    participant S as sentry
    participant E as executor
    C->>P: 接入、Start 与字节流
    P->>Sup: spawn(sentry, 容器 ID)
    P->>S: ISentry.initialize / start
    S->>Sup: IWorkerHost.spawn(executor)
    Sup->>E: 创建并连接 Worker
    S->>E: 共享现场与队列
    E->>E: 翻译并执行
    E->>S: syscall / 缺页 / 信号
    S-->>E: 结果，继续执行
```

guest 的系统调用、需要内核处理的缺页与信号由 Sentry 处理。shim 内部用于代码写保护和暂停的通知先在执行端处理；x64 系统调用还要经过 xta64 的调用约定转换。地址、TPIDR 与 syscall 的虚拟化见[代码生成](../shim/codegen.md)，与 Sentry 的交接见 [Hosted 执行](../shim/hosted.md)。

## 跨语言边界

| 边界 | 机制 | 契约 |
|---|---|---|
| Mac CLI ↔ devtools | adb content 同步派发与冷启动回执；命令、参数与 stdio 经 `DevToolsRole`（`:workerN`）单条 gRPC 流传输，只使用公开 `ISupervisor` 与 `ISentry` | [runsc 接入](../ipc/runsc-grpc.md) |
| Kotlin ↔ Go | gomobile；集合类数据用同源 Protobuf 批量传递 | [参数与 FD](../ipc/native-bindings.md) |
| Kotlin ↔ Rust | UniFFI；引导消息是同源 Protobuf，`Context.dataDir` 直接传字符串 | [Executor 引导](../ipc/executor-bootstrap.md) |
| 进程之间 | Binder 传代理和 FD，不传原生堆指针 | [Binder 接口](../ipc/binder.md) |
| sentry ↔ executor | 上游 systrap 共享内存与 futex；差异部分走 D-Bus | [D-Bus 控制](../ipc/executor-control.md) · [映射文件](../ipc/mapping-files.md) |

Protobuf schema 只在顶层 `contracts/proto/` 定义一次，Go、JVM、TypeScript、Rust 都由 Bazel 从它同源生成，见 [Protobuf 生成](../development/protobuf.md)。

## 设计原则

| 边界 | 当前做法 |
|---|---|
| App 与框架 | App 提供界面、程序和配置；core/shim 提供通用运行机制，见[模块职责](modules.md) |
| 命名边界 | `asl`（guest 侧）与 `Rosetta`（宿主/App 侧）一体两面：guest 内可见的全部路径、环境变量、共享库、Wayland/音频协议与设备名、配置及日志前缀统一只用 `asl` / `ASL`，不得出现 `rosetta`；App 界面、宿主机 CLI 与 Docker/OCI 宿主页签（`dev.rosetta.*`）统一面向用户使用 `Rosetta`，不向 App 用户暴露 `asl` |
| 构建基础设施 | `bazel/` 工具链与规则、CI 与构建辅助脚本采用项目无关的通用命名（如 `@ndk_tools`、`@android_sdk_tools`、`buildtools.*`），不硬编码 `rosetta` 或 `asl`；产物与业务专有名由调用方显式传参 |
| Android 与进程 | Android 管理所有 Worker Service；Supervisor 负责创建、绑定与回收 |
| gVisor 与执行端 | 保留上游 systrap 共享协议，Android 进程模型的差异放在 hosted 接入与 executor，见 [systrap 副本](../gvisor/systrap.md) |
| 文件与资源 | rootfs 由调用方提供；运行时资源由统一 Resources 抽象读取，见 [rootfs](../runtime/rootfs.md) 与[运行资源](../runtime/assets.md) |
| 安全 | 所有 Worker 共用应用 UID，只对执行线程安装轻量 seccomp，见[安全模型](security.md) |
| 升级 | 从空数据部署，不提供跨版本数据迁移 |

## 已知限制

| 限制 | 影响 |
|---|---|
| 只支持 4 KiB 页设备 | 16 KiB 页的设备不能运行 |
| TTY 降级不做 | 宿主拒绝的 ioctl 原样返回错误 |
| 地址窗口 336 GiB | 不支持 48 TiB 处的 `MAP_FIXED`；窗口大小受宿主 VA 中最大连续空洞限制；实验性的 io_uring 与 nftables 保持关闭 |
| 安全模型 | 所有 Worker 共用应用 UID；native 代码被攻破后不保证 App 数据与其他容器的隔离，见[安全模型](security.md) |
| 网络 | 远端 ICMP 错误不转发，traceroute 不可用；DNS 只答 A、AAAA 与 PTR，见[容器网络](../runtime/network.md#限制) |
| fork 成本 | 无空闲 executor 时要等 Android 创建进程；复用仍有映射与页管理成本。并发 fork 的时限结果见[验收结果](../results/acceptance.md#arm64-baseline) |
| 文件元数据操作 | stat、open 逐级重验宿主路径并合成共享属性，名字操作还要取跨进程桶锁；创建加删除一个文件约为原生的 3.3 倍，见[宿主文件系统成本](../results/filesystem.md) |
| x86_64 | 能力边界取决于 Box64 兼容层与 shim x64 前端，见 [Box64](../x64/box64.md#已核实的上游行为) 与 [shim 能力边界](../shim/overview.md#能力边界) |
