# 宿主 inode 生命周期

[文档目录](../../README.md)

**Sentry 扩展随真实宿主 inode 与容器视图管理 DB 节点；tmpfs 继续使用原 inode 生命周期，不导入 DB。**

```mermaid
flowchart LR
    Bind["Sentry 导入原宿主 inode"] --> Live["本地 DB row / 共享快照"]
    Live --> Alias["全部 hard link / 挂载别名"]
    Live --> Unlink["原 Gofer 成功删除最后 link"]
    Unlink --> Retire["Sentry 退役 DB row"]
    Retire --> Open["旧 FD / inode 引用保留内存状态"]
    Open --> Close["最后引用释放"]
```

| 事件 | 规则 |
|---|---|
| 确认实际新建 | 重置该 dev/ino 可能残留的旧记录；不能把 O_CREAT 打开已有文件当作新建 |
| 导入已有文件 | Sentry 从原 FD 相关消息的真实 dev/ino 初始化一次；xattr/ACL 为空，不继承宿主属性 |
| 新建文件/目录 | Sentry 计算 guest 属性，原消息完成宿主创建，再在本地登记；DB 失败清理新节点与 FD（目录使用正确的删除 flags） |
| hard link / rename | 同 inode 同记录；不能按路径复制或丢弃元数据 |
| rename 覆盖 / 最后 unlink | 仅清被退役节点；有其他 link 时仍保留；已打开的旧 inode 保留快照 |
| 扩展关闭/按同一 container_id 重开 | 宿主文件记录从 DB 恢复；tmpfs 内容与元数据随 Kernel 释放；容器 stopped 状态按[进程生命周期](../../workers/lifecycle.md)处理 |
| 删除容器 | Sentry/Gofer/executor 全部死亡后清 file_inodes/file_xattrs 分区；同名新容器使用新 ID |
| Supervisor 更替 | 认养原 sentry/gofer，不能重新导入或覆盖活视图 |
| rootfs 与 bind | 原宿主文件/原 inode 直接操作；guest 元数据持久化于 DB，不创建上层副本 |

```mermaid
flowchart TB
    VFS["guest VFS"] --> Host["rootfs / bind：原宿主 inode"]
    Host --> DB["DB 元数据：同容器恢复 / 退役清理"]
    VFS --> Mem["明确的独立 tmpfs 挂载"]
    Mem --> Death["内存文件与元数据随内核消亡"]
```

```mermaid
sequenceDiagram
    participant V as Sentry VFS / 扩展
    participant G as 原 Gofer
    participant D as 本地 DB
    V->>V: 共享父节点协调创建 / 同容器别名导入
    V->>G: 原 create/mkdir 消息，真实身份/基础 mode
    G-->>V: 原 ControlFD / 真实 stat / 可用数据 FD
    V->>D: 短事务登记 guest owner/mode/继承 ACL
    D-->>V: COMMIT 或错误
    V->>V: 发布完整快照，或清理创建结果
```

创建登记期间不能让同容器挂载别名把半成品当作已有文件导入。共享父节点的协调属于低频创建/导入路径；SQL 事务不包住 Gofer RPC。具体锁顺序、目录回滚、FD 所有权与失败结果在钩子 diff 中 review。

数据操作不能靠 DB 虚拟成功：真实 create/rename/unlink 失败时保留原错误与已有记录，创建半成品需清理。实际 I/O 与 SQLite 无跨系统事务；恢复检查缺节点/孤立记录，并报告无法完成的清理。

inode 生命周期正确性对标 Samba/fakeroot：确认实际新建时重置旧记录，最后链接删除/目录删除/rename覆盖成功时清理；hardlink 共享，打开的已退役 inode 保留内存状态。宿主绕过 Gofer 删除重建（包括停止期间替换与 inode 号复用）保留同类限制，不承诺完整识别或自动纠正。不新增 generation/btime 框架、宿主标记、通知、轮询或逐 I/O 查询，不采用 Pseudo 式 abort。

默认虚拟视图按容器隔离，真实宿主权限始终作为实际操作上限。外部宿主权限变化不保证撤销已经打开的 FD；这是原 FD 语义，不做逐数据访问轮询。

所有宿主文件遇权限限制直接返回，不因 guest 虚拟 chmod 或写入失败建立磁盘/tmpfs 副本。根文件系统直接由 Gofer 提供，独立 tmpfs 不承担宿主文件的修改副本。宿主文件真实数据变更可以跨容器内核退出保留；如果需要数据隔离，使用明确独立的 rootfs 目录或文件源，不自动复制。

## 设计依据

