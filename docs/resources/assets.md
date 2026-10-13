# 统一资源供给与 guest 挂载

[文档目录](../README.md)

**XML、配置与载荷保持独立资源文件，单一源目录。Go mobile 产品通过 assets API 读取；非 Go mobile 程序/测试通过编译时 go:embed 读取同一份资源。业务层只访问统一资源抽象，不选择、识别或直接调用具体后端。禁止手工内联内容、环境变量目录、运行时解包或宿主副本输入。**

```mermaid
flowchart TB
    Entry["构建 / 初始化入口"] --> Manager["统一 ResourceManager<br/>向业务提供 Resources 接口"]
    Manager --> Mobile["私有 Go mobile assets 后端"]
    Manager --> Embed["私有 go:embed 后端"]
    Files["单一资源源目录"] --> Mobile
    Files --> Embed
    Runtime["Runtime 资源装载"] -->|"Resources.Open / ReadFile"| Manager
    Schema["FileBackend 共享 schema"] -->|"Resources.ReadFile"| Manager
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

Go 业务层仅使用 Resources。例如文件元数据组件读取 schema/shared.sql，Runtime 读取 x64loader/SHA256SUMS 或打开 loader/lib 的流。上层接口不出现 AssetManager、embed.FS、后端枚举、构建标签或 Android Context；不允许按“是否 Android/是否 embed”分支。

资源不存在、读取失败、后端未初始化通过同一错误契约返回，不吞错或改走宿主路径。大载荷使用 Open 流式读取；文本由消费组件按生命周期处理。Manager 不在后台扫描、不解包，不无条件缓存全部 blob。清单与文本解析留在各自消费类内，统一管理负责供给。

| 资源 | 消费者 | 供给 |
|---|---|---|
| schema/shared.sql | Room 建库回调 / FileBackend 文件后端 | 同一 SQL 文件；Room 经 APK assets 读取，FileBackend 经 Resources 读取 |
| x64loader/* | Runtime | 读取后在独立 guest tmpfs 装载，只读发布 |
| 其他 XML / 配置 / 静态文本 | 所属组件 | 统一 Resources 供给，由 ResourceManager 管理后端；业务不识别后端 |

资源文件集中在 core/assets/files，包含 schema 与 x64loader；Resources、ResourceManager 与私有后端位于 core/assets。[共享 schema](../../core/assets/files/schema/shared.sql)只有一份源文件。APK 构建在 core/build 下组装该树，并以[官方 Box64 源码构建](../dbt/box64-source.md)替换 loader、原版配置与许可证，重新生成版本及校验清单；不在手写源码目录生成构建产物。standalone 的 go:embed 使用资产制备脚本从同一官方提交刷新的 files 子树。不维护 Go 内联文本或第二份手写资源。

| 环境 | 后端选择与失败行为 |
|---|---|
| Go mobile / APK | 显式产品构建选择 assets API；先初始化 Android Context，不在 Go init 读资源；缺失/失败报错，不默默使用 embed |
| Android shell 的 Go 测试 | standalone 构建选择 embed；虽然 GOOS=android，但没有 JVM/Context，不调用移动 assets 初始化 |
| 其他非 Go mobile 入口 | embed；资源随二进制提供，不依赖工作目录或环境变量 |

选择只发生在构建/初始化层，对业务隐藏；使用 rosetta_mobile_assets build tag，使产品不同时携带两份完整载荷。gomobile bind 显式传入该标签；质量检查覆盖产品与 standalone 两种构建。不能将“APK 资源读失败”误判成 standalone，也不能只根据 GOOS 选择后端。

AndroidGoLab/ndk 是 Go mobile 已有 API 的补充；mobile 后端沿用 x/mobile/asset，统一管理不另造 JNI 接入。

## 运行资源挂载

| 资源 | guest路径 | 形式 |
|---|---|---|
| loader ELF | /sys/kernel/x64loader/box64 | 原文件名，只读/可执行 |
| glibc / ELF加载器 | /sys/kernel/x64loader/lib | 原assets文件名，直接引用ld-linux-aarch64.so.1，无ld别名 |
| box64rc | /sys/kernel/x64loader/lib/box64rc | 原路径，只读 |
| licenses / REVISION / SHA256SUMS | /sys/kernel/x64loader下对应原目录/文件 | 原assets文件树，只读 |

Box64 的 ELF interpreter 与 `DT_RPATH` 都固定指向本资源树的 `lib`。原生依赖不依靠向 guest 环境注入 `LD_LIBRARY_PATH`；Box64 以空环境重新 exec 自身时也能装载附带 glibc，guest 自己的库搜索变量保留原值。构建使用固定官方源码，只调整 ELF 装载元数据并校验依赖闭包，不复制资源到 Android 宿主文件系统。

原生库闭包包含 glibc 延迟装载的 ARM64 `libgcc_s.so.1`，用于 pthread 退出、取消与展开；它与许可证一起作为固定版本、固定校验和的资产供给。x64 测试 rootfs 里的 x86_64 libgcc 不能替代这个原生库。

```mermaid
flowchart LR
    Sys["本容器未挂载的guest sysfs"] --> Point["准备kernel/x64loader空节点"]
    Point --> Mount["挂载/sys，保留声明只读属性"]
    Asset["完整装载assets原树"] --> ReadOnly["封只读"]
    Mount --> Attach["资源tmpfs单点挂到预备节点"]
    ReadOnly --> Attach
    Attach --> Guest["允许guest启动"]
```

复用上游kernfs合成挂载点能力，不改sysfs/LISAFS/systrap协议。未声明/sys时补guest sysfs；声明为其他文件系统时明确报错。资源节点不在共享宿主rootfs创建，不全局切换Gofer缓存策略。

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
    S->>V: 挂到预备的/sys/kernel/x64loader
    S->>S: 关闭流，释放读取缓冲
    V-->>S: Kernel退出释放挂载/页面/引用
```

失败时不发布半成品、不改用宿主资源副本。OCI不能覆盖资源子树；普通/proc、/sys等挂载准备遵循原行为，x64loader节点在本容器sysfs构造阶段完成。

/var/cache/x64loader是普通rootfs路径，不挂专用tmpfs，不自动mkdir或设置权限，不绕过只读限制。默认真实数据由Gofer访问，持久性服从底层rootfs；用户声明的普通OCI挂载仍生效。该目录不成为assets来源。

产品assets API与standalone embed分别验证；embed成绩不替代APK环境。检查原树/只读/退出回收、只读rootfs、冲突和加载失败，以及无直接后端调用/宿主载荷复制。资源供给验证与[x64 程序验证](../dbt/box64.md)分别记分；x64 实验同样不得复制 assets 到宿主。

旧应用数据通过卸载重装移除，无目录迁移/扫描/启动清理。
