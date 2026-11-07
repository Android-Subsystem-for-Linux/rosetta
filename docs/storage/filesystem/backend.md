# appfs 的宿主操作与元数据

[文件系统架构](architecture.md) · [验收](../../development/validation.md#宿主文件系统验收) · [术语表](../../guide/glossary.md)

**appfs 在原生 VFS 的文件操作层组合宿主结果和必要的虚拟属性。Sentry 保留 guest 内核算法；宿主 FD、SQLite、l2s 与 DAC 都是 appfs 的内部实现，由同一个 appfs 实现组合。**

## 操作契约

```mermaid
flowchart LR
    Input["VFS 文件请求"] --> AppFS["appfs：解析原对象 / 执行宿主操作"]
    AppFS --> Raw["statx / openat / FD / chmod / getdents"]
    AppFS --> Owner["稀疏 UID/GID 与 guest xattr"]
    AppFS --> L2S["l2s 名字 / DB 计数 / 恢复"]
    Raw --> Result["同一文件的类型、数据、属性与 errno"]
    Owner --> Result
    L2S --> Result
```

| 操作族 | 输入 | 结果 |
|---|---|---|
| PrepareMount / Lookup / Stat | 根或父目录引用、名字、flags / mask | 固定原 inode 的引用和合成 stat；l2s 名字呈现原类型 |
| Open | 文件引用、原 open flags | 真实数据 FD；读写权限由 guest 授权和实际打开共同决定 |
| Create / Mkdir / Symlink / Mknod | 父引用、名字、guest mode/UID/GID 与类型 | 原创建结果、必要 owner 登记及可用 FD；完成前不向 VFS 发布 |
| SetStat | 文件引用、属性 mask 和值 | UID/GID 更新稀疏 owner；mode/size/time 真实执行；保留部分成功与原 errno |
| Link / Unlink / Rename | 源/目标引用、名字和 flags | 原生或 l2s 名字操作、短事务和节点退役；不改固定承载名 |
| Read / Write / Sync | 共享数据 FD、偏移和同步范围 | 原生数据结果；显式 fsync 还同步虚拟属性 DB，错误直接返回 |
| Getdents / Readlink | 目录或文件引用 | guest 名字、原对象类型与身份；不泄露内部 l2s 目标 |
| Get/Set/List/RemoveXattr | 文件引用、名称/值/flags/size | 共享 guest xattr 字节值与错误规则 |
| UDS / FIFO | 类型、名字、策略和连接参数 | 宿主或 synthetic endpoint；宿主操作使用 App 身份并清理失败节点 |

文件引用持有 O_PATH 控制 FD 和真实 dev/ino；需要数据描述时经 `/proc/self/fd/N` 重新打开，因此已删除文件仍可打开和映射。最后名字删除后，已有 FD 的 nlink=0 是真实结果；仅请求 NLINK 的 stat 也必须刷新。检查 App 是否拥有文件时使用原始宿主 stat，不能把投影后的 guest UID/GID 当宿主权限凭证。

## 原生实现的位置

| appfs 实现 | 职责 |
|---|---|
| `mount.go` / `vfs_fs.go` | Kernel 级共享实例、PreparedMount、每 mount 的 VFS 状态与释放 |
| `dentry.go` / `inode*.go` / `host_inode.go` | dentry/inode 身份、元数据、缓存、宿主节点和重验证 |
| `vfs_lookup.go` / `vfs_create.go` / `vfs_open.go` / `vfs_unlink.go` / `vfs_stat.go` | 路径、权限、创建、打开、名称和属性操作 |
| `regular_*.go` / `directory.go` / `special_file.go` | 普通读写、目录、特殊 FD 与同步 |
| `regular_mmap.go` / `handle.go` | DataFD、映射页和宿主句柄生命周期 |
| `vfs_socket.go` | 原生 UDS bind/listen/accept/connect 与 synthetic 边界 |
| `file.go` / `host_*.go` / `links.go` | 宿主 FD、路径、创建、名称和 l2s |
| `store.go` / `store_metadata.go` / `operation.go` / `schema.go` | SQL 计划、短事务、共享属性缓存、恢复与唯一 schema 应用 |

gVisor 通用 VFS 继续负责 sticky/SGID、挂载、FD 和权限算法。appfs 不增加虚拟 mode、ACL、持久 revision 或私有文件 RPC。上游 `pkg/sentry/fsimpl/gofer` 相对固定上游零定制，不是这些实现的调用方或回退。

## 一致性与热路径

- 共享 DB 是元数据的权威；虚拟属性按[数据库版本核对缓存](../metadata/concurrency.md#元数据缓存如何保持一致)。dentry 重验证与宿主 stat 更新保持真实结构。
- 目录变更与临时 DAC 使用[固定 256 桶](../hardlinks/locking.md)；父目录和对象均按真实 dev/ino 选桶，跨进程使用桶目录 flock，多桶排序去重后取得。
- DB 事务不包文件 I/O、RPC 或锁等待；计数、必要属性和提交决定通过[操作日志](recovery.md)恢复。没有独立文件 RPC，因此也不存在客户端持锁等待文件服务端的双层锁。
- 普通读取和 mmap 不查 SQLite。普通写入在实际数据变化前检查共享 `security.capability`；不存在时不启动写事务，存在时在数据变化前完成必要清除。
- Getdents 不为每项加载虚拟 owner/xattr。stat 按 mask 组合必要字段，不把一次完整元数据查询放进所有操作。
- 元数据 DB 成本与移除独立文件进程后的收益分别测量，不能提前宣称净收益。

独立 tmpfs、proc、sysfs、devtmpfs、devpts 等继续使用通用实现，不接 appfs DB。assets 的只读运行挂载也不转成宿主资源文件。
