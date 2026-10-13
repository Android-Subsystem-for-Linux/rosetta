# 共享属性 · 一致性约束

[文件系统架构](../filesystem/architecture.md) · [表结构](storage.md) · [inode 生命周期](lifecycle.md)

**同一宿主 inode 只有一份虚拟所有权和 xattr。共享是文件属性语义，不额外按容器隔离。**

```mermaid
flowchart TB
    A["容器 A / FileBackend"] --> Key["真实 host_dev + host_ino"]
    B["容器 B / FileBackend"] --> Key
    Alias["hardlink / bind / l2s 名字"] --> Key
    Key --> DB[("同一份 file_ownership / file_xattrs")]
    DB --> Read["后续元数据调用读取共享值"]
    Data["read / write / mmap"] --> FD["原数据 FD<br/>必要权限清除访问共享属性"]
```

## 统一协调

FileBackend 的名字、计数、属性和临时权限使用[固定 256 桶的协调规则](../hardlinks/locking.md)。普通文件和父目录按原 dev/ino 选桶，即使不在承载目录内也一样；l2s 别名不使用软链接自身身份。元数据读走 SH，修改走 EX，多个参与者按桶号排序去重，名字在锁内重查。SQL 事务不包文件 I/O、RPC 或锁等待。

已有数据 FD 的普通 read/mmap 不新增桶锁或 DB 查询;write 在修改前执行已有共享 capability 检查,没有 capability 时不取得 SQLite 写锁。

## 有名字的文件

| 路径 | 契约 |
|---|---|
| stat / chown / chmod / xattr | 同一真实 inode 使用相同 DB 键；没有 container_id 或每容器覆盖层 |
| 路径访问 | 宿主挂载采用上游 InteropModeShared，即 cache=remote_revalidating；不能用 exclusive 缓存长期屏蔽外部修改 |
| FD 的元数据调用 | 授权使用的 owner/mode 也须刷新；只刷新路径查找不能覆盖 fchown/fgetxattr 等 FD 入口 |
| xattr 的 CREATE/REPLACE/REMOVE | 存在性判断与更新由同一个短 SQL 事务协调，不能拿另一个进程修改前的内存结果决定成功 |
| chown 的单字段更新 | 只更新请求中的 UID 或 GID；不能用旧快照覆盖另一个进程刚修改的另一列 |
| 数据操作 | 原 FD/DataFD/MapFile；仅必要权限清除访问属性存储，无额外元数据 RPC、轮询或内核通知 |

DB 的提交顺序决定共享属性变更的顺序。并发修改同一个字段以实际提交结果为准；不承诺将两个独立调用合并为原子操作。

## 名字消失与 FD 生存

```mermaid
sequenceDiagram
    participant A as 容器 A
    participant D as 共享属性 DB
    participant B as 容器 B
    B->>B: 打开文件，保留原 FD
    A->>A: 删除最后一个名字
    Note over A,B: nlink=0，B 的 FD 仍然有效
    B->>D: 通过 FD 访问虚拟 owner/xattr
    Note over D,B: 不能依赖 A 私有内存里的退役快照
```

最后名字删除与最后打开引用释放是两个不同事件。所有权/xattr 不在 unlink 时立即删除；仍有原 FD 的进程继续通过同一 dev/ino 读写 DB。容器退出、删除或新建都不重置旧 inode 的属性。

确认创建新 inode 时先清同 ID 的旧记录，防止编号复用继承旧属性。无需全局 FD 引用表，代价是销毁后的残留行可能保留到 ID 再次使用，见[生命周期](lifecycle.md)。不把残留行称为活 inode，也不承诺立即释放所有 DB 空间。

所核对的 [fakeroot 1.25.3 process_unlink](https://sources.debian.org/src/fakeroot/1.25.3-1.1/faked.c)依据最后名字计数删除节点，并未因此提供完整的跨进程 FD 属性生命周期。这不能作为更强保证的依据。

## security.capability

它保存文件执行时可授予的 guest 能力。虚拟值在 DB，宿主数据写入不会替我们清除该值；真实宿主 SUID/SGID 清除仍保留原路径。

清除语义来自 Linux:普通写入路径先执行 [file_remove_privs](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/mm/filemap.c#3730),[commoncap](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/security/commoncap.c#279) 检查并移除 `security.capability`。每次写入查询 SQLite 是 FileBackend 存储虚拟属性的实现选择,不是 Linux 要求使用数据库。

```mermaid
sequenceDiagram
    participant A as 容器 A
    participant D as 共享属性 DB
    participant B as 容器 B / 已有 FD
    A->>D: 设置 security.capability
    A-->>A: 提交成功
    B->>D: 按真实 inode 执行 KillPriv
    D-->>B: 当前值已清除，或本来就不存在
    B->>B: 执行原文件数据写入
    B-->>B: 返回原写入结果 / 属性错误
```

原版 Gofer 的宿主属性来自真实文件系统；其 security namespace 不允许 guest 直接写入，宿主写入的权限清理由宿主内核负责。上游 tmpfs 的写入则调用 inode.xattrs.KillPriv，直接操作该 inode 的共同 xattr 存储，不以某个 FD 曾经看到的空值作为跳过依据。

FileBackend 保留既有虚拟 capability 的设置能力，因此相应清除必须操作共享 DB，在数据变化前完成必要清除;chown 的 owner 和 capability 使用同一事务。A 完成设置后，B 的旧 FD 再写入，也要看到并清除该值；不把错误的负缓存列为可接受行为。

| 路径 | 实现约束 |
|---|---|
| Get/Set/List/RemoveXattr | 共享 DB 是权威；没有每容器或永久进程内 xattr 副本 |
| write / truncate / chown 的 KillPriv | 按真实 dev/ino 检查并清除共享 security.capability，不依赖进程内“该属性不存在”的旧结果 |
| 没有 capability 的普通文件写入 | 允许必要的索引读取；不为空值发起 SQLite 写事务，不加载整份 xattr |
| 普通读取 / 数据 FD / 映射访问 | 保留原数据路径，不为 inode 身份校验、内容哈希或数据搬运查询 DB |
| mmap | 保留原 gVisor 映射语义，不新增页写通知或自建脏页协议；按固定上游实际行为核对 |

检查/清除与设置的先后由实际共享存储操作决定；并发调用不假定某个进程的缓存永远有效。DB 错误正常传播，不返回假成功，也不把虚拟属性偷偷写回宿主 security namespace。

相关元数据成本通过定点测试测量；优化保持共享属性语义，不新增同步 RPC、持久 revision 或源码哈希。名称与 DAC 的中断由有界操作记录恢复。

## 验证

两个独立 FileBackend 实例及两个真实容器交错验证：所有权、xattr、单字段 chown、CREATE/REPLACE 竞争、容器删除保留属性、打开后由另一容器删除，以及 capability 后置设置。普通数据路径单独核对 SQL/RPC 数量。

宿主文件 ACL 的收窄与共享范围无关。原 posix_acl_test 使用 tmpfs/测试自行创建的 overlay；保留其完整覆盖，并另行验证宿主文件的不支持边界。
