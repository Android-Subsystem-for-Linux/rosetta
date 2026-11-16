# decorfs 的原生 VFS 实现

[使用与能力](architecture.md) · [共享属性](../metadata/concurrency.md) · [恢复协议](recovery.md) · [性能](../../results/filesystem.md)

**decorfs 只有一条文件实现路径：Sentry VFS 直接调用宿主 FD 操作，并按需要合成虚拟属性。** `hostState` 管理 Kernel 内共享的存储与协调资源，`hostFile` 拥有固定真实 inode 的控制 FD；它们是 decorfs 的内部状态和文件引用，不是另一套 VFS 或可替换文件服务。

## 对象、职责与生命周期

```mermaid
flowchart TB
    Type["每 Kernel 一个 FilesystemType"] --> Shared["hostState：state 页 / 桶表 / 名称屏障"]
    Type --> Mounts["每次挂载的 filesystem"]
    Mounts --> Dentry["dentry：名称与父子关系"]
    Dentry --> Inode["inode：VFS 元数据 / 锁 / 映射"]
    Inode --> Real["hostInode → hostFile：拥有 O_PATH FD"]
    Inode --> Synthetic["合成目录 / socket / pipe"]
    Real --> Shared
    Inode --> Data["共享读写 FD / mmap 引用"]
```

| 对象 | 所有权与关闭 |
|---|---|
| `FilesystemType` / `hostState` | 一个 Kernel 的挂载共享一组连接、256 个按需打开的桶和名称屏障。关闭停止新租约，等活跃操作结束，再释放资源 |
| `PreparedMount` | 持有已解析来源的一个 `hostFile`。VFS 接纳时消费引用；失败或取消准备时由 `Close` 释放 |
| `filesystem` | 持有该挂载的名称树、inode 编号映射、缓存和同步列表；不复制共享属性存储 |
| `dentry` / `inode` | 多个名字可引用同一 inode。合成 inode 没有宿主文件，宿主 inode 使用明确的 `*hostInode` 类型 |
| `hostFile` | 唯一拥有控制 FD，关闭后立即将 FD 置为无效，重复清理不会关闭已经复用的描述符 |
| 普通文件数据句柄 | inode 共享 read/write 句柄，guest 文件描述分别保存偏移与 flags；追加与定位写入使用同一数据句柄 |
| 映射 | `MmapCachedFile` 持有页引用与数据 FD，最后映射引用释放后回收。拆分读写句柄的真实回退保留页缓存和写回 |
| `specialFileFD` | 只拥有宿主 FIFO/socket 的非阻塞 FD、就绪队列和 checkpoint 管道数据；不承担普通文件定位、追加或 mmap |

恢复时宿主 FD 不进入镜像，依照挂载来源和名字重新打开；宿主 inode 的类型身份在重新打开之前仍然存在。合成 inode 与“尚未恢复 FD 的宿主 inode”不能用同一个空指针状态表示。详细前提见[checkpoint](../../runtime/checkpoint.md)。

## 一致性与热路径

| 路径 | 必要工作 |
|---|---|
| 已缓存普通名称 | 一次取得父目录和原 inode 的共享桶租约，以相对父 FD 的 statx 核对名字；身份匹配后合成共享属性。不为同一次核对重复打开 O_PATH FD |
| 符号链接与 l2s | 在同一租约内使用统一名称解析器，核对目录项和最终 inode。替换或消失使 VFS 名称缓存失效 |
| 未缓存名称、受限目录 | 固定真实引用；需要临时补权限时，释放共享锁再按完整集合取得排他锁，不在原锁集合上升级 |
| 普通读取与直接 mmap | 使用真实数据 FD；属性来自桶内映射，读取只取桶 SH |
| 普通写入 | 先处理 guest capability 清除，再使用宿主写调用。已确认不存在的 capability 只在所属 bucket 的发布版本保持稳定时省略 SQL，见[缓存规则](../metadata/concurrency.md#元数据缓存如何保持一致) |
| 创建、改名、硬链接和删除 | 完整名称/对象租约内执行宿主步骤；决定记录一次写入，属性落在桶内槽，不包住文件 I/O 或锁等待 |
| 目录枚举 | 在目录租约内复用已经打开的共享读 FD，重置位置后取得快照；不重复打开临时目录 FD。普通条目只核对身份与类型，不逐项读取 owner/xattr |

名称缓存只有共享重验证一种策略，不保留 exclusive/writethrough 选择、负名称缓存、xattr 副本或软链接目标副本。真实宿主 mode、大小和时间每次按所需路径刷新；虚拟 owner 和 l2s 计数的缓存受所属 bucket 的发布版本与 inode 租约约束。

## 租约、记录与换代

`store` 不再持有连接：它持有 `state` 页与 256 个桶表。写入是"记一条决定 + 改一个槽"，没有事务、没有预编译语句、没有连接池。

桶租约（目录 `flock`）提供跨进程互斥与死亡释放；记录让崩溃后的下一次访问知道该补完还是撤回；`generation` 让被重写过的表在所有进程里重新映射一次。三者的具体布局与顺序见[共享属性](../metadata/concurrency.md)与[属性存储](../metadata/storage.md)。

## 实现位置与取舍

| 机制 | 固定版本 Gofer 的适用范围 | decorfs 的选择 |
|---|---|---|
| inode 实现分派 | 同时支持 LISAFS 和 directfs | 只有宿主 inode 与合成节点，使用具体类型，不维护后端分派 |
| 缓存模式 | 支持独占、写穿和共享来源 | 来源可被其他 Sentry 修改，固定采用共享重验证语义，移除不可达的模式与状态 |
| 数据句柄与 mmap | 共享读写句柄；权限变化后可能拆分，保留映射回退 | 保留这些真实约束与生命周期，直接消费宿主 FD |
| 追加与目录读取 | 追加由本地 inode 锁协调；目录枚举重置并复用读 FD | 使用相同机制，不新增跨 Sentry 追加保证或额外追加 FD |
| 稀疏属性与操作恢复 | 不承担 decorfs 的共享映射与 l2s 存储 | 由 decorfs 内部存储负责，不形成第二套 VFS；槽与记录都在桶租约内完成 |

| 文件 | 职责 |
|---|---|
| `mount.go` / `vfs_fs.go` | 挂载输入、Kernel 共享实例、每挂载 VFS 生命周期 |
| `dentry.go` / `inode*.go` / `host_inode.go` | 名称和 inode 身份、元数据、数据句柄与映射 |
| `vfs_*.go` / `revalidate.go` | 路径解析、权限、重验证、创建、名字和属性操作 |
| `regular_*.go` / `directory.go` / `special_file.go` | 普通数据、目录快照、宿主流 |
| `host_state.go` / `host_file.go` / `host_*.go` / `links.go` | 共享协调、固定 FD、原生操作、权限适配和 l2s |
| `store.go` / `metadata_*.go` / `state_page.go` / `operation.go` | 共享槽、待办记录、协调页与恢复判定 |

通用 VFS 的权限、挂载、FD 引用和映射接口复用 gVisor；本地宿主操作不经过 Gofer/LISAFS。路径缓存需要观察其他 Sentry，因此不采用只适合独占来源的长期元数据缓存。追加写保留 Gofer Shared 模式的 inode 锁与大小刷新语义，不为可写 inode 另开追加 FD。`statfs` 类型同样保持 Gofer 的固定 VFS 标识，不用宿主类型暗示完整支持其专有接口。

支持范围和缺口见[使用与能力](architecture.md)，效果以[完整程序测量](../../results/filesystem.md)为准。
