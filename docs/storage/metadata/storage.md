# 文件后端存储 · DB

[文件系统架构](../filesystem/architecture.md) · [所有权](overview.md) · [生命周期](overview.md#inode-生命周期)

**同一个 rosetta.db；FileBackend 的属性存储访问 DB。file_ownership 保存稀疏所有权，file_xattrs 保存已有 guest 属性，file_links 保存共享 l2s 计数；作用域与生命周期分开。**

```mermaid
flowchart TB
    Backend["FileBackend 属性存储<br/>在文件操作所在进程内调用"] --> DB[("rosetta.db")]
    DB --> Owner["file_ownership<br/>只有 UID/GID 覆盖"]
    DB --> Attr["file_xattrs<br/>现有名称 / BLOB 值"]
    DB --> Links["file_links<br/>App 共享承载对象，每对象一行"]
    DB --> Operations["file_operations / file_operation_scopes<br/>未完成操作及参与 inode"]
    Keys["共同键：host_dev / host_ino"] --- Owner
    Keys --- Attr
    Root["原宿主 inode"] --- Links
```

## file_ownership

| 字段 | SQLite 类型 | 职责 |
|---|---|---|
| host_dev / host_ino | INTEGER NOT NULL | 真实 inode 身份，不是 guest VFS 对外 inode 号 |
| uid / gid | INTEGER NULL | 虚拟初始域的 owner 覆盖；NULL 表示使用该项默认投影 |

联合主键为 host_dev/host_ino；至少一项 owner 覆盖非 NULL。数值是有效 guest ID，不接受非法值；chown 的 -1 在调用边界表示不修改，不把它存为 UID。覆盖恢复默认后清除相应列，两列均默认则删行。

不保存 mode、access_acl、default_acl、metadata_ctime_ns 或 revision。导入普通 root-owned 视图不自动创建行；明确创建新 inode 时仍须清理同 ID 的旧记录。

## file_xattrs

| 字段 | SQLite 类型 | 职责 |
|---|---|---|
| host_dev / host_ino | INTEGER NOT NULL | 同一个真实 inode |
| name | TEXT NOT NULL | 现有 guest xattr 名称 |
| value | BLOB NOT NULL | 现有字节值，包括规范化的 security.capability |

联合主键为 host_dev/host_ino/name。保留现有 Get/Set/List/Remove、CREATE/REPLACE、size=0/ERANGE 和完整值长度能力，不改为宿主 user.*。

**file_xattrs 不外键依赖所有权行。** 默认所有权的文件也可以有 xattr，不能为满足外键凭空插一行所有权。unlink 不据名字消失提前删除两表；确认新 inode 创建时统一重置同 ID 的旧记录，见[生命周期](overview.md#inode-生命周期)。不新增通用 inode 主表。

## file_links

**每个承载对象一行；按原宿主 inode 在整个 App 范围共享，不按容器、rootfs 或挂载源分区。**

| 字段 | SQLite 类型 | 职责 |
|---|---|---|
| object_id | TEXT NOT NULL PRIMARY KEY | 随机唯一标识，也是固定承载文件名 |
| host_dev / host_ino | INTEGER NOT NULL，联合唯一 | 原 inode 身份；多个挂载/真实 FD 找到同一对象，不重复转换 |
| link_count | INTEGER NOT NULL，正常有效行大于 0 | 模拟名字数量，不含内部承载目录项、真实硬链接或 FD |

桶号由固定哈希推导，格式为 001～256；不新增桶号字段。不含根归属、container_id、每个名字的路径、软链接 inode、阶段、revision 或操作日志；不外键依赖 file_ownership/file_xattrs。最后模拟名字删除时移除内部目录项和计数行；真实 inode 若还有其他硬链接，属性生命周期继续按真实引用处理。

object_id 保留唯一性，host_dev/host_ino 保留联合唯一约束，link_count 保留正计数约束。计数归零直接删除该行，不保存零计数的待回收状态。只在名称操作时维护对象行，不增加单独的计数服务或后台回收任务。

stat 可结合原始 nlink 与这行计数呈现 guest nlink。原生数据读写不查询计数。容器删除的既有清理不得删除该表的共享对象；文件后端只在相应名称操作中维护它。

## 单一 schema 与缓存

属性与计数表，以及未完成操作的恢复表，只在 `core/assets/files/schema/shared.sql` 定义。Room 与 Go 执行同一 Resources 资源；使用既有引擎与 WAL/NORMAL，不引入新 DB、Room 实体或永久逐名字账本。

SQL、FD 身份与文件属性组合都在 FileBackend 内。短事务不做文件 I/O 或 RPC，数据库错误不触发宿主 chown/xattr 的隐式 fallback。宿主挂载采用上游 shared 模式；元数据访问从共享 DB 读取，不把进程内 owner/xattr 副本当永久权威。普通读取/mmap 不查属性 DB；写入的必要权限清除读取共享状态，不为空值发起写事务，见[共享属性](concurrency.md)。

三张表均无 container_id。容器删除不清除共享属性或承载文件；删除原 inode 的语义见[生命周期](overview.md#inode-生命周期)。不增加 rootfs 删除通知或 l2s 清理服务。卸载重装空库，不迁移旧表或旧属性。

## 未完成操作

`file_operations` 保存操作 ID、种类、提交决定和单一 Go 实现解释的参数；`file_operation_scopes` 按真实 dev/ino 索引参与者，只外键依赖操作行，随操作完成删除。

新 inode 的旧属性清除、必要 owner 与提交决定在同一短事务中登记；owner 更新和必要 capability 清除也原子提交。普通数据读写不变成整个请求的原子操作。恢复定位、阶段和同步边界见[操作恢复](../filesystem/recovery.md)。
