# 模块、命名与 KSP

[角色](process-roles.md) · [清理](cleanup-files.md) · [质量](code-quality.md)

```mermaid
flowchart TB
    App["app · UI / 客户端"] --> W["workers · Kotlin/AIDL<br/>Supervisor / WorkerService / 角色"]
    W --> Core["core · Go / gVisor<br/>sentry / gofer"]
    W --> Shim["a64shim · executor<br/>Rust DBT / 执行线程过滤"]
    KSP["annotations / ksp<br/>普通Service子类 + 索引 + manifest"] --> W
    Shim --> JNA["UniFFI运行依赖<br/>按executor角色加载"]
```

| 范围 | 目标 |
|---|---|
| Android模块 / namespace / package | workers / com.github.rosetta.workers |
| 共同进程层 | WorkerService、WorkerManager、WorkerId、WorkerLaunch、WorkerConnection、WorkerRef、WorkerInfo |
| 角色层 | RoleFactory接口 / RoleFactoryRegistry / 真实Role；Factory/Arguments/Binder在角色同名类内，AutoService生成SPI |
| 记录层 | Supervisor WorkerStore/WorkerDao公共出生快照 + 容器关系DAO；Role不依赖RosettaDatabase |
| Go角色实现 | core/pkg/roles/{sentry,gofer}，对象仍为Sentry/Gofer |
| Go宿主接缝 | core/pkg/hosted/{host,proxy,control}；仅宿主/地址空间代理，不识别组件槽 |
| 资源与缓存 | core/assets 的Resources/ResourceManager；core/pkg/cache；Sentry为所有者 |
| 原生导出 | core/bind/roles_android_arm64.go、gomobile/UniFFI重新生成 |
| UI / runsc | 统一Worker列表与WorkerId停止；使用新Supervisor组件路径 |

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

新增角色实现Role及公开无参Factory，Factory标注AutoService(RoleFactory::class)，SPI元数据由Google处理器生成，不改Service KSP或组件组。RoleFactoryRegistry从APK加载全部Factory，按WorkerLaunch的RoleKey查map并创建Role；seccomp只在Rust执行线程安装，KSP不决定过滤策略。Supervisor仍为唯一FGS，Worker只按需绑定。

整体更新settings/Gradle、Manifest、包/import、AIDL/Parcelable、app/runsc/脚本/测试和所有生成引用；清理旧build输出后冷构建，不保留processes包壳。ci/lint-rules只参与质量检查，不进入产品依赖。

WorkerService为无参open Service，由AMS创建生成的子类；没有构造器注入或空抽象基类。KSP通过CodeGenerator生成各变体自己的manifest资源；gomobile的AAR/源Jar及SPI暂存也按变体隔离，debug与release不共用可覆盖输出。

角色注册的具体构建/无参定义/Runtime/混淆边界见[Role框架](worker-role-framework.md)。Android角色模块使用官方legacy-kapt与既有Google AutoService；不手写SPI配置或角色注册列表。