| 实现 | 关联与清理 | 对外部删除重建的边界 |
|---|---|---|
| Samba xattr_tdb | 默认 file ID 为 dev/ino；TDB key 只编码这两项。O_CREAT\|O_EXCL 成功与 mkdir 成功后清该 ID 的旧属性；目录删除或最后 link 删除成功后清记录 | getter Fstat 后直接按 key 查库，没有 generation/btime 的通用验证；两边都绕过 Samba 的删除/创建不会触发这些钩子，这是源码推导的限制 |
| Samba acl_tdb | NT ACL 存独立 DB，16字节 dev/ino key；有 unlink 清理。共同 ACL 读取路径可比对实际 ACL 的哈希，部分配置不做比对 | ACL hash 用于实际 ACL 一致性，不是 inode 代际唯一标识；不能将它视为所有复用都被识别 |
| Samba acl_xattr | security.NTACL 直接附在真实 inode 上 | 删除 inode 时属性随 inode 消亡，新 inode 不会仅因编号复用拿到旧属性；这依赖真实宿主 xattr，不符合本项目不写宿主属性的目标 |
| 原版 PRoot fake_id0 | stat 将当前宿主用户对应成伪 UID/GID；不提供本项目这种完整持久 DB 元数据 | 没有相同的独立 DB 旧 row 问题，不能据此认为它解决了 DB inode 复用 |
| Termux PRoot 的 USERLAND 分支 | 路径旁 .proot-meta-file.<文件名> 保存 mode/uid/gid；观察到 rename/unlink 时处理旁文件 | 外部删除原文件若留下旁文件，同路径的新文件仍可能读到旧记录；路径并不自动解决对应关系。此功能有 USERLAND 编译条件，不等同默认 PRoot |
| fakeroot 1.37.1.1 | faked 按 dev/ino 查模拟属性；libfakeroot 拦截 unlink/rmdir/rename 并通知 faked，最后 link 删除时移除记录 | 当前源码注释直接说明：删除未被捕获时，新文件复用 inode 就会读到旧 owner |
| Yocto Pseudo | DB 模拟文件属性，并记录路径；对检测到的 path mismatch 采用 abort | 官方记载环境外删除导致 inode 复用和旧 mode 污染；不是无条件完美检测，未声称同路径重建也必能发现 |

源码固定点：

- [Samba xattr_tdb 创建与删除钩子](https://github.com/samba-team/samba/blob/1d2ffe9968913612afa8338f99a0b4accd5a4bcb/source3/modules/vfs_xattr_tdb.c)、[TDB dev/ino key](https://github.com/samba-team/samba/blob/1d2ffe9968913612afa8338f99a0b4accd5a4bcb/source3/lib/xattr_tdb.c)、[默认 file ID](https://github.com/samba-team/samba/blob/1d2ffe9968913612afa8338f99a0b4accd5a4bcb/source3/modules/vfs_default.c)。
- [Samba ACL TDB](https://github.com/samba-team/samba/blob/1d2ffe9968913612afa8338f99a0b4accd5a4bcb/source3/modules/vfs_acl_tdb.c)、[ACL 核验路径](https://github.com/samba-team/samba/blob/1d2ffe9968913612afa8338f99a0b4accd5a4bcb/source3/modules/vfs_acl_common.c)、[原生 xattr 后端](https://www.samba.org/samba/docs/current/man-html/vfs_acl_xattr.8.html)。
- [PRoot 上游 fake_id0](https://github.com/proot-me/proot/blob/25dc6a3134891f98a79f57ce1c2c1b23ff15cad1/src/extension/fake_id0/fake_id0.c)、[Termux 路径旁文件](https://github.com/termux/proot/blob/a179d3e8a4e045aaa1fb8cc3284f23509d96d353/src/extension/fake_id0/helper_functions.c)、[unlink](https://github.com/termux/proot/blob/a179d3e8a4e045aaa1fb8cc3284f23509d96d353/src/extension/fake_id0/unlink.c)。
- [fakeroot 1.37.1.1 删除通知源码](https://sources.debian.org/src/fakeroot/1.37.1.1-1/libfakeroot.c/)，实际读取 Debian 原始 tarball，固定版本与 SHA256 在调研产物中。
- [Pseudo 官方说明](https://wiki.yoctoproject.org/wiki/Pseudo_Abort)，官方源码站返回403，本项依据官方文档而非宣称已运行源码验证。

固定源码身份与校验信息保存在独立调研产物 .tools/audits/metadata-inode-20261008/source-audit.json，供核对来源；不进入产品依赖。
