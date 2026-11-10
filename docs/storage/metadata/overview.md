# 文件所有权与权限

[文件系统架构](../filesystem/architecture.md) · [表结构](storage.md) · [DAC](dac.md) · [术语表](../../guide/glossary.md)

**只持久化宿主无法表达的 guest 所有权与已有 guest xattr；真实 mode 由宿主文件保存。同一宿主 inode 在所有容器中使用同一份属性。**

## UID/GID 的必要范围

```mermaid
flowchart TB
    Stat["原始宿主 stat"] --> Map["App UID/GID 默认投影为 guest 0"]
    Map --> Override{"有显式所有权覆盖？"}
    Override -->|无| Default["使用默认结果"]
    Override -->|有| DB["file_ownership：覆盖指定 UID/GID"]
    Default --> Result["appfs 返回 guest stat"]
    DB --> Result
    Result --> VFS["原 gVisor 权限与 namespace helper"]
```

| 情况 | 规则 |
|---|---|
| App 拥有的已有文件 | App UID 对应 guest 0；主 GID 同样投影；不因导入而写一行完整元数据 |
| 其他宿主 UID/GID | 保留其数值，不一律变成 65534，不伪造 App 对它的宿主控制权 |
| guest chown/chgrp 到非默认身份 | 在 App 可管理的 inode 上保存必要覆盖；不真实切换 Android 文件所有者 |
| 新建文件 | 原内核计算创建者、umask、SGID；真实文件由 App 身份创建，mode 真实应用，仅非默认 owner 入库 |
| guest 进程身份 | 沿原虚拟初始 namespace、子 namespace、credentials 与 capabilities；不变成宿主线程身份 |

默认投影固定，不随执行 stat 的 guest 用户改变。所有权覆盖、xattr 与 link2symlink（l2s）计数只按真实 host_dev/host_ino 关联，表中没有 container_id；跨容器 hardlink、bind 别名和同一 rootfs 共用，容器删除不清除它们。l2s 移动原 inode 不更换关联。

## chmod 与 ACL

| 操作 / 属性 | 目标 |
|---|---|
| chmod/fchmod | 原 guest 授权通过后真实修改宿主 mode；实际失败返回错误，不用虚拟 mode 伪造成功 |
| mode / 特殊位 | 真实文件是来源；appfs 执行真实 chmod，并保留 SUID/SGID 清除 |
| 真实宿主 ACL | 宿主内核决定实际访问；chmod 对其关联权限和 mask 的修改由宿主内核完成 |
| guest access/default POSIX ACL | 保持 appfs 宿主文件边界：ACL 接口读取为空、设置返回 EOPNOTSUPP；system.posix_acl_* xattr 按不支持规则处理，不保存或继承虚拟 ACL |
| tmpfs ACL | 保留原 gVisor 实现，不删除通用 ACL helper |

因此宿主文件不提供完整 guest named/default ACL。named ACL 指给指定用户或组单独授权，default ACL 指目录对新建子项的继承规则。普通 user.*、trusted.*、security.capability 的现有字节值、权限、size/flags 语义由 appfs 提供，ACL 名称按上述专门契约处理。

现有宿主 ACL 不被搬进 DB，也不将其中的宿主身份当 guest named UID/GID 导出。[Linux ACL 与 mode 的对应规则](https://www.man7.org/linux/man-pages/man5/acl.5.html)仍由实际 chmod 触发。

PRoot 普通 fake_id0 会投影 UID/GID、执行真实 chmod，并临时适配 DAC；USERLAND 的旁文件 mode/owner 模拟是另一编译分支。这里参考其伪 root 边界，不复制完整旁文件元数据层，也不采用它忽略真实 chmod 错误的行为。

## inode 生命周期

```mermaid
flowchart TB
    Native["真实 inode"] --> View["默认 owner 投影<br/>必要覆盖 / 已有 xattr"]
    View --> Alias["跨容器 / hardlink / bind 别名共享"]
    Alias --> Last["确认最后名字删除"]
    Last --> FD["保留原 inode 的 DB 属性<br/>不能据名字消失提前清除"]
    FD --> Close["原 FD / mmap 按内核引用生存"]
    Close --> Retire["原 inode 不再可访问<br/>记录不再代表一个活文件"]
    Retire --> Reuse["确认同 ID 的新 inode 创建时<br/>先重置旧记录，再发布新文件"]
```

| 事件 | 规则 |
|---|---|
| 导入已有文件 | 按真实 dev/ino 读必要覆盖；不初始化整行 mode/ACL |
| 确认实际创建 | 重置该 ID 旧属性；记录非默认 guest owner；O_CREAT 打开已有文件不算新建 |
| hardlink / l2s 转换 | 复用原 inode；内部软链接和承载名字不各建元数据行 |
| rename 名字 / 父目录 | 真实 inode 身份不变，不搬移 DB 路径清单 |
| 最后 unlink / rename 覆盖 | 名字消失不等于 inode 已销毁；不能仅凭 nlink=0 就证明其他进程没有 FD 或属性引用 |
| 容器退出或进程结束 | 原 FD 按内核引用关闭；不删除其他容器仍使用的共享属性、宿主文件或 l2s |
| 删除容器 | 只删除容器管理记录；不按容器清理 file_ownership/file_xattrs/file_links、l2s 或缓存 |

确认真实新建 inode 时，交付 File/FD 前重置同 ID 的旧属性；O_CREAT 打开已有对象、导入已有/已删除 FD 不算新建。SQL 与文件操作没有跨系统原子事务，普通失败仅收尾本次步骤。

原 inode 的名字、FD 或映射仍可访问时，所有权与 xattr 通过相同 dev/ino 共享；所有容器消失也不清属性。没有跨进程打开引用账本，已销毁 inode 的残留行可能留到 ID 再次使用，不能把这些行称为活 inode。

宿主绕过 appfs 删除重建保留 inode 复用限制；不增加 generation/btime 框架、标记、轮询、内核通知或恢复系统。普通读取/mmap 不查属性 DB；写入的必要 capability 清除见[一致性](concurrency.md#securitycapability)。
