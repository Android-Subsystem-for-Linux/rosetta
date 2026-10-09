# Guest 身份与宿主文件元数据 · 目标方案 review

[目标总 review](target-review.md) · 专题详情以总稿统一裁定。

[行为](file-metadata-design.md) · [数据库](file-metadata-storage.md) · [扩展与钩子](file-metadata-extension.md) · [生命周期](file-metadata-lifecycle.md) · [实施](file-metadata-implementation.md)

**目标：Sentry 的树外元数据扩展直接访问共享 DB；LISAFS 沿用上游。扩展缺席走原逻辑，扩展存在时接管宿主文件的 guest 元数据。**

```mermaid
flowchart TB
    Guest["guest syscall"] --> VFS["Sentry / 原 VFS"]
    VFS --> Select{"本挂载有元数据扩展？"}
    Select -->|有| Ext["core 树外 MetadataStore<br/>原 ACL / capability helper"]
    Ext --> DB[("rosetta.db<br/>file_inodes + file_xattrs")]
    Select -->|无| Default["上游元数据逻辑"]
    VFS -->|"真实文件操作"| L["上游 LISAFS<br/>原消息 / 布局 / FD"]
    Default --> L
    L --> Gofer["Gofer / 固定真实身份"]
    Gofer --> Host["原宿主文件"]
```

| 权威 | 职责 |
|---|---|
| Android / 宿主内核 | 真实身份、SELinux、实际文件访问上限 |
| gVisor 原算法 | guest 身份、capabilities、POSIX 权限、ACL 与子 namespace 转换 |
| Sentry 元数据扩展 | 宿主 inode 的虚拟 UID/GID、mode、ACL、xattr；同容器别名共享快照 |
| Gofer | 原文件服务、真实目录和内容操作；不承担本功能的 DB / 虚拟身份转换 |

Worker使用普通应用UID，正常业务由Sentry访问共享DB；表的写入职责是业务分工，不是内核访问隔离。本功能选择由每个容器的 Sentry 统一维护元数据，避免跨进程同步两份权限状态。

```mermaid
flowchart LR
    S["本容器 Sentry"] --> NS["gVisor 虚拟初始 namespace"]
    NS --> IDs["guest UID/GID / capabilities"]
    IDs --> E["Worker / executor"]
    S --> R["直接 Gofer rootfs / bind"]
    S --> T["独立 tmpfs / 原内存元数据"]
    R --> DB["本容器 DB 分区"]
```

| 固定边界 | 目标 |
|---|---|
| namespace | 默认使用虚拟初始 namespace；guest 自建子 namespace 沿原实现；Android 启动不支持真实 OCI userns/UID/GIDMappings |
| 运行资源 | [assets API → 内存 blob/独立 guest tmpfs](runtime-assets.md)，装载后只读，随 Kernel 回收；不使用宿主载荷目录/bind |
| rootfs / bind | 直接操作原宿主文件；OCI readonly 与宿主拒绝保留；无 root overlay、上层、COW 或副本回退 |
| DB 范围 | 仅真正的宿主 inode；tmpfs、Gofer synthetic 节点和 stdio 不入库；stdio 使用原 VirtualOwner |
| gVisor 修改 | 可选扩展接口及明确钩子；无扩展保留原逻辑；具体接入范围见扩展契约 |
| 协议 | pkg/lisafs 的消息、布局、编解码与协商保持上游；不追加元数据 RPC，不用魔法 xattr 传控制命令 |
| 实现位置 | SQL、缓存、事务和虚拟元数据行为在 core/pkg/sentry/extensions/filemetadata；不进入通用 VFS/auth 或 Gofer 服务器 |
| 其他架构 | Supervisor/Worker两层、固定角色、执行线程seccomp、直接memfd；D-Bus缓存与原systrap按各自契约 |
| 部署 | 卸载重装、空库；无迁移、双写或旧接口适配 |

普通 read/write/mmap 不新增 SQL 或元数据 IPC。扩展已启用但 DB 出错时返回错误，不伪装成“扩展不存在”而调用真实 chmod/chown/xattr。
