# 宿主文件虚拟元数据

[文档目录](../../README.md)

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
| rootfs / bind | 直接操作原宿主文件；OCI readonly 与宿主拒绝保留；无 root overlay、上层、COW 或副本回退 |
| DB 范围 | 仅真正的宿主 inode；tmpfs、Gofer synthetic 节点和 stdio 不入库；stdio 使用原 VirtualOwner |
| gVisor 修改 | 可选扩展接口及明确钩子；无扩展保留原逻辑；具体接入范围见扩展契约 |
| 协议 | pkg/lisafs 的消息、布局、编解码与协商保持上游；不追加元数据 RPC，不用魔法 xattr 传控制命令 |
| 实现位置 | SQL、缓存、事务和虚拟元数据行为在 core/pkg/sentry/extensions/filemetadata；不进入通用 VFS/auth 或 Gofer 服务器 |

普通 read/write/mmap 不新增 SQL 或元数据 IPC。扩展已启用但 DB 出错时返回错误，不伪装成“扩展不存在”而调用真实 chmod/chown/xattr。

## 操作与权限

**Sentry 直接维护 guest 元数据；真实文件内容继续由原 Gofer 操作。元数据请求不改变真实 UID/GID、mode、ACL 或 xattr。**

```mermaid
flowchart TB
    Req["guest 请求"] --> Auth["原 guest 权限 / readonly / capability helper"]
    Auth --> Kind{"操作内容"}
    Kind -->|"虚拟元数据"| Gate["无副作用确认宿主管理范围"]
    Gate --> Tx["Sentry 本地 DB 事务"]
    Kind -->|"真实文件操作"| Host["原 LISAFS / Gofer / 宿主内核"]
    Host --> Result["实际结果 / errno"]
```

| 请求 | 目标 |
|---|---|
| stat | owner/mode/虚拟 ctime 取扩展；类型、dev/ino、大小与数据属性沿真实文件 |
| chmod / chown / chgrp | 只改 DB；原 POSIX 授权与特权清除规则 |
| xattr / ACL | Sentry 本地 Get/Set/List/Remove；无宿主 fallback 或真实属性写入 |
| open / read / write / truncate / mmap | 原 guest 授权 + 原宿主操作；宿主拒绝保留；已获准 FD 不逐 I/O 重新查库 |
| create / mkdir | 原 guest owner、umask、SGID/default ACL；原消息使用宿主身份创建，随后登记 guest 属性 |
| link / rename / unlink | 原目录/黏滞位检查及原宿主操作；同 inode 共享元数据与生命周期 |

宿主节点首次导入：应用 UID/GID 对应 guest 0，无法对应的 owner 为 overflow 65534；mode 从真实属性初始化，虚拟 ACL/xattr 初始为空。此后 DB 是 guest 元数据权威。DB ID 是本 Kernel 虚拟初始域的 ID，guest 子 namespace 由原 helper 转换，不映射到 Android UID。

```mermaid
flowchart LR
    ACL["access/default ACL"] --> Helper["原 PosixACL helper"]
    Chmod["chmod"] --> Helper
    Helper --> Atomic["mode + ACL 同一事务"]
    Atomic --> View["同 inode / 全部别名共享快照"]
```

| 属性 | 规则 |
|---|---|
| user.* | 原文件类型、权限与 sticky 规则；DB 字节值 |
| trusted.* | 原 guest 初始域 CAP_SYS_ADMIN；非特权 List 隐藏 |
| system.posix_acl_access/default | 专用 ACL 字段；真正用于授权、chmod mask 与继承，不存第二份 |
| security.capability | 原 FixupVfsCapDataOnSet/Get、exec 与 KillPriv；初始域 root ID |
| 其他 system/security | 未实现的 guest LSM/完整性语义返回 EOPNOTSUPP |

写入、truncate、chown 的特权清除只更新虚拟 mode/capability。普通数据操作不查 SQL；只有原规则要求清除已存在的特权状态时提交元数据变更。

rootfs 与 bind 均无 COW、上层或副本回退。宿主无权 chmod 与无权写数据分别判断；group/ACL 可写但不可 chmod 的文件仍可执行已获准的数据写入。已打开的 O_RDONLY FD 不随虚拟 chmod 变成可写。

宿主管理边界默认限制为应用拥有的节点；确认 OCI readonly、原 Statx 已报告的 immutable/append-only 等限制及原文件引用。不能用真实 chmod/setxattr 试写或临时提升 mode。owner 比较不能证明全部 SELinux/immutable/远端策略；原 StatFS 没有宿主只读标志，目录/symlink 不保证捐赠宿主 FD；已接受不能完整识别宿主只读 bind、SELinux 等限制，不宣称等价模拟宿主 can-chmod。实际数据操作仍保留宿主错误；不为补齐信息改 LISAFS 协议。

新建普通文件的基础宿主 mode 采用0600、目录0700，guest 请求值独立存 DB；真实宿主默认 ACL 可自然继承。具体参数转换与特殊节点纳入创建钩子 review。数据操作和 SQLite 不构成跨系统原子事务；创建登记失败清理新节点，部分成功按实际结果报告。
