# decorfs：容器的宿主文件系统

[文档目录](../../README.md) · [性能](../../results/filesystem.md) · [验收](../../development/validation.md#宿主文件系统验收) · [术语表](../../guide/glossary.md)

**容器的 rootfs 和宿主 bind 挂载由 decorfs 提供。文件内容直接保存在宿主文件中；容器删除不会删除这些文件，也不会清除仍属于原文件的 guest 所有权和扩展属性。** 调用方通过标准 OCI root/bind 指定来源，普通程序使用 Linux 文件调用，没有专用文件接口。准备 rootfs 的方法见 [rootfs](../../runtime/rootfs.md)。

decorfs 在 Sentry 进程内直接实现 gVisor VFS（虚拟文件系统接口），在 guest 挂载表中的类型是 `decorfs`。FD 是打开文件的句柄；inode 表示文件对象，一个 inode 可以有多个名字。不同容器访问同一宿主 inode 时共享内容和虚拟属性。

```mermaid
flowchart LR
    App["调用方提供 rootfs / bind 来源"] --> Mount["decorfs 挂载"]
    Program["容器中的普通程序"] --> VFS["Sentry VFS：路径 / 权限 / FD"]
    Mount --> VFS
    VFS --> Host["宿主文件：内容 / mode / 大小 / 时间"]
    VFS --> Metadata["filesystem/：guest UID/GID / xattr / l2s 计数"]
```

## 本专题的页面

| 想知道 | 页面 |
|---|---|
| guest 看到的 UID/GID、chmod、ACL、xattr 和文件能力 | [所有权、权限与扩展属性](ownership.md) |
| guest root 被宿主 owner 位挡住时怎样处理 | [临时权限适配](dac.md) |
| Android 不允许硬链接时怎样模拟 | [硬链接模拟（l2s）](hardlinks.md) |
| `filesystem/` 里有哪些文件、每个字段在哪 | [存储布局](layout.md) |
| 多个 Sentry 怎样互斥，读者为什么不取锁 | [并发协调](concurrency.md) |
| 进程被杀后未完成的操作怎样补完或撤回 | [操作恢复](recovery.md) |
| VFS 对象、热路径与源码分工 | [原生 VFS 实现](implementation.md) |

## 文件操作的可见行为

| 需求 | decorfs 的行为 |
|---|---|
| 读写与替换文件 | 普通读写使用真实宿主 FD；创建、rename、unlink 修改宿主目录。已经打开的文件不会因原名字被替换而指向新文件 |
| 改名后继续使用挂载 | 挂载准备时固定来源 inode，来源随后改名不会使当前挂载改指其他对象；checkpoint 恢复另有[来源与名字要求](../../runtime/checkpoint.md) |
| 多容器共享文件 | 同一宿主 dev/ino（设备号与 inode 号）共享 guest 所有权、xattr 和模拟硬链接计数；不同文件互相独立 |
| chown / chmod | guest UID/GID 用稀疏槽保存覆盖；chmod 修改真实宿主 mode，宿主错误正常返回 |
| 扩展属性 | guest xattr 保存在共享桶表，按 Linux 名称空间规则授权 |
| 追加写 | 在 inode 锁内刷新大小并定位写入；`F_SETFL` 可切换追加状态。与外部写者的并发限制见下文 |
| 硬链接 | 先尝试宿主操作，被拒绝时用 l2s 模拟，guest 仍看到原文件类型和共享属性 |
| 删除最后一个名字 | 已有 FD、映射继续持有原 inode，`nlink` 可为 0；属性不在 unlink 或容器退出时删除 |
| 只读挂载 | 同时约束 VFS 写请求和宿主操作；合成挂载点只用于命名空间装配 |
| 查询存储容量 | `statfs` 返回宿主块大小、容量和名字长度，类型使用固定 VFS 标识 |
| 同步 | `fsync` 同步真实文件和该 inode 所在的属性桶，`fdatasync` 只同步数据；失败返回真实错误 |

guest root 仍受 Android App UID 的宿主能力约束，不同容器也不获得独立的宿主 UID 隔离，见[安全模型](../../architecture/security.md)。

## 映射、目录和特殊文件

普通 mmap 优先直接映射宿主 FD；只读与只写句柄因权限变化无法合并时，已有映射保留 gVisor 所需的页缓存与写回，新 mmap 仍受可用数据句柄约束。文件与映射都按最后一个引用释放，关闭某个 guest FD 不代表宿主资源已经回收。

目录描述迭代一个快照，回到偏移 0 后重新读取；路径查询逐级核对宿主名称和属性，不把缓存中的名字长期视为不变。外部宿主修改不会产生 guest inotify 事件。

| 类型 | 支持边界 |
|---|---|
| Unix socket | 根据 HostUDS 策略使用宿主 endpoint；禁用或创建受限时使用 Sentry 内的合成 endpoint |
| FIFO | 根据 HostFIFO 策略打开宿主 FIFO，非阻塞宿主 FD 配合就绪通知实现 guest 等待；创建受限时使用 Sentry 管道 |
| 字符设备 | 交给 VFS 已注册设备实现，未知设备返回 `ENXIO` |
| 块设备 | 不透传宿主块设备 |
| PTY | 由 devpts 和既有宿主 FD 导入路径提供，宿主错误不降级隐藏 |

## 镜像层挂载

镜像的每一层是宿主上的一个目录，按 OCI 层格式保存删除标记：删除 `X` 记为空的普通文件 `.wh.X`，不透明目录（下层内容不再合并进来）里有 `.wh..wh..opq`。App UID 不能创建 0:0 字符设备，这与 fuse-overlayfs 无特权时的格式相同。以层模式（`MountOptions.Layer`）挂载时，decorfs 把这个格式转换成 gVisor overlay 认识的形式，overlay 本身不改：

| 宿主目录里 | overlay 看到的 |
|---|---|
| `.wh.X` | 名为 `X` 的 0:0 字符设备；同目录有真实的 `X` 时以真实条目为准 |
| `.wh..wh..opq` | 目录的 `trusted.overlay.opaque` 为 `y` |
| 以 `.wh.` 开头的名字 | 不存在；创建返回 `EINVAL` |
| 名字长度上限 | 宿主上限减 4，给 `.wh.` 前缀留位 |

overlay 在可写层上创建删除标记、设置不透明属性时，decorfs 写入对应的 `.wh.` 文件；改名覆盖删除标记时一并删掉 `.wh.X`；删除只剩标记文件的目录时先移除 `.wh..wh..opq`。因此可写层始终是合法的 OCI 层，导出时直接打包。

## 需要知道的限制

- decorfs 不是完整的 Linux 磁盘文件系统：不支持 `O_TMPFILE` 的匿名 inode 发布和 guest POSIX ACL。tmpfs 等其他 VFS 文件系统的能力独立决定。
- `SEEK_DATA` / `SEEK_HOLE` 把普通文件视为连续数据，`stat` 的占用块数按逻辑大小估算，不提供宿主稀疏区间和物理空间统计。
- guest `flock` / `fcntl` 文件锁属于同一 decorfs inode 的 VFS 锁表，独立挂载实例或 Sentry 之间不共享。
- 追加写对齐 Gofer Shared 模式：同一 inode 实例内串行，但其他 Sentry、独立挂载实例或宿主程序可能在查询大小与写入之间改变文件，不保证与这些外部写者原子追加。
- 进程崩溃后有[操作恢复](recovery.md)；掉电和内核崩溃没有逐操作跨属性表和宿主目录的原子落盘保证。
- 绕过 decorfs 直接修改宿主目录不受其桶锁约束；删除重建造成的 inode 复用见 [inode 生命周期](ownership.md#inode-生命周期)。不要自行编辑 `filesystem/` 下的属性表、`state` 页或 l2s 承载对象。
