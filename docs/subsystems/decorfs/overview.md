# decorfs：容器的宿主文件系统

[文档目录](../../README.md) · [内部存储、并发与 Scrub](internals.md) · [实测性能](../../results/filesystem.md) · [运行期资产与 rootfs](../kernel/assets-and-rootfs.md) · [术语表](../../guide/glossary.md)

> 对应代码：`framework/decorfs/` · `runtime/sentry/go/pkg/sentry/fsimpl/decorfs/`

**容器 rootfs 与宿主 bind 挂载统一由 `decorfs` 承载：文件内容与真实 `mode` 直接落在 Android 宿主普通文件中，删除容器不会删除宿主文件，也不会清除原 inode 关联的 guest 所有权与扩展属性。** 本页说明 guest 程序与上层调用方观察到的语义边界；底层的二进制存储格式、无全局锁并发、两级 Scrub 修复与 VFS 缓存实现见[内部存储、并发与 Scrub](internals.md)。

```mermaid
flowchart TB
    App["调用方提供 rootfs · 镜像层 · bind 目录"] --> Mount["decorfs 挂载（rootfs/overlay：Exclusive · bind：Shared）"]
    Program["容器内普通 Linux 程序"] --> VFS["Sentry VFS（路径 · 属性 · 目录与映射）"]
    Mount --> VFS
    VFS --> Host["Android 宿主文件（内容 · mode · 大小 · 时间）"]
    VFS --> Meta["共享元数据表（guest UID/GID · xattr · 模拟硬链接）"]
```

`decorfs` 由零 gVisor 依赖的中立宿主存储引擎（`framework/decorfs`）与 Sentry 进程内的薄 gVisor VFS 适配层（`runtime/sentry/go/pkg/sentry/fsimpl/decorfs`）构成。不同容器访问同一宿主 inode 时按真实 `host_dev/host_ino` 共享内容与虚拟属性，不按容器 ID 分区。

---

## 文件操作可见行为

