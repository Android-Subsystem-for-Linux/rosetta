# 宿主文件系统：文件如何共享与保存

[文档目录](../../README.md) · [内部实现](implementation.md) · [恢复](recovery.md) · [性能](../../results/filesystem.md)

**容器的 rootfs 和宿主 bind 挂载由 decorfs 提供。文件内容直接保存在宿主文件中；容器删除不会删除这些文件，也不会清除仍属于原文件的 guest 所有权和扩展属性。** 调用方通过标准 OCI root/bind 指定来源，普通程序使用 Linux 文件调用，无需专用文件接口。准备 rootfs 的方法见[rootfs](../../runtime/rootfs.md)。

decorfs 在 Sentry 进程内直接实现 gVisor VFS（虚拟文件系统接口），在访客的挂载表中使用类型 `decorfs`。FD 是打开文件的句柄；inode 表示文件对象，一个 inode 可以有多个名字。不同容器访问同一宿主 inode 时共享内容和虚拟属性。

```mermaid
flowchart LR
    App["调用方提供 rootfs / bind 来源"] --> Mount["decorfs 挂载"]
    Program["容器中的普通程序"] --> VFS["Sentry VFS：路径 / 权限 / FD"]
    Mount --> VFS
    VFS --> Host["宿主文件：内容 / mode / 大小 / 时间"]
    VFS --> Metadata["共享属性：guest UID/GID / xattr"]
    VFS --> Links["硬链接模拟：共享 256 桶"]
```

## 文件操作的可见行为

| 需求 | decorfs 的行为 |
|---|---|
| 读写与替换文件 | 普通读写使用真实宿主 FD；创建、rename、unlink 修改宿主目录。已经打开的文件不会因原名字被替换而指向新文件 |
| 改名后继续使用挂载 | 挂载准备时固定来源 inode。来源随后改名不会使当前挂载改指其他对象；checkpoint 恢复另有[来源与名字要求](../../runtime/checkpoint.md) |
| 多容器共享文件 | 同一宿主 dev/ino（设备号与 inode 号）共享 guest 所有权、xattr 和模拟硬链接计数；不同文件自然独立 |
| chown / chmod | guest UID/GID 使用稀疏槽保存覆盖；chmod 修改真实宿主 mode。宿主错误正常返回，不以数据库值伪装 chmod 成功 |
| 扩展属性 | guest xattr 保存在共享桶表，按 Linux 名称空间规则授权；具体边界见[文件属性](../metadata/overview.md) |
| 追加写 | 在 inode 锁内刷新大小并定位写入；`F_SETFL` 可切换追加状态。与外部写者的并发限制见下文 |
| 硬链接 | 先尝试宿主操作；需要模拟时使用 [link2symlink](../hardlinks/architecture.md)，guest 仍看到原文件类型和共享属性。桶数固定为 256 |
| 删除最后一个名字 | 已有 FD、映射继续持有原 inode，`nlink` 可为 0。属性不在 unlink 或容器退出时立即删除 |
| 只读挂载 | 同时约束 VFS 写请求和宿主操作；合成挂载点只用于命名空间装配 |
| 查询存储容量 | `statfs` 返回宿主块大小、容量和名字长度，类型使用固定 VFS 标识；不提供宿主文件系统的全部专有接口 |
| 同步 | `fsync` 同步真实文件和该 inode 所在的属性桶；`fdatasync` 保持数据同步范围。失败返回真实错误 |

guest root 仍受 Android App UID 的宿主能力约束。对于 App 自有、可 chmod 的文件，decorfs 可在协调锁内临时补足访问位并恢复，具体规则见[权限适配](../metadata/dac.md)。不同容器并不获得独立的宿主 UID 隔离，见[安全模型](../../architecture/security.md)。

## 映射、目录和特殊文件

普通 mmap 优先直接映射宿主 FD；只读与只写句柄因权限变化无法合并时，已有映射保留 gVisor 所需的页缓存与写回，新 mmap 仍受可用数据句柄约束。文件与映射都按最后一个引用释放，不能以关闭某个 guest FD 推断全部宿主资源已经回收。

目录描述迭代一个快照，回到偏移 0 后重新读取；路径查询则逐级核对宿主名称和属性，不把缓存中的名字长期视为不变。外部宿主修改不会自动产生 guest inotify 事件。

| 类型 | 支持边界 |
|---|---|
| Unix socket | 根据 HostUDS 策略使用宿主 endpoint；禁用或创建受限时可使用 Sentry 内的合成 endpoint |
| FIFO | 根据 HostFIFO 策略打开宿主 FIFO，非阻塞宿主 FD 配合就绪通知实现 guest 等待；创建受限时可使用 Sentry 管道 |
| 字符设备 | 交给 VFS 已注册设备实现，未知设备返回 `ENXIO` |
| 块设备 | 不透传宿主块设备 |
| PTY | 由 devpts 和既有宿主 FD 导入路径提供，宿主错误不降级隐藏 |

## 需要知道的限制

- decorfs 不是完整 Linux 磁盘文件系统：不支持 `O_TMPFILE` 的匿名 inode 发布和 guest POSIX ACL。其他 VFS 文件系统（例如 tmpfs）的能力独立决定。
- `SEEK_DATA` / `SEEK_HOLE` 将普通文件视为连续数据，`stat` 的占用块数按逻辑大小估算，不提供精确的宿主稀疏区间和物理空间统计。
- guest `flock` / `fcntl` 文件锁属于同一 decorfs inode 的 VFS 锁表，独立挂载实例或 Sentry 之间不共享该锁表。内部桶锁只协调属性与名称操作。
- 追加写对齐 Gofer Shared 模式：同一 inode 实例内串行，但其他 Sentry、独立挂载实例或宿主程序可能在查询大小与写入之间改变文件，不保证与这些外部写者原子追加。
- 进程崩溃有[操作恢复](recovery.md)；掉电和内核崩溃没有每次操作跨属性表和宿主目录的原子落盘保证。
- 绕过 decorfs 直接修改宿主目录，不受其桶锁约束；删除重建造成的 inode 复用，以及直接改动内部 l2s 名字，存在[生命周期限制](../metadata/overview.md#inode-生命周期)。不要自行编辑 decorfs 的属性表、协调页或 l2s 承载目录。

性能及测量范围见[当前结果](../../results/filesystem.md)，功能验收口径见[验收说明](../../development/validation.md#宿主文件系统验收)。
