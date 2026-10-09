# x64loader 运行资源

[统一资源抽象](assets-layout.md) · [目标图](target-architecture.md) · [清理](cleanup-files.md)

**Go mobile产品的全部x64loader载荷只能从APK assets API读取，不复制成宿主文件，不从副本目录读取。非Go mobile程序/测试使用编译时go:embed的同源资源。任何技术冲突必须先报告并获得确认，不自设测试/临时文件例外。**

```mermaid
flowchart TB
    Mobile["产品：APK assets API"] --> R["Resources / ResourceManager"]
    Embed["standalone：同源go:embed"] --> R
    R --> Blob["读取流 / 内存blob"]
    Blob --> T["独立guest资源tmpfs<br/>普通memfd承载页面"]
    T --> Seal["完整装载后只读"]
    Seal --> V["guest /sys/kernel/x64loader"]
    V --> End["Kernel终结 / 最后引用释放"]
```

资源来源与MemoryFile实现分开：Runtime只访问Resources，字节只进入读取缓冲和guest tmpfs页面；直接memfd不产生宿主解包目录。rootfs仍直接由Gofer提供，无根overlay/COW上层。

| 资源 | guest路径 | 形式 |
|---|---|---|
| loader ELF | /sys/kernel/x64loader/box64 | 原文件名，只读/可执行 |
| glibc / ELF加载器 | /sys/kernel/x64loader/lib | 原assets文件名，直接引用ld-linux-aarch64.so.1，无ld别名 |
| box64rc | /sys/kernel/x64loader/lib/box64rc | 原路径，只读 |
| licenses / REVISION / SHA256SUMS | /sys/kernel/x64loader下对应原目录/文件 | 原assets文件树，只读 |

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

产品assets API与standalone embed分别验证；embed成绩不替代APK环境。检查原树/只读/退出回收、只读rootfs、冲突和加载失败，以及无直接后端调用/宿主载荷复制。供给验证不授权新增x64工作量。

旧应用数据通过卸载重装移除，无目录迁移/扫描/启动清理。全部旧解包/目录输入/宿主bind实现的删除范围见[清理](cleanup-files.md)。
