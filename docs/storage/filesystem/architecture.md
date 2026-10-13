# FileBackend · 文件后端架构

[文档目录](../../README.md) · [后端与接缝](backend.md) · [实现与验收](implementation.md)

**directfs 通过树外 FileBackend 后端统一原生文件操作、必要的虚拟属性和 PRoot 风格 l2s。同一宿主 inode 只有一份共享属性，不按容器建立属性视图。**

## 一层文件后端

```mermaid
flowchart TB
    Guest["guest syscall"] --> VFS["Sentry：原 VFS / 权限算法 / inode 缓存"]
    VFS --> Direct["directfs：本地文件前端"]
    Direct --> Local["Sentry 内 FileBackend"]
    Direct -->|"保留的挂载 / socket 路径"| LISA["原 LISAFS"]
    LISA --> Proxy["Gofer 内 FileBackend<br/>同一份 Go 实现"]
    Local --> Native["宿主 FD / 真实文件 / mode"]
    Proxy --> Native
    Local --> Links["树外 l2s<br/>App 共享 256 桶<br/>固定承载文件 / 直接软链接"]
    Proxy --> Links
    Local --> DB[("同一个 rosetta.db<br/>按真实 dev/ino 共享<br/>所有权 / xattr / l2s 计数")]
    Proxy --> DB
```

FileBackend 是 `core/pkg/filebackend` 中的文件后端，不是新进程或新的 VFS。它在实际读取/修改文件属性的同一层访问 DB。Sentry 的 VFS 不直接查询 SQL，也不维护另一份覆盖真实 mode/ACL 的完整元数据模型。

DB 连接出现在哪个进程，取决于文件操作在哪执行：directfs 的后端在 Sentry，保留的 LISAFS 后端在 Gofer。两边共用代码、schema 和文件身份规则，不各写一套元数据实现。

Gofer 保留现有角色及与 Sentry 的一对一关系，继续交付挂载根 FD、处理原 LISAFS 保留的 socket/根节点操作。本方案不删除、合并或重新定位 Gofer Worker。

## 为什么需要适配

| 路径 | 能否原样满足目标 | 依据 |
|---|---|---|
| 上游 directfs | 不能作为完整产品路径直接启用 | 创建与 chown 使用真实宿主 UID/GID；查找、stat、getdents 等直接调用宿主，会绕过 Gofer 中的 l2s/虚拟属性 |
| directfs + FileBackend | 产品路径 | 在文件操作边界接入同一后端，保留原 VFS、缓存与数据 FD 路径；需要明确的树内接缝 |
| LISAFS + Gofer FileBackend | 保留路径 | 在 Gofer 中使用同源后端处理挂载和 socket 等保留操作,LISAFS 协议保持上游 |

普通 App UID 能直接操作自己有权访问的文件；它没有上游 directfs 启动环境中的宿主特权。产品不申请真实 user namespace 或额外 capabilities，仍以真实宿主权限为上限。directfs 的可用性和性能由设备测试验证,不能仅据源码审计下结论。

现有 Gofer 已在同一个 App UID 下执行底层文件调用。将相应调用放到 Sentry 内不会自动获得更多权限；真正需要适配的是 guest 身份、DAC 与 l2s 的呈现，不能继续调用真实 fchown 来表达 guest owner。

复用的是上游的目录 FD 访问模型与原文件系统前端，不套用 runsc 的特权启动、mount namespace 或 pivot_root 流程。AMS/普通 UID 与现有虚拟根装配保留；缺少的 guest 语义由文件后端适配。

## 宿主与虚拟操作分工

| 语义 | 权威与实现 |
|---|---|
| mode、内容、大小、时间、真实 dev/ino | 宿主文件；chmod 必须真实执行，不能改 DB 代替成功 |
| guest 进程 UID/GID / capabilities | 原 gVisor 内核，不映射为 Android 进程身份 |
| 文件 guest UID/GID | 默认投影加稀疏 `file_ownership` 覆盖，见[所有权](../metadata/overview.md) |
| guest xattr | 保留已有 DB 后端与字节值语义，访问移入文件后端；不改为宿主 user.*，不为值长度修改 LISAFS |
| guest POSIX ACL | 宿主文件采用上游 Gofer 的支持边界，撤掉完整虚拟 ACL；tmpfs 的原能力保留 |
| 伪 root 的 DAC 适配 | App 自有且可 chmod 的对象，必要时临时补 owner 位并恢复，具体规则见[DAC](../metadata/dac.md) |
| 硬链接模拟 | 保留 PRoot 的原 inode 与透明名字思路；固定 256 桶目录兼任 flock 锁载体，固定承载文件名、直接软链接，DB 每个对象一行计数，见[l2s](../hardlinks/architecture.md) |

**表名和字段职责见[存储契约](../metadata/storage.md)。** mode、虚拟所有权、xattr 和 l2s 数量都随原宿主 inode 共享。file_ownership/file_xattrs 以 host_dev/host_ino 关联，不含 container_id；不同 rootfs 中的不同 inode 自然独立。容器删除不删除共享文件属性。

## 固定边界

- LISAFS 消息、字段、编解码和协商保持上游；不新增元数据 RPC。
- 不改 VFS/auth 的权限算法，不复制一套 guest VFS；DB、l2s 与 DAC 具体逻辑在树外。
- 原 systrap、映射 FD 交付与 DBT 一致性保持原契约；不添加内核通知。
- 不恢复 root overlay/COW、isolated、probe、MemoryFile 降级或资源落盘；x64loader 仍由 assets API 提供到独立只读 guest tmpfs。
- 未完成操作由[恢复协议](recovery.md)协调;不建立全树扫描或永久路径/FD 镜像。无数据迁移，卸载重装。

## 依据

上游 [Directfs 说明](https://gvisor.dev/blog/2023/06/27/directfs/)解释了通过目录 FD 避免 Gofer 往返的方式及其宿主权限环境；上游收益不能直接转记为 Android 性能结论。固定基线的 `directfs_inode.go` 中，创建后实际调用 fchown，目录查找和属性读取直接调用宿主；已有 Gofer 扩展只提供 LISAFS 后端，不是 directfs 的原生操作扩展。
