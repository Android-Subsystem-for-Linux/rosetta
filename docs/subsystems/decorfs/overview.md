# decorfs：容器的宿主文件系统

[文档目录](../../README.md) · [内部存储、并发与 Scrub](internals.md) · [实测性能](../../results/filesystem.md) · [运行期资产与 rootfs](../kernel/assets-and-rootfs.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/decorfs/` · `runtime/sentry/go/pkg/sentry/fsimpl/decorfs/`

Android 普通应用只拥有固定的宿主 UID，无法直接调用宿主内核把文件 `chown` 成 `root` 或其他用户，也不能随意写入系统级扩展属性（xattr）或创建真实硬链接。**`decorfs` 就是为了解决这个矛盾而设计的容器文件系统：容器 rootfs 与宿主 bind 挂载统一由它承载，文件内容和真实权限位（`mode`）直接落盘为 Android 宿主普通文件，而宿主内核无法表达的 guest 属主、扩展属性与模拟硬链接则记录在共享元数据表中。** 删除容器不会删除宿主文件，也不会立刻清除原 inode 关联的 guest 所有权与扩展属性。底层的二进制存储格式、无全局锁并发、两级自检修复（Scrub）与虚拟文件系统（VFS）缓存实现见[内部存储、并发与 Scrub](internals.md)。

```mermaid
flowchart TB
    App["调用方传入 rootfs · 镜像层 · bind 目录"] --> Mount["decorfs 挂载（rootfs/overlay：Exclusive · bind：Shared）"]
    Program["容器内普通 Linux 程序"] --> VFS["Sentry VFS（路径 · 属性 · 目录与映射）"]
    Mount --> VFS
    VFS --> Host["Android 宿主普通文件（内容 · mode · 大小 · 时间）"]
    VFS --> Meta["共享元数据表（guest UID/GID · xattr · 模拟硬链接）"]
```

`decorfs` 由两部分组成：不依赖 gVisor 的中立宿主存储引擎（`framework/decorfs`），以及跑在 Sentry 进程内的薄 gVisor VFS 适配层（`runtime/sentry/go/pkg/sentry/fsimpl/decorfs`）。不同容器访问同一个宿主 inode 时，会按真实的 `host_dev/host_ino` 共享文件内容和虚拟属性，不会按容器 ID 隔离拆分。

---

## 文件操作可见行为

下表汇总容器内的 Linux 程序在日常读写、挂载、改名与删除文件时看到的实际语义：

| 场景 | guest 可见行为 |
|---|---|
| 读写、替换与 `mmap` | 普通读写与 `mmap` 直接走真实宿主 FD；创建、`rename`、`unlink` 会直接改动宿主目录，但已经打开的文件句柄不受原文件名被替换的影响；`O_APPEND` 在锁内定位到文件末尾再写入 |
| 独占 vs 共享挂载 | 容器 rootfs 与 overlay 镜像层使用 **Exclusive** 模式挂载，会在内存中缓存路径、元数据、目录项与 xattr，同时能实时感知来自其他 `decorfs` 挂载或容器的属性变更；OCI bind 挂载使用 **Shared** 模式，逐级向宿主重新检查外部修改 |
| 挂载源改名 | 挂载准备阶段会固定住来源目录的 inode，此后即使来源路径被改名，当前挂载依然指向原来的目录（[checkpoint 恢复](../kernel/checkpoint.md#契约与限制)另要求路径保持一致） |
| 多容器共享 inode | 只要对应的是同一个宿主 `dev/ino`，跨容器就会共享同一份 guest 所有权、xattr 与模拟硬链接计数 |
| 删除最后一个名字 | 已经打开的 FD 与内存映射会继续持有原 inode（此时 `nlink` 可以为 0）；失效的元数据不会在 `unlink` 或容器退出时逐条擦除，而是由后台 Scrub 统一回收 |
| 只读挂载与同步 | 只读挂载会同时拦住 VFS 层写入与宿主层写入；`statfs` 返回宿主文件系统的容量参数；`fsync` 同时同步真实文件与元数据表，`fdatasync` 只同步文件数据 |
| 特殊文件 | Unix socket 按 `HostUDS` 策略走宿主套接字或合成 endpoint；FIFO 按 `HostFIFO` 策略走非阻塞宿主 FD 或合成管道；字符设备交由 VFS 已注册设备处理，不透传宿主块设备；PTY 走 `devpts` 与宿主 FD 导入 |

---

## 所有权、权限、扩展属性与 inode 生命周期

**`decorfs` 遵循“宿主能存的留给宿主，宿主存不了的进元数据表”原则：它只在共享元数据表中持久化 Android App UID 无法向宿主内核表达的 guest 所有权与 guest xattr，真实文件权限位（`mode`）始终保存在宿主文件上。**

| 维度 | 语义与规则 |
|---|---|
| 默认所有权投影 | 属于当前 App UID / 主 GID 的宿主文件，在容器里固定显示为 guest `0:0`（不写覆盖记录，也不会因为调用 `stat` 的用户不同而变化）；属于其他宿主 UID/GID 的文件则保留原数值，不假装 App 对它们有控制权 |
| `chown` / `chgrp` | 在 App 有权管理的 inode 上记录 guest 属主或属组覆盖（只修改请求变更的那一项），不会真的去改宿主文件的所有者；同时按 Linux 规则清除 `security.capability`，但保留其他 xattr 与硬链接计数 |
| 新建文件与 `chmod` | 新建文件按调用者的 `fsuid`/`fsgid` 一步创建（父目录带 SGID 位时自动继承目录属组）；`chmod`/`fchmod` 通过 guest 授权检查后，真实修改宿主文件的 `mode` 并按规范清除 SUID/SGID 位，宿主拒绝时原样返回真实错误 |
| 扩展属性与文件能力 | `user.*`、`trusted.*` 与 `security.capability` 的值、权限校验以及 `CREATE`/`REPLACE`/`REMOVE` 的原子性，全部由 `decorfs` 托管在共享元数据表中，不写入宿主 xattr；文件内容发生写入、截断或空间分配时，按 Linux 规则清除 `security.capability` |
| POSIX ACL | guest 读取 POSIX ACL 返回空，设置时返回 `EOPNOTSUPP`，不支持 `system.posix_acl_*`（`tmpfs` 上的 ACL 仍沿用上游 gVisor 行为） |

### 临时权限适配（DAC）

在容器里，`root` 经常需要读写一个权限收得很紧（例如 `0400`）的自有文件。这时请求虽然已经通过了 guest 权限检查，但落到 Android 宿主上，普通 App UID 仍会被宿主文件的 owner 权限位（Unix 传统权限检查，DAC）挡住。

遇到这类情况，`decorfs` 会对当前 App 本来就有权 `chmod` 的自有 inode 临时补上本次操作必需的最小 owner 权限位（普通文件只补 `r` 或 `w`，目录按需补 `r`/`w`/`x`），并在同一次操作完成后立刻撤回（不会把已清除的 SUID/SGID 位补回来）。正常有权限的路径不会多调用 `chmod`；如果是 OCI `readonly` 挂载、非 App 拥有的文件、符号链接，或者被 SELinux 与宿主内核策略拦截，都不会做临时补位，直接把真实错误返回给 guest。如果进程在补位期间被强杀，下次打开 `decorfs` 时，Quick Scrub 会自动把残留的临时权限撤回。

### inode 生命周期与 Scrub 回收

即使文件的最后一个目录名被删掉了，只要还有打开的 FD 或 `mmap` 持有它，原来的 guest 所有权与 xattr 就会继续保留；等同一个 `dev/ino` 被新文件复用时，残留的旧记录会自动重置。容器退出或删除时不会逐项扫描清理元数据，残留的死记录和崩溃遗留状态统一交给[两级 Scrub 机制](internals.md#最终一致性与-scrub-修复)自动校准并压缩。如果外部程序绕过 `decorfs` 直接删除并新建文件，新文件碰巧复用了旧 inode 号时可能会继承旧记录，`decorfs` 不会为此额外引入轮询扫描。

---

## 硬链接模拟（link2symlink / l2s）

Android 应用数据目录通常会禁止创建真实硬链接。**当 guest 调用 `link` 时，`decorfs` 会先尝试宿主 `linkat`；一旦宿主返回 `EPERM`、`EACCES` 或 `EOPNOTSUPP`，就自动切到 link2symlink（简称 `l2s`）模式：把原 inode 原地移入私有承载目录（不复制文件内容），再把所有 guest 目录项改建为指向该承载对象的内部软链接。** 对容器内的程序而言，这套模拟完全透明，表现与普通硬链接一致。

```mermaid
flowchart TB
    A["目录项 A（内部软链接）"] --> Obj["私有承载对象（同一真实宿主 inode）"]
    B["目录项 B（内部软链接）"] --> Obj
    Native["已有真实硬链接"] --- Obj
    FD["已打开 FD 与 mmap"] --- Obj
    Obj --- Slot[("共享元数据槽：承载标识 + 模拟链接计数")]
```

| 场景 | 语义 |
|---|---|
| 首次转换与呈现 | 要求目标不在只读挂载上、归当前 App 所有且 `nlink > 0`（跨设备依然返回 `EXDEV`）；转换过程保留原有的 `dev/ino`、已打开 FD、内存映射与属性。`stat`/`open`/`getdents`/`readlink` 都会自动隐藏内部软链接并呈现原对象（如果原对象本身就是用户软链接，`readlink` 仍返回原目标）；向外报告的 `nlink = 真实 nlink - 1 + 模拟计数`，兼容原生硬链接与模拟硬链接混用 |
| 增删改名与清理 | 新增一条模拟链接时计数 `+1`；普通改名或父目录 `rename` 计数不变；用新名字覆盖已有模拟名时，被覆盖对象的计数 `-1`；`RENAME_EXCHANGE` 不改计数；删掉最后一个模拟名时会同步删除承载对象并清零计数；异常崩溃留下的孤儿承载对象或计数偏差由 Scrub 自动校准 |

---

## 需要知道的限制

- 不支持 `O_TMPFILE` 匿名 inode 发布与 guest POSIX ACL；`SEEK_DATA`/`SEEK_HOLE` 把普通文件视为连续数据，`stat` 的占用块数按逻辑大小估算；外部宿主程序对文件的修改不会触发 guest `inotify`。
- guest 的 `flock`/`fcntl` 文件锁只在单个 VFS 挂载实例内生效，不会跨独立挂载或多个 Sentry 进程共享。
- `Exclusive` 挂载假定宿主目录不会被绕过 `decorfs` 的外部程序直接改动（但跨 `decorfs` 挂载或容器的修改会实时可见）；需要与宿主外部共享的目录必须使用默认的 `Shared` bind 挂载。
- 存储层提供的是**最终一致性 + Scrub 修复**，而不是每次操作都写日志的崩溃事务回滚。严禁绕过 `decorfs` 直接修改 `<dataDir>/decorfs/` 内部目录；Sentry 之外读写容器文件必须统一使用 [`framework/decorfs` 宿主 API](internals.md#宿主侧调用方)。此外，容器里的 guest `root` 依然受宿主 App UID 安全边界约束，见[安全模型](../../architecture/security.md)。
