# decorfs：容器的宿主文件系统

[文档目录](../../README.md) · [存储布局、并发与恢复](internals.md) · [原生 VFS 实现](implementation.md) · [实测性能](../../results/filesystem.md) · [术语表](../../guide/glossary.md)

**容器的 rootfs 和宿主 bind 挂载由 decorfs 提供。文件内容直接保存在宿主文件中；容器删除不会删除这些文件，也不会清除仍属于原文件的 guest 所有权和扩展属性。** 调用方通过标准 OCI root/bind 指定来源，普通程序使用 Linux 文件调用，没有专用文件接口。准备 rootfs 的方法见[运行期资产与 rootfs](../kernel/assets-and-rootfs.md)。

decorfs 在 Sentry 进程内直接实现 gVisor VFS，在 guest 挂载表中的类型是 `decorfs`。不同容器访问同一宿主 inode 时按真实 `host_dev/host_ino` 共享内容和虚拟属性，没有 `container_id` 分区。

```mermaid
flowchart TB
    App["调用方提供 rootfs / bind 目录"] --> Mount["decorfs 原生挂载"]
    Program["容器内普通 Linux 程序"] --> VFS["Sentry VFS（路径 · 权限 · FD）"]
    Mount --> VFS
    VFS --> Host["Android 宿主文件<br/>内容 · mode · 大小 · 时间"]
    VFS --> Metadata["&lt;dataDir&gt;/filesystem/<br/>稀疏 UID/GID · xattr · l2s 计数"]
```

## 文件操作可见行为

| 需求 | decorfs 的行为 |
|---|---|
| 读写与替换文件 | 普通读写使用真实宿主 FD；创建、rename、unlink 修改宿主目录。已经打开的文件不会因原名字被替换而指向新文件 |
| 改名后继续使用挂载 | 挂载准备时固定来源 inode，来源随后改名不会使当前挂载改指其他对象；checkpoint 恢复另有[来源与名字要求](../kernel/checkpoint.md) |
| 多容器共享文件 | 同一宿主 `dev/ino` 共享 guest 所有权、xattr 和模拟硬链接计数；跨容器 hardlink、bind 别名和同一 rootfs 共用 |
| `chown` / `chmod` | guest UID/GID 用稀疏槽保存覆盖；`chmod` 修改真实宿主 mode，宿主错误正常返回 |
| 扩展属性 | guest xattr 保存在共享桶表，按 Linux 名称空间规则授权 |
| 追加写 | 在 inode 锁内刷新大小并定位写入；`F_SETFL` 可切换追加状态。对齐 Gofer Shared 模式，不保证与绕过本实例的外部写者原子追加 |
| 硬链接 | 先尝试宿主 `linkat`，被拒绝时用 l2s 模拟，guest 仍看到原文件类型和共享属性 |
| 删除最后一个名字 | 已有 FD、映射继续持有原 inode，`nlink` 可为 0；属性不在 unlink 或容器退出时删除 |
| 只读挂载 | 同时约束 VFS 写请求和宿主操作；合成挂载点只用于命名空间装配 |
| 查询存储容量与同步 | `statfs` 返回宿主块大小、容量和名字长度；`fsync` 同步真实文件和属性桶，`fdatasync` 只同步数据 |

