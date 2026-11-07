# 统一资源供给与 guest 挂载

[文档目录](../README.md) · [术语表](../guide/glossary.md)

XML、配置和运行载荷统一放在 `core/assets/files/`。APK 通过 Android assets API 读取，独立程序与测试通过 `go:embed` 将同源资源编入二进制；消费者使用同一 Resources 接口。

这些是框架运行资源。用户程序及其依赖由调用方放入 [rootfs](rootfs.md)，两者有不同的来源和生命周期。运行资源直接进入内存，不另存为宿主文件副本。

```mermaid
flowchart TB
    Entry["构建 / 初始化入口"] --> Manager["统一 ResourceManager<br/>向业务提供 Resources 接口"]
    Manager --> Mobile["私有 Go mobile assets 后端"]
    Manager --> Embed["私有 go:embed 后端"]
    Files["单一资源源目录"] --> Mobile
    Files --> Embed
    Runtime["Runtime 资源装载"] -->|"Resources.Open / ReadFile"| Manager
    Schema["appfs schema"] -->|"Resources.ReadFile"| Manager
    Other["其他资源消费者"] -->|"同一抽象"| Manager
```

| 抽象 | 契约 |
|---|---|
| Resources.Open(name) | 只接收统一的相对资源名；返回可读、可 seek、可关闭的流；调用者关闭句柄 |
| Resources.ReadFile(name) | 返回资源字节；供 XML、配置与清单使用，语义与 Open 一致 |
| ResourceManager | 管理资源命名、后端初始化、统一错误和句柄取得；其私有后端实现上述读取能力 |
| 初始化入口 | 选定构建对应的后端，建立一个 Resources 实例，注入各业务组件；实例存活期间后端不切换 |

业务接口：

```go
type Resources interface {
    Open(name string) (io.ReadSeekCloser, error)
    ReadFile(name string) ([]byte, error)
}
```

Open 每次返回独立的读取位置，Close 只关闭本次句柄；资源内容不可写。ReadFile 返回调用者拥有的字节副本，修改结果不影响后续读取。两后端保持同一资源名、读取/seek/EOF/关闭语义和错误契约。目录清单由消费类从独立清单资源解析，不为某个后端向业务暴露目录扫描或平台类型。

Go 业务层仅使用 Resources。例如 appfs 读取 schema/filesystem.sql，Runtime 读取 xta64/SHA256SUMS 或打开 xta64/lib 的流。上层接口不出现 AssetManager、embed.FS、后端枚举、构建标签或 Android Context；不允许按“是否 Android/是否 embed”分支。

资源不存在、读取失败、后端未初始化通过同一错误契约返回，不吞错或改走宿主路径。大载荷使用 Open 流式读取；文本由消费组件按生命周期处理。Manager 不在后台扫描、不解包，不无条件缓存全部 blob。清单与文本解析留在各自消费类内，统一管理负责供给。

| 资源 | 消费者 | 供给 |
|---|---|---|
| schema/filesystem.sql | appfs 原生 VFS | filesystem.db 的表定义；只由 Go 经 Resources 读取 |
| xta64/* | Runtime | 读取后在独立 guest tmpfs 装载，只读发布 |
| 其他 XML / 配置 / 静态文本 | 所属组件 | 统一 Resources 供给，由 ResourceManager 管理后端；业务不识别后端 |

资源文件集中在 core/assets/files，包含 schema 与 xta64；Resources、ResourceManager 与私有后端位于 core/assets。[文件系统 schema](../../core/assets/files/schema/filesystem.sql)只有一份源文件。APK 构建直接打包该静态资源树；xta64 资源的来源与更新见 [Box64](../x64/box64.md#资源与固定版本)。standalone 的 go:embed 使用同一个 files 子树。不维护 Go 内联文本或第二份手写资源。

| 环境 | 后端选择与失败行为 |
|---|---|
| Go mobile / APK | 显式产品构建选择 assets API；先初始化 Android Context，不在 Go init 读资源；缺失/失败报错，不默默使用 embed |
| Android shell 的 Go 测试 | standalone 构建选择 embed；虽然 GOOS=android，但没有 JVM/Context，不调用移动 assets 初始化 |
| 其他非 Go mobile 入口 | embed；资源随二进制提供，不依赖工作目录或环境变量 |

选择只发生在构建/初始化层，对业务隐藏；使用 rosetta_mobile_assets build tag，使产品不同时携带两份完整载荷。gomobile bind 显式传入该标签；质量检查覆盖产品与 standalone 两种构建。不能将“APK 资源读失败”误判成 standalone，也不能只根据 GOOS 选择后端。

AndroidGoLab/ndk 是 Go mobile 已有 API 的补充；mobile 后端沿用 x/mobile/asset，统一管理不另造 JNI 接入。

## 运行资源挂载

| 资源 | guest 路径 | 形式 |
|---|---|---|
| 加载器 ELF | /sys/kernel/xta64/loader | assets 内为 `xta64/loader`，只读/可执行 |
| glibc / ELF 加载器 | /sys/kernel/xta64/lib | 原 assets 文件名，直接引用 ld-linux-aarch64.so.1，无 ld 别名 |
| box64rc | /sys/kernel/xta64/lib/box64rc | 原路径，只读 |
| licenses / REVISION / SHA256SUMS | /sys/kernel/xta64 下对应原目录/文件 | 原 assets 文件树，只读 |

Box64 的装载适配（interpreter、`DT_RPATH`、空环境 exec）与原生库闭包见 [Box64](../x64/box64.md#装载适配)。

```mermaid
flowchart TB
    Sys["本容器未挂载的guest sysfs"] --> Point["准备kernel/xta64空节点"]
    Point --> Mount["挂载/sys，保留声明只读属性"]
    Asset["完整装载assets原树"] --> ReadOnly["封只读"]
    Mount --> Attach["资源tmpfs单点挂到预备节点"]
    ReadOnly --> Attach
    Attach --> Guest["允许guest启动"]
```

复用上游 kernfs 合成挂载点能力，不改 sysfs/systrap 协议或 appfs 接口。未声明/sys 时补 guest sysfs；声明为其他文件系统时明确报错。资源节点不在共享宿主 rootfs 创建，不全局切换 appfs 缓存策略。

```mermaid
sequenceDiagram
    participant S as Sentry Runtime
    participant R as Resources
    participant T as 独立guest tmpfs
    participant V as guest VFS
    S->>T: 创建未发布资源树
    S->>R: Open/ReadFile：清单、ELF、库与配置
    R-->>S: 运行时字节
    S->>T: 保留原目录/文件名，装载并封只读
    S->>V: 挂到预备的/sys/kernel/xta64
    S->>S: 关闭流，释放读取缓冲
    V-->>S: Kernel退出释放挂载/页面/引用
```

失败时不发布半成品、不改用宿主资源副本。OCI 不能覆盖资源子树；普通/proc、/sys 等挂载准备遵循原行为，xta64 节点在本容器 sysfs 构造阶段完成。

/var/cache/x64loader 是普通 rootfs 路径，不挂专用 tmpfs，不自动 mkdir 或设置权限，不绕过只读限制。默认真实数据由 appfs 访问，持久性服从底层 rootfs；用户声明的普通 OCI 挂载仍生效。该目录不成为 assets 来源。

产品 assets API 与 standalone embed 分别验证；embed 成绩不替代 APK 环境。检查原树/只读/退出回收、只读 rootfs、冲突和加载失败，以及无直接后端调用/宿主载荷复制。资源供给验证与 [x64 程序验证](../development/x64-validation.md)分别记分；x64 实验同样不得复制 assets 到宿主。
