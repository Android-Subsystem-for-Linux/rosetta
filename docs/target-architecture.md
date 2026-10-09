# Supervisor / Worker 目标架构

[总 review](target-review.md) · [实施计划](architecture-review.md) · [角色扩展](process-roles.md) · [安全边界](executor-security.md)

**两层进程抽象：Supervisor 管理 Worker；每个 Worker 按出生配置装载一个固定角色。所有 Worker 使用普通应用 UID。**

```mermaid
flowchart TB
    subgraph Supervisor["Supervisor · Kotlin / Room · 唯一产品 FGS"]
        C["容器编排 / 恢复 / 删除"] --> M["WorkerManager<br/>统一 ID、生命周期 / 512组件池"]
    end
    subgraph Workers["Worker · 普通 Android Service 进程"]
        WS["WorkerService<br/>一个实例，一个固定角色"]
        WS --> S["sentry · Go / gVisor"]
        WS --> G["gofer · Go / LISAFS"]
        WS --> E["executor · a64shim / Rust DBT"]
        WS -.-> GPU["gpu · 后续角色扩展"]
    end
    M --> WS
```

角色是Worker的装载内容，不是第三层进程宿主。[Role框架](worker-role-framework.md)一次加载AutoService标注的RoleFactory实现并建立只读map，按需创建带Context的Role。统一管理器处理共同生命周期；Role按业务需要选择DB等能力，框架不强制存储。活进程的 WorkerId、角色、所有者和配置不变。

```mermaid
flowchart LR
    Sup["Supervisor"] --> S["容器 sentry"]
    S <-->|"上游 LISAFS"| G["唯一 gofer"]
    S <-->|"原 systrap + native D-Bus"| E["executor 集合"]
    S --> Pool["原 stub 空闲池<br/>同 sentry，上限 1"]
    Pool --> E
    S --> DB[("rosetta.db<br/>缓存 / 宿主文件元数据")]
    E --> Filter["仅 a64-exec-* 线程<br/>轻量 seccomp / 性能优先"]
    Filter --> Guest["guest 指令 / DBT"]
```

| 对象 | 固定归属与职责 |
|---|---|
| sentry | 一个容器的 Kernel、缓存、文件元数据和地址空间池 |
| gofer | 一个 sentry 的文件服务；内核运行期间一对一 |
| executor | 一个 sentry 的地址空间；guest task 可在原生线程间迁移 |
| 空闲 stub | 原 executor 暂无 guest 使用者；保留 WorkerId、线程、seccomp、共享区与 D-Bus |
| gpu | 实现Role及AutoService标注的Factory，按功能定义参数/业务接口；无需中央登记或Room接入 |
| Android 组件 | 一个统一池；确认旧实例死亡后才能重新分配给任意角色的新实例 |

[KSP](module-layout.md)只生成普通 Service 组件、进程名和索引；模块及包名为 workers / com.github.rosetta.workers。没有 probe 角色、内存能力服务或产品启动探测。

```mermaid
flowchart LR
    S["sentry"] --> MF["普通 memfd<br/>systrap / guest / tmpfs MemoryFile"]
    MF --> E["executor"]
    E --> Pack["sealed memfd<br/>Store 缓存内容"]
    Pack --> S
    S --> Load["Load：已有内容 FD + offset/length"]
    Load --> E
```

[内存文件](memory-files.md)直接创建 memfd；创建失败返回错误。缓存账本通过 Ledger / CacheUpdated 同步，内容通过 Load / Store / Remove；[ExecutorControl](executor-control.md)在同一对象、接口和连接上提供 Tgkill、DeliverMappingFd、CacheUpdated。

```mermaid
flowchart LR
    A["APK assets API"] --> R["Resources / ResourceManager"]
    B["standalone 同源 go:embed"] --> R
    R --> XML["XML / 文本：内存读取"]
    R --> T["独立 guest 资源 tmpfs<br/>完整装载后只读"]
    T --> V["/sys/kernel/x64loader<br/>保留 assets 原树与 box64 文件名"]
    G["Gofer：原宿主 rootfs / bind"] --> VFS["guest VFS"]
    V --> VFS
```

assets 不复制为宿主资源文件；资源随 Kernel 释放。rootfs 直接使用 Gofer，无根 overlay/COW；/var/cache/x64loader 是普通 rootfs 路径。宿主文件的 UID/GID/mode/ACL/xattr 由 Sentry 树外扩展访问共享 DB，LISAFS 协议不变。

安全模型接受同 UID 的权限共享与安全性下降。[执行线程 seccomp](executor-security.md)以少量危险调用拒绝起步，若与性能冲突则减弱或取消新增过滤；不能恢复 isolated UID 隔离。guest syscall 仍由 DBT 交给 gVisor；不新增逐访存范围检查。

部署卸载重装、空库创建，无迁移。TTY 降级暂不做，48TiB MapFixed 不支持，实验 io_uring/nftables 关闭；arm64 优先，x64 工作量另获授权。
