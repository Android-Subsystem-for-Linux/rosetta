# 模块职责与 KSP

[文档目录](../README.md) · [总体架构](overview.md) · [构建](../development/building.md) · [术语表](../guide/glossary.md)

**App 是框架的调用方。workers、core 与执行端的运行时库提供通用机制，不依赖 App 的业务代码、资源或示例配置；调用方更换 rootfs 或普通程序时，不需要修改框架。** 依赖方向和审查要求见[职责边界](../../AGENTS.md#框架与应用的职责边界)，SDK 级别与工具链见[构建](../development/building.md)。

```mermaid
flowchart TB
    App["app · UI / 业务调用方"] --> W["workers · Kotlin/AIDL<br/>Supervisor / RunscEdgeProvider<br/>WorkerService / 角色"]
    App --> E["engine · Go + Kotlin<br/>dockerd / containerd 插件<br/>Supervisor 插件"]
    E --> W
    E --> Bind
    W --> Bind["gobind · gomobile<br/>把 core 与 engine 的 Go 包<br/>绑定成唯一 libgojni.so"]
    Bind --> Core["core · Go / gVisor<br/>sentry / decorfs"]
    W --> Shim["shim · Rust<br/>executor 执行端"]
    Shim --- X["xta64 · Rust + Box64<br/>x64 兼容层"]
    Proto["proto · 单源 schema"] --> JVM[":proto · JVM PB / gRPC 生成"]
    JVM --> W
    Proto --> GoPB["core/api · Go PB / gRPC 生成"]
    GoPB --> Core
    KSP["annotations / ksp<br/>Service 子类 + 索引 + manifest"] --> W
```

## 顶层模块

| 目录 | 语言 | 职责 |
|---|---|---|
| `app/` | Kotlin | 界面、默认选择和业务流程；通过通用管理 AIDL 使用框架 |
| `workers/` | Kotlin/AIDL | Supervisor、RunscEdgeProvider、WorkerService 进程层与角色、`supervisor.db` 与 `cache.db` |
| `annotations/`、`ksp/` | Kotlin | 生成 Worker Service 子类、进程名、组件索引和 manifest 条目 |
| `core/` | Go | gVisor 接入、sentry 角色、decorfs、Resources、hosted 接缝与 Mac 上的 `runsc` |
| `engine/` | Go + Kotlin | 容器引擎：移植的 dockerd 与 embedded containerd、engine 注册的 containerd 插件，以及接入 Supervisor 的 `EnginePlugin`；只用公开的 `ISupervisor`/`IContainer`，见[容器引擎](../engine/overview.md) |
| `gobind/` | Go | 一个 App 只有一个 Go 运行时：把所有导出的 Go 包一次绑定成 `libgojni.so` 与 `com.github.rosetta.gobind` 下的 Java 类，并固定 gomobile 版本；`gobind/bind` 放只服务绑定的导出，见 [Kotlin ↔ Go](../ipc/native-bindings.md) |
| `shim/` | Rust | executor 内的执行端，见 [shim 概览](../shim/overview.md) |
| `xta64/` | Rust + Box64 C | x64 兼容层，与 shim 同属根 Cargo workspace；Box64 源码仍由 Box64 的 CMakeLists 构建，见 [xta64](../x64/xta64.md) |
| `proto/` | Protobuf | 唯一 schema；`:proto` 生成 JVM 代码，`core/api` 生成 Go 代码，见 [Protobuf 生成](../development/protobuf.md) |

不为每个角色新建 Android 模块。原生库在对应角色初始化时加载，模块依赖不触发 Go/Rust 初始化。

## workers 的分层

| 层 | 内容 |
|---|---|
| 共同进程层 | WorkerService、WorkerManager、WorkerId、WorkerLaunch、WorkerConnection、WorkerRef、WorkerInfo |
| 角色层 | RoleFactory 接口、RoleFactoryRegistry 与具体 Role；Factory、Arguments 与 Binder 放在角色同名类内，AutoService 生成 SPI 注册 |
| 记录层 | Supervisor 的 WorkerStore/WorkerDao 保存公共出生快照与容器关系；框架不强制 Role 依赖 SupervisorDatabase |

角色专用实现放在角色类内，WorkerService 只处理共同的宿主逻辑，见[角色与 Factory](../workers/roles.md)。

## core 的主要位置

| 路径 | 内容 |
|---|---|
| `core/pkg/roles/sentry` | sentry 角色 |
| `core/pkg/sentry/fsimpl/decorfs` | [decorfs](../storage/decorfs/overview.md) |
| `core/pkg/sentry/gateway` | 容器 eth0 的 NAT 网关、DNS 与发布端口，见[容器网络](../runtime/network.md) |
| `core/pkg/hosted/{host,proxy,control}` | 宿主与地址空间代理，不识别 Worker 组件槽 |
| `core/pkg/hosted/files` | 映射 FD 关联，执行端对应 `runtime::files`，见[映射文件](../ipc/mapping-files.md) |
| `core/assets` | Resources/ResourceManager；Sentry 选择挂载点，decorfs 提供通用只读目录挂载，见[运行资源](../runtime/assets.md) |
| `core/cmd/runsc` | Mac 命令行，见 [runsc 接入](../ipc/runsc-grpc.md) |

## KSP 的职责

```mermaid
flowchart LR
    Annotation["@RosettaProcess(count=512, name=worker)"] --> Processor["Service 生成器"]
    Processor --> Classes["WorkerServiceGroup / Process0…511"]
    Processor --> Index["Count / of(index)<br/>零反射组件索引"]
    Processor --> Manifest["非导出 Service<br/>:worker0…511"]
```

注解只有 count 和 name，生成普通 Service 子类、进程名、零反射索引和非导出 manifest 条目。统一组件池上限 512，所有角色共用，不预启动进程。角色注册（AutoService/ServiceLoader）与构建边界见[角色与 Factory](../workers/roles.md)。
