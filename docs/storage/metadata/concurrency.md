# 共享属性 · 一致性约束

[文件系统架构](../filesystem/architecture.md) · [表结构](storage.md) · [inode 生命周期](overview.md#inode-生命周期) · [术语表](../../guide/glossary.md)

**同一宿主 inode 只有一份虚拟所有权和 xattr。共享是文件属性语义，不额外按容器隔离。**

```mermaid
flowchart TB
    A["容器 A / appfs"] --> Key["真实 host_dev + host_ino"]
    B["容器 B / appfs"] --> Key
    Alias["hardlink / bind / l2s 名字"] --> Key
    Key --> DB[("同一份 file_ownership / file_xattrs")]
    DB --> Read["后续元数据调用读取共享值"]
    Data["read / write / mmap"] --> FD["原数据 FD<br/>必要权限清除访问共享属性"]
```

## 统一协调

appfs 的名字、计数、属性和临时权限使用[固定 256 桶的协调规则](../hardlinks/locking.md)。普通文件和父目录按原 dev/ino 选桶，即使不在承载目录内也一样；l2s 别名不使用软链接自身身份。元数据读走 SH，修改走 EX，多个参与者按桶号排序去重，名字在锁内重查。SQL 事务不包文件 I/O、RPC 或锁等待。

已有数据 FD 的普通 read/mmap 不新增桶锁或 DB 查询;write 在修改前执行已有共享 capability 检查，没有 capability 时不取得 SQLite 写锁。

### 元数据缓存如何保持一致

SQLite 仍是唯一权威。`store` 在 `dataDir/databases` 下映射 8 字节的 `filesystem.revision`（`MAP_SHARED`）：写事务在 `COMMIT` 之前与提交成功之后各原子递增一次，读者取得名称屏障与 inode 桶锁后读取这个共享计数，与缓存的序号比较。写者持有相关 inode 的桶锁，读者拿到租约时先前的提交都已结束，因此计数不变时不需要任何 SQL；计数变化时才清空属性缓存并重新读取操作表是否为空。

两次递增各有职责：`COMMIT` 前的那次保证被杀死或回滚的事务不会掩盖已完成的提交（计数只增不减，最坏情况是多次无效清空）；提交后的那次让恰好在提交中途读到序号的读者下次重新核对。计数器在同一 data directory 的所有 Sentry 进程间共享同一映射，提交方与读取方不需要通知协议，也没有后台轮询；崩溃后计数留在页缓存或文件中，只用于判断“是否变化”，不要求单调或持久。

| 内容 | 规则 |
|---|---|
| 属性 | 缓存虚拟 UID/GID 与 l2s 计数，包括默认属性；最多容纳与 VFS 默认 dentry 预算相同的 1000 个 inode，满时清空，不另设 LRU 链 |
| 失效 | 共享计数变化后清空属性，并重新读取操作表是否为空；查询失败原样返回错误，不使用旧缓存继续操作 |
| 恢复 | 只有已核对计数且操作表为空时，才省略按 inode 查询操作范围；存在操作时仍按原索引判断是否需要恢复 |
| 使用范围 | 属性读取始终处于刚完成计数检查的桶锁租约内；同 inode 的修改需要排他锁，不能在检查与使用之间提交。无关 inode 的提交只会造成额外失效 |
| 连接与生命周期 | 连接上限仍为 4；版本检查不占用连接，操作表查询使用普通连接池。连接、语句、映射与缓存随 store 关闭 |
| 宿主属性与 xattr | mode、大小、时间等仍读取真实宿主 statx；xattr 与 capability 不进入此缓存，已有 FD 的 KillPriv 仍查询共享库 |

新 inode 的属性重置、名字操作与崩溃恢复对数据库的实际修改都经过同一写入口，因此都由这次递增覆盖。修订映射只服务于失效判断，不是第二份元数据，也不改变“SQLite 唯一权威”。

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

[inode 生命周期](overview.md#inode-生命周期)区分最后名字删除与最后打开引用释放。

最后名字删除与最后打开引用释放是两个不同事件。所有权/xattr 不在 unlink 时立即删除；仍有原 FD 的进程继续通过同一 dev/ino 读写 DB。容器退出、删除或新建都不重置旧 inode 的属性。

新 inode 的旧记录重置与残留行见[生命周期](overview.md#inode-生命周期)。

所核对的 [fakeroot 1.25.3 process_unlink](https://sources.debian.org/src/fakeroot/1.25.3-1.1/faked.c)依据最后名字计数删除节点，并未因此提供完整的跨进程 FD 属性生命周期。这不能作为更强保证的依据。

## security.capability

它保存文件执行时可授予的 guest 能力。虚拟值在 DB，宿主数据写入不会替我们清除该值；真实宿主 SUID/SGID 清除仍保留原路径。

清除语义来自 Linux:普通写入路径先执行 [file_remove_privs](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/mm/filemap.c#3730),[commoncap](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/security/commoncap.c#279) 检查并移除 `security.capability`。每次写入查询 SQLite 是 appfs 存储虚拟属性的实现选择，不是 Linux 要求使用数据库。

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

真实宿主文件的 security namespace 不允许 guest 直接写入，宿主自身写入的权限清理由宿主内核负责。上游 tmpfs 的写入调用 inode.xattrs.KillPriv，直接操作共同 xattr 存储，不以某个 FD 曾经看到的空值作为跳过依据；appfs 的共享 DB 也必须遵守同一语义。

appfs 保留既有虚拟 capability 的设置能力，因此相应清除必须操作共享 DB，在数据变化前完成必要清除;chown 的 owner 和 capability 使用同一事务。A 完成设置后，B 的旧 FD 再写入，也要看到并清除该值；不把错误的负缓存列为可接受行为。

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

两个独立 appfs 实例及两个真实容器交错验证：所有权、xattr、单字段 chown、CREATE/REPLACE 竞争、容器删除保留属性、打开后由另一容器删除，以及 capability 后置设置。普通数据路径单独核对 SQL 数量与宿主 I/O 路径。

宿主文件 ACL 的收窄与共享范围无关。原 posix_acl_test 使用 tmpfs/测试自行创建的 overlay；保留其完整覆盖，并另行验证宿主文件的不支持边界。
