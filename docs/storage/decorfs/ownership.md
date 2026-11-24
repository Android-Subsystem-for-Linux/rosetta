# decorfs 的所有权、权限与扩展属性

[decorfs](overview.md) · [临时权限适配](dac.md) · [存储布局](layout.md) · [术语表](../../guide/glossary.md)

**decorfs 只持久化宿主无法表达的 guest 所有权和 guest xattr，真实 mode 由宿主文件保存。同一宿主 inode 在所有容器中使用同一份属性。**

所有权覆盖、xattr 与 l2s 计数只按真实 host_dev/host_ino 关联，没有 container_id。跨容器 hardlink、bind 别名和同一 rootfs 共用这份属性，容器删除不清除它；l2s 移动原 inode 不更换关联。

## UID/GID

```mermaid
flowchart TB
    Stat["原始宿主 stat"] --> Map["App UID/GID 默认投影为 guest 0"]
    Map --> Override{"有显式所有权覆盖？"}
    Override -->|无| Default["使用默认结果"]
    Override -->|有| Table["槽内 uid/gid 覆盖位与两个 ID"]
    Default --> Result["decorfs 返回 guest stat"]
    Table --> Result
    Result --> VFS["原 gVisor 权限与 namespace helper"]
```

| 情况 | 规则 |
|---|---|
| App 拥有的已有文件 | App UID 对应 guest 0，主 GID 同样投影；导入时不写槽 |
| 其他宿主 UID/GID | 保留其数值，不一律变成 65534，也不伪造 App 对它的宿主控制权 |
| guest chown/chgrp 到非默认身份 | 在 App 可管理的 inode 上保存覆盖，不真实切换 Android 文件所有者；单字段 chown 只改请求中的一项 |
| 新建文件 | 属主取调用者的 fsuid/fsgid，与 Linux 和 gVisor 的 tmpfs、gofer 相同；umask 由原内核应用，SGID 目录里属组取目录的属组。gVisor overlay 在 upper 层创建时只把调用者的 fsuid/fsgid 换进自己的凭据，有效 UID 仍是挂载者。真实文件由 App 身份创建，mode 真实应用，只为非默认 owner 建槽 |
| guest 进程身份 | 沿用原虚拟初始 namespace、子 namespace、credentials 与 capabilities，不变成宿主线程身份 |

默认投影固定，不随执行 stat 的 guest 用户改变。

## chmod 与 ACL

| 操作或属性 | 规则 |
|---|---|
| chmod/fchmod | guest 授权通过后真实修改宿主 mode；实际失败返回错误，不用虚拟 mode 伪造成功 |
| mode 与特殊位 | 真实文件是来源；decorfs 执行真实 chmod，并保留 SUID/SGID 清除 |
| 真实宿主 ACL | 宿主内核决定实际访问；chmod 对其关联权限和 mask 的修改由宿主内核完成，规则见 [acl(5)](https://www.man7.org/linux/man-pages/man5/acl.5.html) |
| guest access/default POSIX ACL | ACL 接口读取为空，设置返回 EOPNOTSUPP；`system.posix_acl_*` xattr 按不支持处理，不保存或继承虚拟 ACL |
| tmpfs ACL | 保留原 gVisor 实现，不删除通用 ACL helper |

所以宿主文件不提供 guest named ACL（给指定用户或组单独授权）和 default ACL（目录对新建子项的继承规则）。

App 自有的文件被宿主 owner 位挡住时，decorfs 临时补位后重做，见[临时权限适配](dac.md)。PRoot 普通 fake_id0 同样投影 UID/GID、执行真实 chmod 并临时适配 DAC；USERLAND 的旁文件 mode/owner 模拟是另一编译分支。decorfs 参考其伪 root 边界，不复制旁文件元数据层，也不采用它忽略真实 chmod 错误的行为。

## 扩展属性

`user.*`、`trusted.*` 与 `security.capability` 的字节值、权限、size 与 flags 语义由 decorfs 提供，值保存在 inode 槽指向的 [xattr blob](layout.md#xattr-blob)，不写入真实宿主的 xattr 名称空间。

| 操作 | 保证 |
|---|---|
| 路径与 FD 入口 | 读写同一份槽，不区分入口；路径查询逐级重验证，能观察其他 Sentry 的修改 |
| xattr CREATE / REPLACE | 存在性判断与写入在同一段桶 EX 内完成 |
| xattr REMOVE | 按实际移除的条目决定成功或 `ENODATA` |
| chown 与 capability | 同一次槽写入：发布新 UID/GID 时清掉 `security.capability`，其他 xattr 和 l2s 计数保留 |

并发修改按实际提交顺序生效，不把多个独立调用合并成原子操作。属性错误在数据变化前正常返回。

### 文件能力与普通写入

非空普通写入、截断和分配空间在改变数据前先[观察](concurrency.md#读者观察与共享租约)该 inode 的 `security.capability`，存在时才取桶 EX 清除。清除语义以 Linux 的 [file_remove_privs](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/mm/filemap.c#3730) 和 [commoncap](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/security/commoncap.c#279) 为参照。

并发设置与数据写入的整段操作不是跨 Sentry 的单一内核事务；mmap 沿用 gVisor 的映射行为，不增加逐页写通知或逐访存检查。

## inode 生命周期

```mermaid
flowchart TB
    Native["真实 inode"] --> View["默认 owner 投影<br/>必要覆盖 / 已有 xattr"]
    View --> Alias["跨容器 / hardlink / bind 别名共享"]
    Alias --> Last["确认最后名字删除"]
    Last --> FD["已有 FD 和映射继续共享原 inode 的属性"]
    FD --> Close["原 FD / mmap 按内核引用生存"]
    Close --> Retire["原 inode 不再可访问<br/>槽不再代表活文件"]
    Retire --> Reuse["确认同 ID 的新 inode 创建时<br/>先重置旧槽，再发布新文件"]
```

| 事件 | 规则 |
|---|---|
| 导入已有文件 | 按真实 dev/ino 读覆盖，不初始化整行 mode/ACL |
| 确认实际创建 | 交付 File/FD 前重置该 ID 的旧属性，记录非默认 guest owner；O_CREAT 打开已有对象、导入已有或已删除的 FD 不算新建。步骤见[新 inode 创建](recovery.md#新-inode-创建) |
| hardlink 与 l2s 转换 | 复用原 inode；内部软链接和承载名字不各建槽 |
| rename 名字或父目录 | 真实 inode 身份与属性键不变 |
| 最后 unlink 或 rename 覆盖 | 名字消失不等于 inode 已销毁，`nlink=0` 不能说明其他进程没有 FD 或映射 |
| 容器退出、进程结束 | 原 FD 按内核引用关闭；不删除其他容器仍在用的属性、宿主文件或 l2s |
| 删除容器 | 只删除容器管理记录，不按容器清理槽、l2s 或缓存 |

原 inode 的名字、FD 或映射仍可访问时，所有权与 xattr 通过相同 dev/ino 共享；所有容器都消失也不清属性。没有跨进程的打开引用账本，已销毁 inode 的残留槽会留到该 ID 再次使用。

宿主绕过 decorfs 删除并重建文件时，新文件可能复用旧 inode 号并继承旧槽。decorfs 不为此增加 generation/btime 检验、标记、轮询、内核通知或恢复系统。
