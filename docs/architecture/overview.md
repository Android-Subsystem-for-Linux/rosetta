# 总体架构与约束

[文档目录](../README.md)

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

角色是 Worker 的装载内容。[Role框架](../workers/roles.md)一次加载AutoService标注的RoleFactory实现并建立只读map，按需创建带Context的Role。统一管理器处理共同生命周期；Role按业务需要选择DB等能力，框架不强制存储。活进程的 WorkerId、角色、所有者和配置不变。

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

[KSP](modules.md)只生成普通 Service 组件、进程名和索引；模块及包名为 workers / com.github.rosetta.workers。没有 probe 角色、内存能力服务或产品启动探测。

## 固定边界

| 领域 | 约束与详细契约 |
|---|---|
| 管理与存储 | Supervisor 保存固定出生快照，使用挂起管理链；Role 按业务选择 DB。[管理与身份](../workers/management.md)、[公共表结构](../storage/database.md) |
| CLI 与绑定 | RunscBridge 回拨 CLI 的 gRPC 双向流；普通 Kotlin ↔ Go 调用直接类型化，受 gomobile 集合限制的批次使用顶层 proto。OCI 输入与 DB 参数持久化保留 JSON。[gRPC](../ipc/runsc-grpc.md)、[参数与 FD](../ipc/native-bindings.md)、[生成与实施范围](../development/protobuf.md) |
| 安全 | 接受同 UID 权限共享与隔离下降；仅执行线程安装轻量 seccomp，性能冲突时减弱或取消。guest syscall 交给 gVisor，无新增逐访存范围检查。[安全模型](security.md) |
| 内存 | 直接 memfd，失败返回错误；缓存 Store 内容封印，Load 返回已有 FD 与长度。[内存文件](../runtime/memory.md)、[缓存 FD](../storage/cache/fd.md) |
| 原生协议 | systrap 消息、寄存器、Context、队列、futex 与映射顺序保持上游；同一 ExecutorControl 提供 Tgkill、DeliverMappingFd、CacheUpdated。[systrap](../dbt/systrap.md)、[控制接口](../ipc/executor-control.md) |
| 缓存 | Ledger 全量、CacheUpdated 增量、Load/Store 内容、Remove 删除；热访问只查本地账本，按容器业务分区。[完整参数](../storage/cache/protocol.md)、[同步](../storage/cache/ledger.md)、[存储](../storage/cache/storage.md) |
| 资源 | 统一 Resources；产品经 APK assets API，standalone 经同源 embed。assets 绝不复制成宿主资源文件；原树挂 /sys/kernel/x64loader 独立只读 guest tmpfs，随 Kernel 释放。[供给与挂载](../resources/assets.md) |
| rootfs | 原 Gofer rootfs，无根 overlay/COW 或权限失败副本；/var/cache/x64loader 为普通 rootfs 路径。[文件行为](../storage/metadata/overview.md#操作与权限)、[资源路径](../resources/assets.md#运行资源挂载) |
| 文件元数据 | Sentry 可选树外扩展直接访问共享 DB；缺席走原逻辑，扩展出错不写真实属性；LISAFS 协议不变。[元数据模型](../storage/metadata/overview.md)、[具体钩子](../storage/metadata/extension.md) |
| 宿主兼容 | gVisor 树内 hostcompat 提供同名 API，集中 Android/Linux 许可与限定参数回退。[兼容框架](../compatibility/host.md) |
| 交付 | 卸载重装、空库，无迁移或旧接口适配；[质量门](../development/quality.md)、[验收](../development/validation.md)、[交付与清理](../development/delivery.md) |

部署卸载重装、空库创建，无迁移。TTY 降级暂不做，48TiB MapFixed 不支持，实验 io_uring/nftables 关闭；arm64 优先，x64 工作量另获授权。

本页是架构 review 的统一入口；专题定义具体参数、表结构与算法。架构调整先 review，未知信息缺口不能自动视为授权；资源供给冲突必须先报告确认，不能作为其他重构的顺带变更。内核/systrap 扩展先核实用户态方案，确有必要再取得明确授权。

## API36 能力与测试接入 review

```mermaid
flowchart LR
    Goal["普通 UID / 既定协议"] --> Kernel["根挂载计数<br/>虚拟 cgroup / NIC<br/>原 PTY FD"]
    Goal --> Identity["现有元数据扩展<br/>Connect 使用真实 HostOwner"]
    Kernel --> Runner["原版 ELF / 完整子项<br/>正确夹具、隔离和分片"]
    Identity --> Runner
    Runner --> Verify["定点 → 冻结新产物<br/>失败项 → 完整 baseline"]
```

review 范围分为[内核装配](../runtime/kernel-capabilities.md)与[上游测试接入](../development/upstream-tests.md)。Gofer 正式根覆盖只读空 namespace 根，没有 rootfs COW；cgroup/NIC 只属于 guest；HostOwner 使用既有可选扩展，LISAFS 布局与处理协议不改。测试夹具使用真实 App UID/SELinux 域，PTY 经现有 Binder stdio FD 接入。

前提和已定位 bug 先修，端口/信号/吞吐异常按定点证据处理，不承诺配置即可全部通过。TTY 降级仍不在范围内；真实 ioctl/文件权限错误保留。具体文件、子项覆盖、单目标 600 秒与 Jobs2 规则在上述两页；架构 review 前只修订文档。

## Protobuf / gRPC review

```mermaid
flowchart LR
    CLI[runsc CLI · gRPC server] <-->|Attach 双向流| Bridge[Supervisor · RunscBridge]
    Bridge --> API[既有容器 / Worker API]
    API --> Role[Kotlin 角色]
    Role <-->|标量 / 固定快照直接传递| Go[Go 角色]
    Role <-->|集合：同源 PB 批量 bytes| Go
```

review 包括两项契约：[RunscEdge.Attach](../ipc/runsc-grpc.md)恢复历史流方向；[原生边界](../ipc/native-bindings.md)删除多余 JSON。IGofer 接收 PB 请求 bytes，返回 MountDelivery；metadata 使用原 MountBatchMetadata PB 对象，真实 FD 通过 PFD[] 交付。Kotlin ↔ Go 只在最外层编码 LocalMountDelivery，内部直接嵌套原 metadata PB 子消息。Boot/State 不使用 PB，Exec/挂载/使用快照才使用 PB。

必要的 :proto、Buf、Gradle/CMake 与依赖恢复逐文件列在[实施范围](../development/protobuf.md#明确修改范围)；不改 KSP/AutoService 生成链、角色与数据库模型、资源来源、systrap/LISAFS 或 D-Bus/cache。review 前不实施、不运行 baseline。
