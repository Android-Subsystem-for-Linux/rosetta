# decorfs：容器的宿主文件系统

[文档目录](../../README.md) · [存储布局、并发、Scrub 与实现](internals.md) · [实测性能](../../results/filesystem.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/decorfs/` · `runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs/`

**容器的 rootfs 和宿主 bind 挂载由 decorfs 提供。文件内容直接保存在宿主文件中；容器删除不会删除这些文件，也不会清除仍属于原文件的 guest 所有权和扩展属性。** 存储层采用**最终一致性 + Scrub 扫描修复**模型（类似 btrfs/ZFS），容器 rootfs 与 overlay 镜像层启用 **Exclusive（独占）VFS 缓存**，bind 挂载保持 **Shared（共享重验证）**。调用方通过标准 OCI root/bind 指定来源，普通程序使用 Linux 文件调用，没有专用文件接口。准备 rootfs 的方法见[运行期资产与 rootfs](../kernel/assets-and-rootfs.md)。

decorfs 由零 gVisor 依赖的中立宿主存储与元数据引擎（`framework/decorfs`）与 Sentry 进程内的薄 gVisor VFS 适配层（`runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs`）共同组成，在 guest 挂载表中的类型是 `decorfs`。不同容器访问同一宿主 inode 时按真实 `host_dev/host_ino` 共享内容和虚拟属性，没有 `container_id` 分区。

```mermaid
flowchart TB
    App["调用方提供 rootfs / bind 目录"] --> Mount["decorfs 原生挂载<br/>rootfs/overlay: Exclusive · bind: Shared"]
    Program["容器内普通 Linux 程序"] --> VFS["Sentry VFS（路径 · 负 dentry · 元数据/xattr/dirents 缓存）"]
    Mount --> VFS
    VFS --> Host["Android 宿主文件<br/>内容 · mode · 大小 · 时间"]
    VFS --> Metadata["&lt;dataDir&gt;/decorfs/<br/>稀疏 UID/GID · xattr · l2s 计数 · Scrub"]
```

## 文件操作可见行为

| 需求 | decorfs 的行为 |
|---|---|
| 读写与替换文件 | 普通读写使用真实宿主 FD；创建、rename、unlink 直接修改宿主目录。已经打开的文件不会因原名字被替换而指向新文件 |
| 缓存模式区分 | 容器 rootfs 与 overlay 镜像层启用 `Exclusive`（缓存正/负 dentry、inode 元数据、dirents 与 xattr，借桶 `attrEpoch` 检测跨挂载/跨容器属性变更）；OCI bind 挂载保持 `Shared`（逐级重验证外部宿主变更） |
| 改名后继续使用挂载 | 挂载准备时固定来源 inode，来源随后改名不会使当前挂载改指其他对象；checkpoint 恢复另有[来源与名字要求](../kernel/checkpoint.md) |
| 多容器共享文件 | 同一宿主 `dev/ino` 共享 guest 所有权、xattr 和模拟硬链接计数；跨容器 hardlink、bind 别名和同一 rootfs 共用 |
| `chown` / `chmod` | guest UID/GID 用稀疏槽保存覆盖；`chmod` 修改真实宿主 mode，宿主错误正常返回 |
| 扩展属性 | guest xattr 保存在共享桶表，按 Linux 名称空间规则授权；`Exclusive` 挂载在内存缓存 xattr（含空 xattr 标志），免去 overlay 逐目录查询宿主表 |
| 追加写 | 在 inode 锁内定位写入（`Shared` 挂载或 `attrEpoch` 变更时刷新宿主大小）；`F_SETFL` 可切换追加状态 |
| 硬链接 | 先尝试宿主 `linkat`，被拒绝时用 l2s 模拟，guest 仍看到原文件类型和共享属性 |
| 删除最后一个名字 | 已有 FD、映射继续持有原 inode，`nlink` 可为 0；属性不在 unlink 或容器退出时立即删除，由 `Scrub` 统一回收死槽 |
| 只读挂载 | 同时约束 VFS 写请求和宿主操作；合成挂载点只用于命名空间装配 |
| 查询存储容量与同步 | `statfs` 返回宿主块大小、容量和名字长度；`fsync` 同步真实文件和属性桶，`fdatasync` 只同步数据 |

普通 `mmap` 优先直接映射宿主 FD；目录枚举在 `Shared` 模式每次回到偏移 0 后重读，在 `Exclusive` 模式复用缓存的目录项快照并在本地变更时失效；外部宿主修改不产生 guest inotify 事件。

| 特殊文件 | 支持边界 |
|---|---|
| Unix socket | 根据 `HostUDS` 策略使用宿主 endpoint；禁用或创建受限时使用 Sentry 内的合成 endpoint |
| FIFO | 根据 `HostFIFO` 策略打开宿主 FIFO，非阻塞宿主 FD 配合就绪通知实现 guest 等待；创建受限时使用 Sentry 管道 |
| 字符设备 / 块设备 | 字符设备交给 VFS 已注册设备实现，未知返回 `ENXIO`；不透传宿主块设备 |
| PTY | 由 devpts 和既有宿主 FD 导入路径提供，宿主错误不降级隐藏 |

---

## 所有权、权限、扩展属性与 inode 生命周期

**decorfs 只持久化宿主无法表达的 guest 所有权和 guest xattr，真实 mode 由宿主文件保存。**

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

### UID/GID 与 `chmod` / ACL

| 情况 | 规则 |
|---|---|
| App 拥有的已有文件 | App UID 对应 guest 0，主 GID 同样投影；导入时不写槽（固定投影，不随执行 `stat` 的 guest 用户变化） |
| 其他宿主 UID/GID | 保留其数值，不一律变成 65534，也不伪造 App 对它的宿主控制权 |
| guest `chown`/`chgrp` | 在 App 可管理的 inode 上保存覆盖，不真实切换 Android 文件所有者；单字段 `chown` 只改请求项 |
| 新建文件 | 属主取调用者 `fsuid`/`fsgid`（SGID 目录属组取目录属组），直接单步在目标名创建真实文件；仅非默认 owner 或复用旧槽 `ino` 时才取子桶 EX 写槽，默认 `0:0` 无旧槽路径零 `flock` |
| `chmod`/`fchmod` | guest 授权通过后真实修改宿主 mode 并保留 SUID/SGID 清除；实际失败返回错误，不用虚拟 mode 伪造成功 |
| POSIX ACL | 宿主内核决定真实宿主 ACL 联动（[acl(5)](https://www.man7.org/linux/man-pages/man5/acl.5.html)）；guest access/default ACL 读取为空、设置返回 `EOPNOTSUPP`，`system.posix_acl_*` 不支持（tmpfs ACL 保留原 gVisor 实现） |

### 扩展属性与文件能力

`user.*`、`trusted.*` 与 `security.capability` 的字节值、权限、size 与 flags 语义由 decorfs 提供，保存在 inode 槽指向的 [xattr blob](internals.md#xattr-blob)，不写入真实宿主 xattr。`CREATE`/`REPLACE`/`REMOVE` 在同一段桶 EX 内原子判断；`chown` 在同一次槽写入中清除 `security.capability` 并保留其他 xattr 与 l2s 计数。

`state` 页维护全局与分桶的 `security.capability` 计数（`capTotal` / `bucketCap[256]`）：当全局或所在桶计数为 0 时（99.99% 场景），非空普通写入、截断与分配空间的 `DropCapability` 经一次原子读在纳秒级直接返回，不再进入桶观察或锁路径；仅在存在带能力文件时按桶观察并取 EX 清除（参照 Linux [file_remove_privs](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/mm/filemap.c#3730) 与 [commoncap](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/security/commoncap.c#279)）。

### inode 生命周期与 Scrub 回收

```mermaid
flowchart TB
    Native["真实 inode"] --> View["默认 owner 投影<br/>必要覆盖 / 已有 xattr"]
    View --> Alias["跨容器 / hardlink / bind 别名共享"]
    Alias --> Last["删除最后名字"]
    Last --> FD["已有 FD 和映射继续共享原 inode 的属性"]
    FD --> Close["原 FD / mmap 按内核引用生存"]
    Close --> Retire["原 inode 不再可达<br/>残留槽留待复用或 Scrub"]
    Retire --> Reuse["同 ID 新建重置旧槽<br/>或 Scrub 扫描清理并压缩桶表"]
```

- 确认实际新建文件时若检测到同 `dev/ino` 存在残留槽（通过无锁 `hasSlot` 检查）或需要写非默认 owner，则在子桶 EX 内重置旧槽。
- 容器退出或删除容器不逐槽清理；已销毁 inode 的残留槽、异常崩溃留下的孤儿 l2s 对象与漂移计数由[Quick Scrub 与全量 Scrub](internals.md#最终一致性与-scrub-修复)自动修复、剪枝并压缩桶表。
- 宿主绕过 decorfs 删除并重建文件可能复用旧 inode 号并继承旧槽；decorfs 不为此增加 generation/btime 轮询或额外追踪。

---

## 临时权限适配（DAC）

**guest root 已通过 guest 授权、却被宿主 owner 位挡住时，decorfs 对 App 本来有权 `chmod` 的 inode 临时补上所需的 owner 位，执行一次操作后撤回。宿主内核、SELinux、只读挂载和其他限制仍是上限。**

```mermaid
flowchart TB
    V["原 VFS 完成 guest 授权"] --> Try["先执行正常宿主操作"]
    Try -->|成功| Done["原结果"]
    Try -->|权限失败| Gate{"App 自有、缺少所需 owner 位<br/>且挂载允许此适配？"}
    Gate -->|否| Err["返回真实错误"]
    Gate -->|是| Temp["取 inode 桶 EX，写 dac 撤销记录<br/>只补所需 owner 位"]
    Temp --> Retry["执行一次实际文件操作"]
    Retry --> Restore["撤回补上的位，清 dac 记录，释放锁"]
    Restore --> Done
```

- **最小补位与严格边界**：正常路径不额外 `chmod`、不写记录；普通文件只补此次所需 owner `r`/`w`（不加执行位），目录补必要 `r`/`w`/`x`；使用持有原 FD 或 FD-relative/proc-fd 固定同一 inode；撤回时只撤销本次补位，不恢复已清除的 SUID/SGID；OCI `readonly`、非 App owner 或 symlink 不做适配。
- **协调与崩溃修复**：补位、操作与撤回在同一次桶 EX 内完成并在 `<桶>/dac` 记下撤销项（`state.dacPending` 位图置位）。读者的无锁观察因租约序号变化转入 SH 重读，不会看到临时位；进程中途被杀后由下次 `OpenHost` 的 Quick Scrub 自动撤回。

---

## 硬链接模拟（link2symlink / l2s）

**Android 的 App 数据目录不允许创建真实硬链接。decorfs 先尝试宿主 `linkat`，遇到 `EPERM`/`EACCES`/`EOPNOTSUPP` 时改用 link2symlink（l2s）：把原 inode 移进私有桶目录的固定名字 `<桶>/<object_id>` 下，每个 guest 名字成为指向它的内部软链接，对 guest 呈现为原文件。**

```mermaid
flowchart TB
    X["目录项 A（内部软链接）"] --> O["桶目录承载对象 object_id<br/>（同一真实宿主 inode）"]
    Y["目录项 B（内部软链接）"] --> O
    Z["已有真实硬链接"] --- O
    FD["已打开 FD 与 mmap"] --- O
    O --- S[("桶属性槽<br/>object + links 计数")]
```

| 项目 | 规则 |
|---|---|
| 承载对象与计数 | 仅移动原 inode、不复制数据，保留原 dev/ino、FD、映射与属性；槽内记录 `object[16]` 与 `links`，guest 看到的 `nlink = 真实 nlink − 1 个承载目录项 + links`（支持原生与模拟硬链接混用） |
| 首次转换 | 先试原生 `linkat`；进入模拟要求非只读、App 拥有且 `nlink > 0`；经 `state` 锁与参与桶升序 EX 串行移动原 inode、双边建软链接并写 `links=2`；跨设备保留真实 `EXDEV` |
| 呈现 | `stat`、`open`、`getdents`、`readlink` 均隐藏内部软链接，呈现原对象（若原对象本身是用户软链接，`readlink` 返回其原内容） |
| 后续增删改名 | 加名 `links +1`；普通/父目录 `rename` 不变；覆盖模拟名令被覆盖对象 `links -1`；`RENAME_EXCHANGE` 不增减计数；删最后模拟名移除承载目录项并清零槽内 `object`/`links`；中途被杀留下的孤儿对象或计数偏差由 `Scrub` 扫描校准 |

宿主硬链接成功时零额外锁；模拟路径与目录遍历实测见[宿主文件系统性能](../../results/filesystem.md)。

## 需要知道的限制

- 不支持 `O_TMPFILE` 匿名 inode 发布与 guest POSIX ACL；`SEEK_DATA`/`SEEK_HOLE` 视普通文件为连续数据，`stat` 占用块数按逻辑大小估算。
- guest `flock`/`fcntl` 文件锁属于单实例 VFS 锁表，跨独立挂载实例或 Sentry 不共享。
- `Exclusive` 挂载假定宿主目录不会被绕过 decorfs 的外部程序修改（跨 decorfs 挂载/容器的元数据变更仍通过 `attrEpoch` 即时可见）；外部共享目录必须使用 `Shared`（默认 OCI bind 行为）。
- 进程崩溃后不提供逐操作实时事务回滚，由 `OpenHost` 的 Quick Scrub 与引擎启动/定期的全量 `Scrub` 保证最终一致性；掉电或内核崩溃同样通过 `Scrub` 校准计数与回收孤儿承载对象。
- 不要绕过 decorfs 直接编辑 `decorfs/` 下的属性表、`state` 页或 l2s 承载对象；Sentry 之外读写 guest 文件（如镜像解层与删除）须走[宿主侧调用方](internals.md#宿主侧调用方)接口。guest root 仍受 Android App UID 安全边界约束，见[安全模型](../../architecture/security.md)。
