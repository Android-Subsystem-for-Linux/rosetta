# 宿主文件系统

[文档目录](../../README.md) · [宿主操作与元数据](backend.md) · [验收](../../development/validation.md#宿主文件系统验收) · [术语表](../../guide/glossary.md)

**appfs 是 Sentry 进程内、直接对接 gVisor VFS 的原生宿主文件系统。宿主文件系统保存内容、真实 inode、mode、大小和时间；appfs 自己用 SQLite、固定桶和宿主 FD 实现稀疏 owner、guest xattr、l2s、DAC 与恢复。没有独立文件后端组件、Gofer 进程或 LISAFS 文件通道。**

## 原生 VFS 与共享状态

appfs 是直接接入 gVisor VFS（虚拟文件系统接口）的宿主文件系统。inode 是文件对象，FD 是打开句柄；l2s 是硬链接模拟，DAC 是按所有权与权限位执行的访问控制。

```mermaid
flowchart TB
    Guest["guest syscall / ELF / mmap"] --> VFS["Sentry：通用 VFS / auth / FD / mount namespace"]
    VFS --> AppFS["appfs：FilesystemType / FilesystemImpl<br/>dentry / inode / FileDescription"]
    AppFS --> Native["宿主 FD / 真实 inode / mode / 数据"]
    AppFS --> Links["l2s：App 共享 256 桶<br/>承载对象 / 内部软链接 / flock"]
    AppFS --> DB[("filesystem.db<br/>owner / xattr / links / 恢复记录")]
    VFS --> Common["proc / sysfs / tmpfs / devtmpfs / devpts<br/>保持通用实现"]
```

`core/pkg/sentry/fsimpl/appfs` 直接实现 `vfs.FilesystemType`、`vfs.FilesystemImpl` 和相应 `FileDescriptionImpl`，与 tmpfs 同级。通用 VFS、权限算法、挂载命名空间和 FD 生命周期仍由 gVisor 提供；SQL、l2s 与 DAC 是 appfs 的内部实现，不是另一套 guest VFS。

每个 Kernel 有一个 appfs `FilesystemType`，持有本进程的 SQLite 连接、固定桶、名称屏障和关闭租约。不同 Sentry 打开同一 App 数据目录，以真实 dev/ino 和 DB 共享属性；属性不按 container_id 分区，也不随容器删除。普通数据读写和 mmap 不经过通用 SQL 查询层。

## 挂载引用与只读

`MountOptionsForSpec` 把 OCI root/bind 转成 appfs 输入。`PrepareMount` 在 Sentry 内解析并固定源引用、检查 root/bind 类型及 HostUDS/HostFIFO 策略，再把唯一所有权交给 VFS 根 inode。源名字随后改名或删除，不会使已固定引用失效；没有 mount socketpair、挂载 FD 注册表或独立文件服务。

OCI 只读同时由宿主操作约束和最终 VFS mount 状态执行。挂载点创建期间保留上游 synthetic mountpoint 的装配顺序，完成后才设置根 VFS 只读。`InteropModeShared` 与逐组件重验证处理其他 Sentry 或宿主修改；`inoByKey` 只稳定 inode 编号，不作为 owner/xattr 的永久缓存。

## 宿主与虚拟操作分工

| 语义 | 权威与实现 |
|---|---|
| mode、内容、大小、时间、真实 dev/ino | 宿主文件；chmod 必须真实执行，不能用 DB 代替成功 |
| guest 进程 UID/GID / capabilities | gVisor 内核，不映射成 Android 进程身份 |
| 文件 guest UID/GID | 默认投影加稀疏 `file_ownership` 覆盖，见[所有权](../metadata/overview.md) |
| guest xattr | appfs 在 `file_xattrs` 保存字节值；不改成宿主 user.*，不扩大 SQLite 为内容或完整 ACL 存储 |
| guest POSIX ACL | 保持宿主文件既有支持边界，不提供完整虚拟 ACL；tmpfs 的原能力不变 |
| 伪 root 的 DAC 适配 | App 自有且可 chmod 的对象，必要时临时补 owner 位并恢复，见[DAC](../metadata/dac.md) |
| 硬链接模拟 | PRoot 风格 l2s；固定 256 桶兼任 flock 载体，DB 每个对象一行计数，见[l2s](../hardlinks/architecture.md) |
| guest fcntl/flock | 单 Kernel 的 `vfs.FileLocks`；固定桶锁只协调共享元数据，不冒充跨 Sentry guest 文件锁 |

`file_ownership`、`file_xattrs` 和 `file_links` 以 host_dev/host_ino 关联；不同 rootfs 中的不同 inode 自然独立。真实 inode 仍由名字、FD 或映射持有时，共享属性继续有效。确认新 inode 创建时才重置同 ID 旧记录。

## 数据、映射与特殊文件

- 普通文件使用共享宿主 read/write/mmap 句柄和 `regularFileFD` 偏移；append、truncate、sync 及必要 SUID/SGID/capability 清除保留。
- `MmapCachedFile` 实现 `memmap.File.DataFD`、页引用和最终释放，继续衔接 hosted `FilesUpdated`；不改 systrap 协议。
- UDS 由 appfs 实现 `transport.BoundSocketFD`，宿主 listener 接入 `transport.HostBoundEndpoint`，accept 后的 FD 交给 `SCMSender`。HostUDS=all 使用宿主 socket；禁用或创建受限时使用 synthetic endpoint。
- 宿主 FIFO 使用 specialFileFD、非阻塞打开和 `fdnotifier`；创建受限时复用 `pipe.VFSPipe`。路径 unlink 后，已打开描述和私有宿主引用继续存活。
- 已注册字符设备由 VFS 设备注册表处理，未知字符设备返回 ENXIO，块设备不透传。PTY 继续使用 devpts 与既有宿主 FD 导入，不重写设备驱动。
- inotify、文件锁、目录快照、rename/unlink、只读 synthetic mountpoint 与重验证都属于 appfs 的 VFS 职责。

## 固定边界

- 产品 root/bind 不经过 `fsimpl/gofer` 或 LISAFS；上游 Gofer 包本身保持原样，不作为产品回退。
- SQLite 不保存文件内容 BLOB、完整目录树或完整虚拟 mode/ACL；事务短小，不包长文件 I/O 或等待。
- rootfs 直接访问宿主文件；运行资源由 assets API 提供到独立只读 guest tmpfs，不产生宿主资源副本。
- 未完成的出生、rename 覆盖、l2s 和临时权限操作由[恢复协议](recovery.md)协调；不建立全树扫描、后台恢复 Worker 或永久路径/FD 镜像。无数据迁移，卸载重装。

具体宿主操作与错误边界见[宿主操作与元数据](backend.md)，验收结果只在实际完成后记录于[结果](../../results/acceptance.md)。
