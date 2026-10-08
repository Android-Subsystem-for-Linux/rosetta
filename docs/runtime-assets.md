# x64loader 运行资源 · 目标方案 review

[本轮一次性总 review](target-review.md) · 专题详情以总稿统一裁定。

[assets 布局](assets-layout.md) · [架构图](target-architecture.md) · [实施](implementation-review.md) · [清理](cleanup-files.md)

**铁律：Go mobile 产品运行时所有 x64loader 载荷只从 APK assets API 读取。不得另建宿主文件副本，不得从解包目录、临时文件或已 unlink 的载荷副本读取；非 Go mobile 的程序/测试按用户明确授权使用编译时 go:embed 的同源资源；这不是宿主解包文件入口。其他测试和兼容路径无自行豁免。技术点与此冲突时立即报告，取得用户确认后再处理。**

部署直接卸载旧 APK 后重装，从空应用数据开始。不实现旧载荷目录迁移、扫描、启动清理或兼容复用；删除的源码是解包实现、宿主 bind 及其引用。

本轮按用户澄清不审议或改变 MemoryFile 后端降级。这里约束载荷来源和应用主动解包/复制的行为，运行资源继续按 guest tmpfs 机制管理。

```mermaid
flowchart TB
    Mobile["Go mobile assets 后端"] --> Manager["统一资源管理 / Resources"]
    Standalone["非 Go mobile embed 后端"] --> Manager
    Manager --> Loader["Runtime：仅访问资源抽象"]
    Loader --> Blob["内存 blob / 读取缓冲"]
    Blob --> Tmp["独立 guest 资源 tmpfs"]
    Tmp --> Seal["完整装载后只读"]
    Seal --> VFS["guest sysfs 内单点挂载<br/>/sys/kernel/x64loader"]
    VFS --> Release["容器 Kernel 释放后回收"]
    Root["Gofer 原宿主 rootfs"] --> VFS
```

| 资源 | guest 路径 | 来源 / 生命周期 |
|---|---|---|
| loader ELF | /sys/kernel/x64loader/box64 | 统一 Resources → 内存 / 独立 guest tmpfs；只读、可执行 |
| glibc / ELF 加载器 | /sys/kernel/x64loader/lib | 原 assets 文件名，ELF 解释器直接引用 ld-linux-aarch64.so.1；不生成 ld 别名 |
| box64rc | /sys/kernel/x64loader/lib/box64rc | 同上；只读 |
| 许可证 | /sys/kernel/x64loader/licenses | 同上；只读 |
| REVISION / SHA256SUMS | /sys/kernel/x64loader/REVISION、SHA256SUMS | 与 assets 相同结构，随整棵静态资源树只读挂载 |

Rootfs 直接由 Gofer 提供，无根 overlay/COW 上层。静态资源只挂一次到 guest /sys/kernel/x64loader，目录树保持 core/assets/files/x64loader 的结构，box64 不改名。独立资源 tmpfs 不承担 rootfs 的写入副本。

```mermaid
flowchart LR
    Sys["构造本容器的 guest sysfs"] --> Point["在未挂载的 sysfs 内<br/>准备 kernel/x64loader 空节点"]
    Point --> MountSys["挂载 /sys，保留声明的只读属性"]
    Assets["assets API / 同源 embed"] --> Tree["完整装载原资源树，封为只读"]
    MountSys --> Attach["将整棵资源 tmpfs<br/>挂到预备节点"]
    Tree --> Attach
    Attach --> Guest["允许 guest 启动"]
```

复用上游 kernfs 的合成挂载点接口，不修改 sysfs/LISAFS/systrap 协议。/sys 必须是 guest sysfs；未声明时补齐，声明为其他文件系统时明确报错。静态资源节点不在宿主 rootfs 创建；不为这次目录竞争全局切换 Gofer 缓存策略。

```mermaid
sequenceDiagram
    participant S as Sentry / Runtime
    participant A as Resources / 统一资源抽象
    participant T as 独立 guest tmpfs
    participant V as guest VFS
    S->>T: 创建未发布的资源挂载
    S->>A: Open/ReadFile：清单、ELF、库与配置
    A-->>S: 运行时读取字节
    S->>T: 保留 assets 文件树，写入资源并设置权限
    S->>T: 封为只读
    S->>V: 在指定 guest 路径挂载资源节点
    S->>S: 关闭资源流，释放临时读取缓冲
    V-->>S: Kernel 终结后释放挂载 / inode / 引用
```

guest 可见前必须完整装载并封为只读；加载失败释放半成品，不切换到宿主副本。普通 /proc、/sys 等空挂载目录在 rootfs 准备阶段完成；x64loader 节点在本容器 sysfs 构造阶段完成。OCI 不得覆盖资源子树；不复制 assets 到宿主，不恢复根上层。

/var/cache/x64loader 按普通 rootfs 路径访问，不额外挂 tmpfs，不自动创建目录、设置权限或绕过只读限制。默认由 Gofer 访问宿主 rootfs；缓存文件按 rootfs 生命周期保留。用户提供的普通 OCI 挂载仍照常生效。该目录不能作为 assets 输入替代，也不能放 assets 解包副本。

| 明确撤销的方案 | 目标替代 |
|---|---|
| runtime_arm64.go 的 Prepare/Bundle 与 os.MkdirTemp/os.OpenFile/io.Copy/os.Rename 解包发布 | assets API → 内存 blob / 独立 guest tmpfs |
| Sentry.Boot 调用 systemruntime.Prepare | Runtime 的 guest 内存资源装载步骤 |
| <dataDir>/files/system-runtime 与 .system-runtime-* | 无宿主持久/临时载荷目录 |
| 从宿主解包目录追加 loader/lib/licenses 的只读 OCI bind | guest VFS 挂载独立 tmpfs 的资源节点 |
| 以测试、临时或 unlink 为理由读取另一份载荷文件 | 无自动例外，先报告并确认 |

**已裁定的非 Go mobile 供给：**ROSETTA_X64LOADER_DIR 原本让没有 JVM/Context 的 Android shell Go 测试从预先推送的目录读取载荷；该目录输入删除。测试保留，改为编译时 go:embed 读取与 APK 同源的资源，经同一装载逻辑提供到 guest tmpfs。移动 assets API 路径仍需要 Android 测试环境验证；embed 测试成绩不能冒充 assets API 的验证。这两种后端均按已批准范围实施。


验收分别检查 Go mobile 产品 assets API 输入、standalone 同源 embed 输入、无宿主载荷复制、全部资源装载后只读、Kernel 退出释放、只读 rootfs 不被写入、路径冲突与加载失败清理。同时验证 Runtime 不直接调用 assets/embedded API、不出现后端判断。校验既有 assets 的供给不等于授权新增 x64 构建或运行工作量。
