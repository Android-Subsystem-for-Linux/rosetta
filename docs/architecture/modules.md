# 模块、命名与 KSP

[文档目录](../README.md)

**App 是框架的调用方。workers/core/a64shim 的运行时库提供通用机制,不依赖 App 的业务代码、资源或示例配置。** 调用方更换 rootfs 或普通程序时,不需要修改框架。既定 Supervisor/runsc 接入契约保持不变。协作审查要求见[职责边界](../../AGENTS.md#框架与应用的职责边界)。

所有 Android 模块使用 compileSdk 37，两个应用入口使用 targetSdk 37，minSdk 保持 26。三者由 gradle.properties 的 androidCompileSdk、androidTargetSdk、androidMinSdk 统一声明，通过 providers.gradleProperty 读取；版本目录仅维护依赖与插件版本。

```mermaid
flowchart TB
    App["app · UI / 业务调用方"] --> W["workers · Kotlin/AIDL<br/>Supervisor / RunscEdgeProvider<br/>WorkerService / 角色"]
    W --> Core["core · Go / gVisor<br/>sentry / gofer"]
    W --> Shim["a64shim · executor<br/>Rust DBT / 执行线程过滤"]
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
| Go角色实现 | core/pkg/roles/{sentry,gofer}，对象仍为Sentry/Gofer |
| Go宿主接缝 | core/pkg/hosted/{host,proxy,control}；仅宿主/地址空间代理，不识别组件槽 |
| 静态资源 | core/assets 的 Resources/ResourceManager；Sentry Runtime 负责 guest 只读装载 |
| DBT 持久缓存 | Rust runtime::cache 在后台直接管理 App 共享 cache.db 的 BLOB 与预算；[缓存架构](../storage/cache/architecture.md) |
| 映射关联同步 | core/pkg/hosted/files 与 Rust runtime::files；FilesUpdated 同步交付和回收，见[映射文件](../ipc/mapping-files.md) |
| 原生导出 | core/bind/roles_android_arm64.go、gomobile/UniFFI重新生成 |
| rootfs / 程序输入 | 调用方事先准备目录,通过 OCI 提供;Gofer 不安装软件,见[rootfs](../runtime/rootfs.md) |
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

注解仅保留count/name；保留合法值、Service基类与重复组件/进程名冲突校验。生成manifest只含普通Service名称、process和exported=false，不输出isolatedProcess字段，不生成安全/角色逻辑。统一WorkerService组件池上限512，所有角色共用；不会预启动512个进程。

新增角色实现Role及公开无参Factory，Factory标注AutoService(RoleFactory::class)，SPI元数据由Google处理器生成，不改Service KSP或组件组。RoleFactoryRegistry从APK加载全部Factory，按WorkerLaunch的RoleKey查map并创建Role；seccomp只在Rust执行线程安装，KSP不决定过滤策略。Supervisor 是唯一 FGS；workers 的 CLI Provider 位于同一 :supervisor 进程,只绑定并使用公开 AIDL。Worker 只按需绑定,不增加角色 FGS。

ci/lint-rules只参与质量检查，不进入产品依赖。

SupervisorService 与无参 open 的 WorkerService 均继承 ComponentService，由它提供 LifecycleOwner 与 lifecycleScope 生命周期根。AMS 创建 KSP 生成的 WorkerService 子类；没有构造器注入或空抽象基类。WorkerLaunch 通过 IntentCompat.getParcelableExtra 按明确类型读取，不保留旧 Parcelable 重载的弃用抑制。

KSP 沿用原生成链：通过 manifest.out 指定生成的 AndroidManifest.xml，AGP 合并该贡献文件；组件类与索引保留原 KotlinPoet 输出方式，仅去掉 isolated 功能。RoleFactory 的 SPI 由 AutoService/kapt 生成，既有 processJavaRes 任务直接读取 Kapt.classesDir 中的注册文件；不新增 stageRoleServices 任务、暂存目录或 AGP 内部路径依赖。gomobile 的 AAR/源 Jar 仍按构建变体管理。

角色注册的具体构建/无参定义/Runtime/混淆边界见[Role框架](../workers/roles.md)。Android角色模块使用官方legacy-kapt与既有Google AutoService；不手写SPI配置或角色注册列表。

Protobuf 的源目录、固定工具版本及 Go/JVM/Rust 输出见[生成](../development/protobuf.md)。workers 的 RunscEdgeProvider 会话使用 :proto 的 grpc-kotlin 存根和 OkHttp transport；Mac CLI 使用 Go gRPC 与 adb reverse；Executor 引导由同一 schema 生成三种语言类型。它们不改变 Service KSP、SPI 打包或现有 gomobile/UniFFI 变体机制。
