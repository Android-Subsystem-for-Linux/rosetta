# decorfs 的原生 VFS 实现

[decorfs](overview.md) · [并发协调](concurrency.md) · [存储布局](layout.md) · [性能](../../results/filesystem.md)

**decorfs 只有一条文件实现路径：Sentry VFS 直接调用宿主 FD 操作，并按需要合成虚拟属性。** `Host` 管理一个进程内共享的存储与协调资源，`HostFile` 拥有固定真实 inode 的控制 FD。在 Sentry 里它们位于 VFS 之下；Sentry 之外准备 guest 文件的进程直接使用它们，见[宿主侧调用方](#宿主侧调用方)。它们不是另一套 VFS 或可替换的文件服务。

## 对象、职责与生命周期

```mermaid
flowchart TB
    Type["每 Kernel 一个 FilesystemType"] --> Shared["Host：state 页 / 桶表 / 名称屏障"]
    Type --> Mounts["每次挂载的 filesystem"]
    Mounts --> Dentry["dentry：名称与父子关系"]
    Dentry --> Inode["inode：VFS 元数据 / 锁 / 映射"]
    Inode --> Real["hostInode → HostFile：拥有 O_PATH FD"]
    Inode --> Synthetic["合成目录 / socket / pipe"]
    Real --> Shared
    Inode --> Data["共享读写 FD / mmap 引用"]
```

| 对象 | 所有权与关闭 |
|---|---|
| `FilesystemType` / `Host` | 一个 Kernel 的挂载共享 `state` 页、256 个按需打开的桶和名称屏障。关闭时等活跃操作结束，再同步本实例写过的桶并释放资源 |
| `PreparedMount` | 持有已解析来源的一个 `HostFile`。VFS 接纳时消费引用；失败或取消准备时由 `Close` 释放 |
| `filesystem` | 持有该挂载的名称树、inode 编号映射、缓存和同步列表；不复制共享属性存储 |
| `dentry` / `inode` | 多个名字可引用同一 inode。合成 inode 没有宿主文件，宿主 inode 使用明确的 `*hostInode` 类型 |
| `HostFile` | 唯一拥有控制 FD，关闭后立即将 FD 置为无效，重复清理不会关闭已经复用的描述符 |
| 普通文件数据句柄 | inode 共享 read/write 句柄，guest 文件描述分别保存偏移与 flags；追加与定位写入使用同一数据句柄 |
| 映射 | `MmapCachedFile` 持有页引用与数据 FD，最后映射引用释放后回收。拆分读写句柄的真实回退保留页缓存和写回 |
| `specialFileFD` | 只拥有宿主 FIFO/socket 的非阻塞 FD、就绪队列和 checkpoint 管道数据；不承担普通文件定位、追加或 mmap |

checkpoint 恢复时宿主 FD 不进入镜像，按挂载来源和名字重新打开；宿主 inode 的类型身份在重新打开之前仍然存在，所以合成 inode 与“尚未恢复 FD 的宿主 inode”不能用同一个空指针状态表示。详细前提见 [checkpoint](../../runtime/checkpoint.md)。

## 热路径

| 路径 | 必要工作 |
|---|---|
| 已缓存普通名称 | 在父目录和原 inode 桶的一次[观察](concurrency.md#读者观察与共享租约)内，以相对父 FD 的 statx 核对名字；身份匹配后合成共享属性，不为同一次核对重复打开 O_PATH FD |
| 符号链接与 l2s | 在同一次观察内使用统一名称解析器，核对目录项和最终 inode；替换或消失使 VFS 名称缓存失效 |
| 未缓存名称 | 在父目录的观察内打开并固定真实引用；宿主拒绝 search 时取父目录桶 EX 临时补位后重做 |
| 普通读取与直接 mmap | 直接使用真实数据 FD，不读 decorfs 共享状态 |
| 普通写入 | 先观察 guest 文件能力，存在时在 inode 桶 EX 内清除，再写宿主数据 FD，见[文件能力与普通写入](ownership.md#文件能力与普通写入) |
| 创建、改名、硬链接和删除 | 在参与桶的 EX 内执行宿主步骤；决定记录一次写入，属性落在桶内槽，不包住文件 I/O |
| 目录枚举 | 在目录桶的观察内复用已经打开的共享读 FD，重置位置后取得快照；普通条目只核对身份与类型，不逐项读取 owner/xattr |

名称缓存采用共享重验证：真实宿主 mode、大小和时间按所需路径刷新，虚拟 owner 和 l2s 计数在 inode 桶的观察内读取当前桶表。

## 宿主侧调用方

Sentry 之外也有进程要写 guest 将看到的文件，例如容器引擎在 engine 进程里把镜像层解到层目录、删除不再引用的层目录和 local 卷目录。这类调用方使用同一套 `Host`/`HostFile`，与 Sentry 一样参与[并发协调](concurrency.md)和[操作恢复](recovery.md)，不另写一份 `filesystem/` 的读写。

| 入口 | 作用 |
|---|---|
| `OpenHost(dataDir)` | 打开 `<dataDir>/filesystem/`（首次使用时创建），恢复被杀进程留下的待办操作；用完 `Close` |
| `Host.Resolve(path, readonly)` | 固定绝对路径上的 inode，返回调用方拥有的 `HostFile`；`filesystem/` 内的路径返回 `EACCES` |
| `Lookup` / `ReadDir` / `Stat` / `Readlink` / `Open` | guest 视角的查找、枚举、stat（guest UID/GID、含 l2s 的 nlink）、链接目标和数据 FD |
| `Create` / `Mkdir` / `Mknod` / `Symlink` | 新建 inode：先重置同 ID 的旧属性，再记录非默认 owner |
| `Link` / `Unlink` / `Rename` / `RemoveAll` | 名字变更；宿主拒绝硬链接时走 l2s。`Host.RemoveAll` 与 `HostFile.RemoveAll` 逐项 `Unlink`，补足只读目录缺少的属主权限并释放 l2s 计数与承载对象 |
| `SetStat` / `Chmod` / `SetXattr` / `GetXattr` / `ListXattr` / `RemoveXattr` | mode、时间、owner 与 guest xattr |

调用方传入的 UID/GID 就是 guest 看到的数值。用普通系统调用绕过这套接口的改动与其他绕过者限制相同：新建的 inode 可能继承旧槽，`os.RemoveAll` 会留下 l2s 承载对象。

## 与 Gofer 的取舍

| 机制 | 固定版本 Gofer 的适用范围 | decorfs 的选择 |
|---|---|---|
| inode 实现分派 | 同时支持 LISAFS 和 directfs | 只有宿主 inode 与合成节点，使用具体类型，不维护后端分派 |
| 缓存模式 | 支持独占、写穿和共享来源 | 来源可被其他 Sentry 修改，固定采用共享重验证语义，移除不可达的模式与状态 |
| 数据句柄与 mmap | 共享读写句柄；权限变化后可能拆分，保留映射回退 | 保留这些真实约束与生命周期，直接消费宿主 FD |
| 追加与目录读取 | 追加由本地 inode 锁协调并刷新大小；目录枚举重置并复用读 FD | 使用相同机制，不新增跨 Sentry 追加保证或额外追加 FD |
| `statfs` 类型 | 固定 VFS 标识 | 相同，不用宿主类型暗示完整支持其专有接口 |
| 稀疏属性与操作恢复 | 不承担 | 由 decorfs 内部存储负责，不形成第二套 VFS |

通用 VFS 的权限、挂载、FD 引用和映射接口复用 gVisor；本地宿主操作不经过 Gofer/LISAFS。

## 源码位置

| 文件 | 职责 |
|---|---|
| `mount.go` / `resource_mount.go` / `vfs_fs.go` | 挂载输入、资源目录挂载、Kernel 共享实例、每挂载 VFS 生命周期 |
| `dentry.go` / `inode*.go` / `host_inode.go` | 名称和 inode 身份、元数据、数据句柄与映射 |
| `vfs_*.go` / `xattr_vfs.go` / `revalidate.go` | 路径解析、权限、重验证、创建、名字和属性操作 |
| `regular_*.go` / `handle.go` / `directory.go` / `special_file.go` | 普通数据、数据句柄、目录快照、宿主流 |
| `host_*.go` / `links.go` | 共享协调、固定 FD、原生操作、权限适配和 l2s |
| `store.go` / `metadata_*.go` / `state_page.go` / `operation.go` | 槽、桶表映射与换代、待办记录、`state` 页与恢复判定 |
| `save_restore.go` / `restore_deleted.go` | checkpoint 的保存与重开 |

支持范围和缺口见[使用与能力](overview.md)，效果以[完整程序测量](../../results/filesystem.md)为准。
