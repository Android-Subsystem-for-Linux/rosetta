# 宿主文件元数据 · 生命周期 review

[模型](file-metadata-design.md) · [DB](file-metadata-storage.md) · [实施](file-metadata-implementation.md)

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
| 扩展关闭/按同一 container_id 重开 | 宿主文件记录从 DB 恢复；tmpfs 内容与元数据随 Kernel 释放；容器 stopped 状态按[进程生命周期](process-lifecycle.md)处理 |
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