普通 `mmap` 优先直接映射宿主 FD；目录描述迭代快照、回到偏移 0 后重读；路径查询逐级核对宿主名称与属性，外部宿主修改不产生 guest inotify 事件。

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
| 新建文件 | 属主取调用者 `fsuid`/`fsgid`（SGID 目录属组取目录属组），真实文件由 App 身份创建，mode 真实应用，仅非默认 owner 建槽 |
| `chmod`/`fchmod` | guest 授权通过后真实修改宿主 mode 并保留 SUID/SGID 清除；实际失败返回错误，不用虚拟 mode 伪造成功 |
| POSIX ACL | 宿主内核决定真实宿主 ACL 联动（[acl(5)](https://www.man7.org/linux/man-pages/man5/acl.5.html)）；guest access/default ACL 读取为空、设置返回 `EOPNOTSUPP`，`system.posix_acl_*` 不支持（tmpfs ACL 保留原 gVisor 实现） |

### 扩展属性与文件能力

`user.*`、`trusted.*` 与 `security.capability` 的字节值、权限、size 与 flags 语义由 decorfs 提供，保存在 inode 槽指向的 [xattr blob](internals.md#xattr-blob)，不写入真实宿主 xattr。`CREATE`/`REPLACE`/`REMOVE` 在同一段桶 EX 内原子判断；`chown` 在同一次槽写入中清除 `security.capability` 并保留其他 xattr 与 l2s 计数。

非空普通写入、截断和分配空间在改变数据前先[观察](internals.md#读者观察与共享租约) `security.capability`，存在时才取桶 EX 清除（参照 Linux [file_remove_privs](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/mm/filemap.c#3730) 与 [commoncap](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/security/commoncap.c#279)）。

### inode 生命周期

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

- 确认实际新建文件时在交付前重置同 ID 旧槽并写入非默认 guest owner（`O_CREAT` 打开已有文件、导入已有或已删除 FD 不算新建，步骤见[新 inode 创建](internals.md#新-inode-创建)）。
- 容器退出或删除容器只删除管理记录，不清理共享槽或 l2s 对象；已销毁 inode 的残留槽留到该 ID 下次创建时重置。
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
    Gate -->|是| Temp["取 inode 桶 EX，写记录<br/>只补所需 owner 位"]
    Temp --> Retry["执行一次实际文件操作"]
    Retry --> Restore["撤回补上的位，清除记录，释放锁"]
    Restore --> Done
```

- **最小补位与严格边界**：正常路径不额外 `chmod`；普通文件只补此次所需 owner `r`/`w`（不加执行位），目录补必要 `r`/`w`/`x`；使用持有原 FD 或 FD-relative/proc-fd 固定同一 inode；撤回时只撤销本次补位，不恢复已清除的 SUID/SGID；OCI `readonly`、非 App owner 或 symlink 不做适配。
- **协调与崩溃恢复**：补位、操作与撤回在同一次桶 EX 内完成并登记临时权限决定记录。读者的无锁观察因租约序号变化转入 SH 重读，不会看到临时位；进程中途被杀后由下一次访问按记录自动撤回（见[操作恢复](internals.md#临时权限与无名字-inode)）。
- **必须接受的效果**：临时 `chmod` 会更新真实 `ctime`；绕过 decorfs 的宿主程序可能观察到临时 mode；参考 PRoot `fake_id0` 的边界并在其上增加桶锁与决定记录，但不忽略真实 `chmod` 错误。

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
| 首次转换 | 先试原生 `linkat`；进入模拟要求非只读、App 拥有且 `nlink > 0`；按含源/目标父目录与承载对象的完整桶集合升序取 EX、写决定记录、移动原 inode、双边建软链接、写 `links=2` 后清记录；跨设备保留真实 `EXDEV` |
| 呈现 | `stat`、`open`、`getdents`、`readlink` 均隐藏内部软链接，呈现原对象（若原对象本身是用户软链接，`readlink` 返回其原内容） |
| 后续增删改名 | 加名 `links +1`；普通/父目录 `rename` 不变；覆盖模拟名令被覆盖对象 `links -1`；`RENAME_EXCHANGE` 不增减计数；删最后模拟名移除承载目录项并清零槽内 `object`/`links`（若仍有真实硬链接/FD/映射则由宿主内核继续保留） |

宿主硬链接成功时无额外成本；模拟路径的查找需多读一次内部软链接并打开承载对象，实测见[宿主文件系统性能](../../results/filesystem.md)。

## 需要知道的限制

- 不支持 `O_TMPFILE` 匿名 inode 发布与 guest POSIX ACL；`SEEK_DATA`/`SEEK_HOLE` 视普通文件为连续数据，`stat` 占用块数按逻辑大小估算。
- guest `flock`/`fcntl` 文件锁属于单实例 VFS 锁表，跨独立挂载实例或 Sentry 不共享。
- 进程崩溃由[操作恢复](internals.md#操作恢复)兜底；掉电或内核崩溃无跨属性表与宿主目录的原子落盘保证。
- 不要绕过 decorfs 直接编辑 `filesystem/` 下的属性表、`state` 页或 l2s 承载对象；Sentry 之外读写 guest 文件（如镜像解层与删除）须走[宿主侧调用方](implementation.md#宿主侧调用方)接口。guest root 仍受 Android App UID 安全边界约束，见[安全模型](../../architecture/security.md)。