| 场景 | guest 可见行为 |
|---|---|
| 读写、替换与 `mmap` | 普通读写与 `mmap` 直通真实宿主 FD；创建、`rename`、`unlink` 直接修改宿主目录，已打开文件不受原名字被替换影响；`O_APPEND` 在锁内定位写入 |
| 独占 vs 共享挂载 | 容器 rootfs 与 overlay 镜像层以 **Exclusive** 模式挂载（内存缓存路径、元数据、目录项与 xattr，并实时感知跨 `decorfs` 挂载/容器的属性变更）；OCI bind 挂载以 **Shared** 模式逐级重验证外部宿主修改 |
| 挂载源改名 | 挂载准备时固定来源 inode，来源随后改名不改变当前挂载指向（[checkpoint 恢复](../kernel/checkpoint.md#契约与限制)另有路径一致要求） |
| 多容器共享 inode | 同一宿主 `dev/ino` 跨容器共享 guest 所有权、xattr 与模拟硬链接计数 |
| 删除最后一个名字 | 已打开 FD 与映射继续持有原 inode（`nlink` 可为 0）；失效元数据不在 `unlink` 或容器退出时逐条擦除，由后台 Scrub 统一回收 |
| 只读挂载与同步 | 只读挂载同时约束 VFS 写与宿主写；`statfs` 返回宿主容量参数；`fsync` 同步真实文件与元数据表，`fdatasync` 仅同步数据 |
| 特殊文件 | Unix socket 按 `HostUDS` 走宿主或合成 endpoint；FIFO 按 `HostFIFO` 走非阻塞宿主 FD 或合成管道；字符设备交由 VFS 已注册设备，不透传宿主块设备；PTY 走 `devpts` 与宿主 FD 导入 |

---

## 所有权、权限、扩展属性与 inode 生命周期

**`decorfs` 只持久化 Android App UID 无法在宿主内核表达的 guest 所有权与 guest xattr，真实文件权限位（`mode`）始终保存在宿主文件上。**

| 维度 | 语义与规则 |
|---|---|
| 默认所有权投影 | App UID / 主 GID 拥有的宿主文件固定投影为 guest `0:0`（不写覆盖记录，不随 `stat` 调用者变化）；其他宿主 UID/GID 保留原数值，不伪造 App 对它的控制权 |
| `chown` / `chgrp` | 在 App 可管理的 inode 上记录 guest 属主/属组覆盖（单字段只改请求项），不真实切换宿主所有者；同时按 Linux 语义清除 `security.capability` 并保留其他 xattr 与硬链接计数 |
| 新建文件与 `chmod` | 新建文件以调用者 `fsuid`/`fsgid`（SGID 目录继承目录属组）直接单步创建；`chmod`/`fchmod` 经 guest 授权后真实修改宿主 `mode` 并执行 SUID/SGID 清除，宿主拒绝时返回真实错误 |
| 扩展属性与文件能力 | `user.*`、`trusted.*` 与 `security.capability` 的值、权限及 `CREATE`/`REPLACE`/`REMOVE` 原子性由 `decorfs` 托管在共享元数据表，不写入宿主 xattr；写入、截断与空间分配按 Linux 语义清除 `security.capability` |
| POSIX ACL | guest POSIX ACL 读取为空、设置返回 `EOPNOTSUPP`，不支持 `system.posix_acl_*`（`tmpfs` ACL 沿用上游 gVisor） |

### 临时权限适配（DAC）

当 guest `root` 已通过 guest 授权、却被宿主文件的 owner 权限位挡住时，`decorfs` 对 App 本来有权 `chmod` 的自有 inode 临时补上本次必需的最小 owner 位（普通文件仅补 `r`/`w`、目录按需补 `r`/`w`/`x`），在同一次操作完成后立即撤回补位（不恢复已清除的 SUID/SGID）。正常路径零额外 `chmod`；OCI `readonly`、非 App 拥有文件、符号链接、SELinux 或宿主内核限制均不做适配，原样返回真实错误。进程中途被强杀留下的临时补位由下次打开时的 Quick Scrub 自动撤回。

### inode 生命周期与 Scrub 回收

已删除最后名字但仍被 FD 或 `mmap` 持有的 inode 继续保留原所有权与 xattr；同 `dev/ino` 被新文件复用时自动重置残留记录。容器退出或删除不触发逐项清理，残留死记录与异常崩溃遗留状态由[两级 Scrub 机制](internals.md#最终一致性与-scrub-修复)自动校准并压缩。若外部程序绕过 `decorfs` 删除并重建文件，新文件复用旧 inode 号可能继承旧记录，`decorfs` 不为此增加额外轮询。

---

## 硬链接模拟（link2symlink / l2s）

**Android 应用数据目录禁止创建真实硬链接。`decorfs` 执行 `link` 时先尝试宿主 `linkat`，遇 `EPERM`/`EACCES`/`EOPNOTSUPP` 则自动切换为 link2symlink（l2s）模拟：将原 inode 原地移入私有承载目录（不复制数据），各 guest 名字转为指向该承载对象的内部软链接，对 guest 完全透明地呈现为原文件。**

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
| 首次转换与呈现 | 要求非只读、App 拥有且 `nlink > 0`（跨设备保留 `EXDEV`）；保留原 `dev/ino`、已开 FD、映射与属性。`stat`/`open`/`getdents`/`readlink` 均隐藏内部软链接并呈现原对象（若原对象本身是用户软链接，`readlink` 返回原目标）；`nlink = 真实 nlink - 1 + 模拟计数`（兼容原生与模拟硬链接混用） |
| 增删改名与清理 | 新增链接计数 +1；普通或父目录 `rename` 不变；覆盖模拟名令被覆盖对象计数 -1；`RENAME_EXCHANGE` 不改计数；删除最后一个模拟名时同步移除承载对象并清零计数；异常崩溃遗留的孤儿承载对象或计数偏差由 Scrub 自动校准 |

---

## 需要知道的限制

- 不支持 `O_TMPFILE` 匿名 inode 发布与 guest POSIX ACL；`SEEK_DATA`/`SEEK_HOLE` 视普通文件为连续数据，`stat` 占用块数按逻辑大小估算；外部宿主修改不触发 guest `inotify`。
- guest `flock`/`fcntl` 文件锁仅在单个 VFS 挂载实例内生效，不跨独立挂载或 Sentry 共享。
- `Exclusive` 挂载假定宿主目录不会被绕过 `decorfs` 的外部程序直接修改（跨 `decorfs` 挂载或容器的修改实时可见）；与宿主外部共享的目录必须使用默认 `Shared` bind 挂载。
- 存储层提供**最终一致性 + Scrub 修复**而非逐操作崩溃事务回滚；严禁绕过 `decorfs` 直接修改 `<dataDir>/decorfs/` 内部目录，Sentry 之外读写容器文件须统一使用[`framework/decorfs` 宿主 API](internals.md#宿主侧调用方)。guest `root` 仍受 App UID 安全边界约束，见[安全模型](../../architecture/security.md)。
