# 宿主文件元数据 · DB review

[行为](file-metadata-design.md) · [生命周期](file-metadata-lifecycle.md) · [共享 DB](supervisor-database.md)

**同一个 rosetta.db，两个明确职责的表：file_inodes 保存每个宿主 inode 的虚拟基础属性和 ACL，file_xattrs 保存该 inode 的命名属性。删除 xattr_overlay 和前稿分散表，不迁移。**

`file_inodes` 每个 inode 一行；`file_xattrs` 每个属性一行。两表共同组成完整的文件元数据，由一个 Store、同一事务与缓存管理。基础字段固定，命名属性数量和名称可变；拆表允许单独更新属性，避免重新编码整份属性集合。表数本身不证明性能优势。

```mermaid
flowchart TB
    DB[("rosetta.db / WAL")] --> Management["管理表：Room"]
    DB --> Cache["native_cache_objects：sentry"]
    DB --> Meta["file_inodes：sentry"]
    Meta --> Attr["file_xattrs：sentry<br/>外键到同一节点"]
    S["每个容器的 Sentry<br/>树外 MetadataStore"] --> Meta
    S --> Attr
```

| file_inodes 字段 | 含义 |
|---|---|
| container_id, host_dev, host_ino | 联合主键；真实 FD 的 dev/ino，不是 guest VFS 对外 inode 号 |
| uid, gid | 非空，虚拟初始域的 guest owner |
| mode | 非空，guest 权限/特殊位；文件类型取真实 inode |
| access_acl, default_acl | 可空，原 POSIX ACL 编码，ID 在虚拟初始域；空表示无虚拟 ACL |
| metadata_ctime_ns | guest 元数据更新时间，与宿主 ctime 分开 |
| revision | 同节点的提交序号，用于快照与并发变更；不是接口/格式版本号 |

| file_xattrs 字段 | 含义 |
|---|---|
| container_id, host_dev, host_ino, name | 联合主键；前三项外键关联 file_inodes |
| value | 非空 BLOB，guest 字节值；包括规范化后的 security.capability |
| 删除 | 删除 row；无宿主 fallback，因此无需 removed/tombstone 字段 |

ACL 不放进 file_xattrs；mode 等价 ACL 消失后仍保留 mode。新 inode 的初始元数据、继承 ACL 与必要属性先完整登记，再向 guest 发布成功。普通 xattr 的 CREATE/REPLACE、remove、List、size=0/ERANGE 都按同一事务与原错误规则。

```mermaid
flowchart LR
    Auth["原 VFS 校验 + 宿主管理范围"] --> Tx["短 DB 事务：节点与属性变更"]
    Tx --> Commit["COMMIT / revision"]
    Commit --> Cache["原子发布不可变快照"]
    Cache --> Reply["返回成功"]
```

SQL 事务内不做真实文件 I/O、Binder 或等待。DB 不可用返回元数据错误，不能回退到宿主 xattr 或无 ACL 放行。读取缺少节点只在明确的导入/创建路径初始化，不把任意 DB 错误当作“没有记录”。

默认按容器分区；同容器同一真实 inode 的所有 hard link/挂载别名共享元数据，不以路径当主键。container_id 来自 Sentry 已有的权威启动记录，构建 Runtime 时传给树外 Store，不让 guest 自报；不新增注册 Binder。

Sentry 统一 store 为每个活 inode 提供有界缓存/负缓存，按 inode 串行变更，不加跨全部文件的大锁。本容器所有宿主挂载共享同一 inode 权限快照；普通读写/mmap 不读 SQL，不做重复解析或属性复制。首次节点加载、显式元数据访问/变更属于冷路径。

Room 建全部目标表；Sentry 使用同一规范 DDL，不读写进程管理领域。扩展关闭后按同一 container_id 重开，可从 DB 恢复 rootfs/bind 的宿主文件元数据；这描述 Store 持久化，不增加 stopped 容器的 start 接口。容器状态按[进程生命周期](process-lifecycle.md)处理；完整删除时，在角色全部死亡后清理容器分区，同名新建使用空分区。独立 tmpfs 的内存节点不入这两张表；没有根上层副本需要关联下层 inode。

首次安装与部署都卸载重装空数据；无旧 xattr_overlay 导入、格式编号、双写或兼容模式。inode 生命周期按 Samba/fakeroot 等级，不另加通用 generation/btime 框架；外部绕行变更的已接受边界见 [生命周期](file-metadata-lifecycle.md)。
