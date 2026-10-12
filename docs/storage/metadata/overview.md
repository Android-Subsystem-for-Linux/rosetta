# 文件所有权与权限 · 目标契约

[文件系统架构](../filesystem/architecture.md) · [表结构](storage.md) · [DAC](dac.md) · [生命周期](lifecycle.md)

**只持久化宿主无法表达的 guest 所有权与已有 guest xattr；真实 mode 由宿主文件保存。同一宿主 inode 在所有容器中使用同一份属性。**

## UID/GID 的必要范围

```mermaid
flowchart LR
    Stat["原始宿主 stat"] --> Map["App UID/GID 默认投影为 guest 0"]
    Map --> Override{"有显式所有权覆盖？"}
    Override -->|无| Default["使用默认结果"]
    Override -->|有| DB["file_ownership：覆盖指定 UID/GID"]
    Default --> Result["文件后端返回 guest stat"]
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

默认投影固定，不随执行 stat 的 guest 用户改变。所有权覆盖只按真实 host_dev/host_ino 关联；跨容器 hardlink、bind 别名和同一 rootfs 共用。l2s 移动原 inode 不更换关联；容器身份不是文件属性的键。

## chmod 与 ACL

| 操作 / 属性 | 目标 |
|---|---|
| chmod/fchmod | 原 guest 授权通过后真实修改宿主 mode；实际失败返回错误，不用虚拟 mode 伪造成功 |
| mode / 特殊位 | 真实文件是来源；恢复原 Gofer 的真实 chmod 与 SUID/SGID 清除路径 |
| 真实宿主 ACL | 宿主内核决定实际访问；chmod 对其关联权限和 mask 的修改由宿主内核完成 |
| guest access/default POSIX ACL | 采用上游 Gofer 边界：ACL 接口读取为空、设置返回 EOPNOTSUPP；system.posix_acl_* xattr 按原不支持规则处理，不再保存/继承虚拟 ACL |
| tmpfs ACL | 保留原 gVisor 实现，不删除通用 ACL helper |

这项 ACL 收窄意味着宿主文件不再提供完整 guest named/default ACL；这是能力范围收窄。named ACL 指给指定用户或组单独授权，default ACL 指目录对新建子项的继承规则。普通 user.*、trusted.*、security.capability 的现有字节值、权限、size/flags 语义保留在文件后端，ACL 名称按上述专门契约处理。

现有宿主 ACL 不被搬进 DB，也不将其中的宿主身份当 guest named UID/GID 导出。[Linux ACL 与 mode 的对应规则](https://www.man7.org/linux/man-pages/man5/acl.5.html)仍由实际 chmod 触发。

PRoot 普通 fake_id0 会投影 UID/GID、执行真实 chmod，并临时适配 DAC；USERLAND 的旁文件 mode/owner 模拟是另一编译分支。这里参考其伪 root 边界，不复制完整旁文件元数据层，也不采用它忽略真实 chmod 错误的行为。
