# decorfs 的硬链接模拟（link2symlink）

[decorfs](overview.md) · [存储布局](layout.md) · [并发协调](concurrency.md) · [操作恢复](recovery.md#l2s) · [术语表](../../guide/glossary.md)

**Android 的 App 数据目录不允许创建真实硬链接。decorfs 先尝试宿主 `linkat`，被拒绝时改用 link2symlink（l2s）：把原 inode 移进私有桶目录的固定名字下，每个 guest 名字成为指向它的内部软链接，对 guest 呈现为原文件。**

硬链接是多个名字指向同一文件对象。l2s 在内部用软链接组织这些名字，decorfs 隐藏内部结构，呈现硬链接语义。文件呈现对标 PRoot 的[原 inode 移动与名字呈现](https://github.com/termux/proot/blob/a179d3e8a4e045aaa1fb8cc3284f23509d96d353/src/extension/link2symlink/link2symlink.c)。

## 对象与名字

```mermaid
flowchart LR
    X["rootfs A / a"] -->|"内部软链接"| O["桶目录 / object_id<br/>原 inode"]
    Y["rootfs B / b"] -->|"内部软链接"| O
    Z["已有真实硬链接"] --- O
    FD["原 FD / 映射"] --- O
    O --- S[("桶内槽<br/>object + links")]
```

| 项目 | 规则 |
|---|---|
| 承载对象 | 原 inode 移到 `<桶>/<object_id>`，桶号由原 dev/ino 计算，见[桶号与对象名](layout.md#桶号与对象名)。只移动、不复制数据；普通宿主文件留在原位置 |
| 计数 | 承载对象在所属桶只有一个槽，`object[16]` + `links`，键是原 dev/ino；同一槽也保存 owner 与 xattr |
| guest 看到的 nlink | `真实 nlink − 1 个承载目录项 + links`；原生与模拟硬链接可以混用 |
| 呈现 | 类型、dev/ino、open、getdents、readlink 和 FD 语义都是原对象，不泄露内部软链接；原对象本身是用户软链接时，readlink 返回其原内容 |
| 分区 | 不按容器、rootfs 或挂载源分区。容器启停、删除和 Supervisor 更替都不清除承载对象或计数；删除名字的调用方经 decorfs 删除，见[宿主侧调用方](implementation.md#宿主侧调用方) |

## 首次转换

```mermaid
sequenceDiagram
    participant H as decorfs
    participant L as 对象与父目录桶
    participant F as 宿主文件系统
    participant D as 桶内属性表
    H->>L: 取得目标父桶与源 inode 桶 EX
    H->>F: 尝试原生 linkat
    Note over H,F: 只有 EPERM / EACCES / EOPNOTSUPP 才进入模拟
    H->>L: 读出源名字，按完整集合排序取得 EX 并复核
    H->>D: 写决定记录
    H->>F: 移动原 inode 到 桶/object_id
    H->>F: 原名字、目标名字各建直接软链接
    H->>D: 写槽的 links=2 与 object，再清除记录
    H->>L: 释放锁
```

原生尝试只需源 inode 与目标父目录。进入模拟前还要求源不在只读挂载上、由 App UID 拥有且 `nlink` 不为 0；需要移动原 inode 时，先读出源名字，再按包括源父目录在内的完整集合重新加锁，若别的访问者已完成转换，就复用现有对象，不再次搬移。

移动保留 inode、已有真实硬链接、原 FD、映射和虚拟属性。原对象不在同一宿主设备时保留真实 `EXDEV`；没有可移动的名字或宿主操作被拒绝时返回真实错误，不复制数据模拟成功。

## 后续名字

| 操作 | 对象与计数 |
|---|---|
| 增加模拟名字 | 新软链接指向同一承载对象，同一段 EX 内 `links` +1 |
| 增加原生硬链接 | 原 inode 增加真实名字，`links` 不变 |
| 普通 rename、父目录 rename | `object_id`、承载路径与计数都不变 |
| 源与目标是同一原 inode、无特殊 flags 的 rename | 保留 Linux 的无操作语义，包括原生与模拟名字混用 |
| 覆盖另一个模拟名字 | 源对象计数不因搬名改变，被覆盖对象的计数 −1 |
| `RENAME_EXCHANGE` | 交换两个名字，不增减模拟名字数量 |
| 删除非最后模拟名字 | 删除对应软链接，`links` −1 |
| 删除最后模拟名字 | 移除承载目录项，清除槽内 `object` 与 `links`；其他属性仍有值时保留槽，桶目录保留 |

```mermaid
flowchart LR
    N["最后一个模拟名字删除"] --> C["清除槽内 links 与承载目录项"]
    C --> K["桶目录仍在<br/>同一目录 inode 继续承载锁"]
    C --> R["其他真实硬链接 / FD / 映射<br/>继续引用原 inode 及其 owner/xattr"]
    R --> End["最后真实引用释放<br/>宿主内核回收"]
```

每一步的记录与中断后的判定见[操作恢复](recovery.md#l2s)；普通补偿失败保留记录，下一次访问先恢复再返回。

## 成本

宿主硬链接成功时直接使用宿主 inode，没有额外成本。首次模拟转换要写决定记录、移动承载对象并写槽；后续增删名字只更新参与桶中的记录和该对象的槽。查找 l2s 名字要多读一次内部软链接并打开承载对象。实测见[宿主文件系统成本](../../results/filesystem.md)。
