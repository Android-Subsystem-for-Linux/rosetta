# 宿主文件系统

[文档目录](../../README.md) · [后端与接缝](backend.md) · [验收](../../development/validation.md#宿主文件系统验收)

**directfs 通过树外 FileBackend 后端统一原生文件操作、必要的虚拟属性和 PRoot 风格的 link2symlink（下称 l2s：宿主拒绝硬链接时，把原 inode 移入私有桶目录，再用软链接呈现各个名字）。同一宿主 inode 只有一份共享属性，不按容器建立属性视图。**

## 一层文件后端

```mermaid
flowchart TB
    Guest["guest syscall"] --> VFS["Sentry：原 VFS / 权限算法 / inode 缓存"]
    VFS --> Direct["directfs：本地文件前端"]
    Direct --> Local["Sentry 内 FileBackend"]
    Direct -->|"保留的挂载 / socket 路径"| LISA["原 LISAFS"]
    LISA --> Proxy["Gofer 内 FileBackend<br/>同一份 Go 实现"]
    Local --> Native["宿主 FD / 真实文件 / mode"]
    Proxy --> Native
    Local --> Links["树外 l2s<br/>App 共享 256 桶<br/>固定承载文件 / 直接软链接"]
    Proxy --> Links
    Local --> DB[("filesystem.db<br/>按真实 dev/ino 共享<br/>属性 / 计数 / 未完成操作")]
    Proxy --> DB
```

FileBackend 是 `core/pkg/sentry/fsimpl/appfs` 中的文件后端，不是新进程或新的 VFS。它在实际读取/修改文件属性的同一层访问 DB。Sentry 的 VFS 不直接查询 SQL，也不维护另一份覆盖真实 mode/ACL 的完整元数据模型。

DB 连接出现在哪个进程，取决于文件操作在哪执行：directfs 的后端在 Sentry，保留的 LISAFS 后端在 Gofer。两边共用代码、schema 和文件身份规则，不各写一套元数据实现。

Gofer 与 Sentry 是一对一的固定角色，交付挂载根 FD，并处理原 LISAFS 保留的 socket/根节点操作。

## appfs 原生 VFS

`core/pkg/sentry/fsimpl/appfs` 直接实现 `vfs.FilesystemType` 与 `vfs.FilesystemImpl`，与 tmpfs 同级运行在 Sentry 中，不是 directfs 或 Gofer 的包装。宿主文件系统保存内容、真实 inode、mode、大小和时间；appfs 内部使用 SQLite、固定桶与宿主 FD 实现 owner、xattr、l2s、DAC 和恢复。Sentry 通用 VFS 不接触 SQL。

每个 Kernel 的 `FilesystemType` 持有共享元数据存储与协调目录。`PrepareMount` 在 Sentry 内解析并固定源引用、校验类型和 HostUDS/HostFIFO 策略，再把唯一所有权交给根 inode；不需要 Gofer 挂载 FD 或全局 FD 注册表。dentry/inode 管理路径、缓存、锁和映射，`MmapCachedFile` 继续提供 `memmap.File.DataFD`。UDS 通过 gVisor transport，FIFO、设备、synthetic 节点和重验证保留各自语义。

当前产品仍由 directfs/Gofer 装配宿主挂载，appfs 的原生 VFS 与定点测试已经存在，但产品切换、旧角色清理和完整验收不是同一事实；后续以切换后的完整验证为准。

## directfs 与普通 App UID

上游 directfs 通过目录 FD 减少 Gofer 往返，但创建、chown、stat、getdents 等直接使用宿主属性。FileBackend 在这些操作边界适配 guest 所有权、l2s 和 DAC；原 VFS 权限算法、缓存及数据 FD 路径继续使用上游。

Sentry 与 Gofer 都是普通 App UID，没有 runsc 特权启动、真实 user namespace、pivot_root 或额外宿主 capabilities。文件操作放到 Sentry 不会增加权限：Android、SELinux、只读和真实文件系统错误始终是上限。

## 宿主与虚拟操作分工

| 语义 | 权威与实现 |
|---|---|
| mode、内容、大小、时间、真实 dev/ino | 宿主文件；chmod 必须真实执行，不能改 DB 代替成功 |
| guest 进程 UID/GID / capabilities | 原 gVisor 内核，不映射为 Android 进程身份 |
| 文件 guest UID/GID | 默认投影加稀疏 `file_ownership` 覆盖，见[所有权](../metadata/overview.md) |
| guest xattr | 由 FileBackend DB 后端提供已有字节值语义；不改为宿主 user.*，不为值长度修改 LISAFS |
| guest POSIX ACL | 宿主文件采用上游 Gofer 的支持边界，不提供完整虚拟 ACL；tmpfs 的原能力保留 |
| 伪 root 的 DAC 适配 | App 自有且可 chmod 的对象，必要时临时补 owner 位并恢复，具体规则见[DAC](../metadata/dac.md) |
| 硬链接模拟 | 保留 PRoot 的原 inode 与透明名字思路；固定 256 桶目录兼任 flock 锁载体，固定承载文件名、直接软链接，DB 每个对象一行计数，见[l2s](../hardlinks/architecture.md) |

**表名和字段职责见[存储契约](../metadata/storage.md)。** mode、虚拟所有权、xattr 和 l2s 数量都随原宿主 inode 共享。file_ownership/file_xattrs 以 host_dev/host_ino 关联，不含 container_id；不同 rootfs 中的不同 inode 自然独立。容器删除不删除共享文件属性。

## 固定边界

- LISAFS 消息、字段、编解码和协商保持上游；不新增元数据 RPC。
- 不改 VFS/auth 的权限算法，不复制一套 guest VFS；DB、l2s 与 DAC 具体逻辑在树外。
- rootfs 直接访问宿主文件；运行资源由 assets API 提供到独立只读 guest tmpfs，x64loader 不产生宿主资源副本。
- 未完成的出生、rename 覆盖、l2s 和临时权限操作由[恢复协议](recovery.md)协调；不建立全树扫描或永久路径/FD 镜像。无数据迁移，卸载重装。

## 依据

[上游 Directfs](https://gvisor.dev/blog/2023/06/27/directfs/)说明目录 FD 访问模型及宿主权限前提。Android 的 FileBackend 扩展与树内接缝见[文件后端](backend.md)，定点验证见[验收](../../development/validation.md#宿主文件系统验收)。
