# 模块、命名与 KSP

[文档目录](../README.md)

**App 是框架的调用方。workers/core/执行端的运行时库提供通用机制,不依赖 App 的业务代码、资源或示例配置。** 调用方更换 rootfs 或普通程序时,不需要修改框架。既定 Supervisor/runsc 接入契约保持不变。协作审查要求见[职责边界](../../AGENTS.md#框架与应用的职责边界)。

SDK 级别与工具链见[构建](../development/building.md)。

```mermaid
flowchart TB
    App["app · UI / 业务调用方"] --> W["workers · Kotlin/AIDL<br/>Supervisor / RunscEdgeProvider<br/>WorkerService / 角色"]
    W --> Core["core · Go / gVisor<br/>sentry / appfs"]
    W --> Shim["执行端 · executor<br/>a64shim（现行）/ shim（切换中）"]
    Proto["顶层 proto · 单源 schema"] --> JVM[":proto · JVM PB / gRPC 生成"]
    JVM --> W
    Proto --> GoPB["core/api · Go PB / gRPC 生成"]
    GoPB --> Core
    KSP["annotations / ksp<br/>普通Service子类 + 索引 + manifest"] --> W
    Shim --> JNA["UniFFI运行依赖<br/>按executor角色加载"]
```

| 范围 | 目标 |
|---|---|
| Android模块 / namespace / package | workers / com.github.rosetta.workers |
| 共同进程层 | WorkerService、WorkerManager、WorkerId、WorkerLaunch、WorkerConnection、WorkerRef、WorkerInfo |
| 角色层 | RoleFactory接口 / RoleFactoryRegistry / 真实Role；Factory/Arguments/Binder在角色同名类内，AutoService生成SPI |
| 记录层 | Supervisor WorkerStore/WorkerDao公共出生快照 + 容器关系DAO；Role不被框架强制依赖RosettaDatabase |
| Go角色实现 | core/pkg/roles/sentry；appfs 位于 core/pkg/sentry/fsimpl/appfs |
| Go宿主接缝 | core/pkg/hosted/{host,proxy,control}；仅宿主/地址空间代理，不识别组件槽 |
| 静态资源 | core/assets 的 Resources/ResourceManager；Sentry Runtime 负责 guest 只读装载 |
| 执行端 | `a64shim/`（APK 现行，[旧文档](../a64shim/README.md)）与顶层 `shim/`（[概览](../shim/overview.md)）；切换状态见[总体架构](overview.md#执行端) |
| DBT 持久缓存 | cache.db 的所有权见[数据库](../storage/database.md) |
| 映射关联同步 | core/pkg/hosted/files 与执行端 runtime::files，见[映射文件](../ipc/mapping-files.md) |
| 原生导出 | core/bind/roles_android_arm64.go、gomobile/UniFFI重新生成 |
| rootfs / 程序输入 | 调用方事先准备目录,通过 OCI 提供;appfs 不安装软件,见[rootfs](../runtime/rootfs.md) |
| 结构协议 | 顶层 proto 定义 gRPC 与必要批量消息；:proto 提供 JVM 生成物，core/api 提供 Go 生成物；不向 gobind 暴露 PB 生成对象 |
| UI / runsc | App UI 使用通用管理 AIDL；Mac CLI 经 workers Provider 接入，同样只使用公开 AIDL |

不为每个角色新建Android模块。库在对应角色初始化时加载；模块依赖不触发Go/Rust初始化。角色专用实现放角色类内，WorkerService只处理共同宿主逻辑。

## KSP 的职责

```mermaid
flowchart LR
    Annotation["@RosettaProcess(count=512, name=worker)"] --> Processor["普通Service生成器"]
    Processor --> Classes["WorkerServiceGroup / Process0…511"]
    Processor --> Index["Count / of(index)<br/>零反射组件索引"]
    Processor --> Manifest["非导出Service<br/>:worker0…511"]
```

注解只有 count/name，生成普通 Service 子类、进程名、零反射索引和非导出 manifest 条目；统一组件池上限 512，所有角色共用，不预启动进程。角色注册（AutoService/ServiceLoader）与构建边界见[角色与 Factory](../workers/roles.md)。`ci/lint-rules` 只参与质量检查，不进入产品依赖。

Protobuf 的源目录、固定工具版本及 Go/JVM/Rust 输出见[生成](../development/protobuf.md)。workers 的 RunscEdgeProvider 会话使用 :proto 的 grpc-kotlin 存根和 OkHttp transport；Mac CLI 使用 Go gRPC 与 adb reverse；Executor 引导由同一 schema 生成三种语言类型。
