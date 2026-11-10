# 共享文件属性的一致性

[文件系统](../filesystem/architecture.md) · [表结构](storage.md) · [inode 生命周期](overview.md#inode-生命周期) · [内部实现](../filesystem/implementation.md)

**同一宿主 inode 只有一份 guest 所有权和扩展属性。** hardlink、bind、l2s 别名与已经打开的 FD 都以真实 dev/ino（设备号与 inode 号）关联这份属性，不按容器划分；容器删除不清空它。

```mermaid
flowchart LR
    A["容器 A 的名字或 FD"] --> ID["真实 dev / ino"]
    B["容器 B 的名字或 FD"] --> ID
    ID --> DB[("file_ownership / file_xattrs / file_links")]
    DB --> Attributes["guest 属性视图"]
    Host["真实宿主 statx"] --> Attributes
```

## 协调与生存期

名称、属性、模拟链接计数和临时权限遵守[固定 256 桶规则](../hardlinks/locking.md)：读者持共享锁，修改者持排他锁，多桶按序取得，名字在锁内复核。普通读取与直接 mmap 使用原数据 FD；普通写入的 capability 检查不额外取得 inode 桶锁。必要的真实 mode 修改仍在相应桶锁内执行。

最后名字删除与最后引用释放是不同事件。仍由名字、FD 或映射持有的原 inode 继续使用原属性；只有确认新 inode 实际创建时，才清除同 ID 的旧记录。宿主绕过 appfs 的删除重建限制见[inode 生命周期](overview.md#inode-生命周期)。

## 元数据缓存如何保持一致

SQLite 是属性和恢复记录的权威。`filesystem.revision` 是位于同一 dataDir 的 8 字节共享映射，只用于判断缓存能否复用；它不保存属性，也不提供掉电持久性保证。

```mermaid
sequenceDiagram
    participant W as 写者
    participant R as 共享发布标记
    participant D as SQLite
    W->>D: BEGIN IMMEDIATE，取得 SQLite 写锁
    W->>D: 更新属性 / 计数 / 恢复记录
    W->>R: 提交前发布新的奇数版本
    W->>D: COMMIT，释放 SQLite 写锁
    W->>R: 仅当前版本仍属于本事务时发布偶数
```

同一 `store` 的本地 Mutex 保护固定写连接。跨进程直接复用 SQLite 的单写者顺序：事务更新由 SQLite 隔离，只有即将 `COMMIT` 时才领取新的奇数版本。提交后使用 compare-and-swap（比较当前值后再更新）发布本事务的偶数版本；若下一事务已经领取新版本，旧写者不再修改它。因此不需要额外的跨进程 flock，也不会把下一写者的未提交状态标为稳定。SQL 事务不反向取得 inode 桶锁。

| 标记状态 | 读者规则 |
|---|---|
| 与缓存相同的偶数 | 已有 inode 租约保护下可复用 owner/l2s 缓存和“无恢复记录”的判断 |
| 不同版本 | 清空属性缓存，重新查询是否有恢复记录；查询失败返回错误 |
| 奇数 | 每次重新查询恢复记录是否为空；同版本的 owner/l2s 缓存仍由 inode 租约保护。capability 缺失结果不可复用，不自旋等待写者 |
| 写者在提交与发布之间退出 | 标记保持奇数，读者继续查询 SQLite，能看到已经提交的记录；下一个成功写事务重新发布偶数 |

提交失败但回滚成功时也发布偶数；回滚失败保留奇数并报告错误。提交之前的普通语句失败不改变发布版本。初始化先采样版本再查询，避免把提交前的查询结果绑定到提交后的版本。

稳定版本的奇偶判定参考[Linux 序列计数器](https://docs.kernel.org/locking/seqlock.html)。这里由 SQLite 串行化事务更新，提交后的版本发布可与下一事务重叠，归属由条件原子更新保证；读者遇到未完成发布时查询数据库，允许写者被调度或进程退出，不采用内核 seqlock 的自旋读循环。

| 缓存内容 | 范围与失效 |
|---|---|
| guest owner / l2s 计数 | 每个 store 最多缓存 1000 个 inode；满时清空。属性读取在刚检查过版本的 inode 租约内完成 |
| 恢复记录是否为空 | 只有稳定偶数版本可复用空结果；非空时仍按真实 inode 的索引查询参与操作 |
| capability 不存在 | 每个固定 `hostFile` 只记一个版本号。查询前后必须为同一偶数，才能记住不存在；后续写入只在该版本仍有效时跳过 SQL |
| xattr 值 | 不缓存；Get/Set/List/Remove 使用共享库 |
| mode / 大小 / 时间 | 由真实宿主 statx 提供，不用虚拟属性缓存代替 |

所有属性和操作记录变更，包括 xattr 删除和恢复收尾，都经过相同发布入口。每个 store 的连接总上限为四个；主连接承担写事务，空闲时复用来执行单行读取，其余连接供并发读取和结果集迭代，空闲时最多额外保留一个。连接、语句和映射随 store 关闭。

## 属性操作的顺序

| 操作 | 保证 |
|---|---|
| 路径查询 | 逐级重验证名称与属性，观察其他 Sentry 的修改 |
| FD 属性调用 | 授权使用的 owner/mode 同样刷新，不能只检查路径入口 |
| xattr CREATE / REPLACE | 存在性判断与更新在同一短事务中执行 |
| xattr REMOVE | 根据实际删除行数决定成功或 `ENODATA` |
| 单字段 chown | 只更新请求中的 UID 或 GID；不以旧快照覆盖另一列 |
| chown 与 capability | 同一事务更新所有权并清除需要移除的 capability |

并发修改按实际提交顺序生效，不把多个独立调用合并成原子操作。事务只包含 SQL，不包住宿主文件 I/O、桶锁等待或 RPC。

## security.capability 与普通写入

`security.capability` 表示执行文件时可授予的 guest 能力。它保存在共享库，宿主内核不会替 appfs 清除这个虚拟值。因此 write、truncate、allocate 在改变数据前执行必要清除；真实宿主 SUID/SGID 由宿主与 appfs 的 mode 处理路径完成。

普通文件通常没有 capability。appfs 首次检查共享索引后，可在稳定发布版本内复用“不存在”的结果；另一容器设置属性并返回后，旧 FD 的后续写入必须看到版本变化并清除新值。未完成发布、版本变化和数据库错误都不能授权跳过检查。缺失属性不启动 SQLite 写事务，读取和映射也不为这项检查访问 SQL。

清除语义以 Linux 的 [file_remove_privs](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/mm/filemap.c#3730)和 [commoncap](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/security/commoncap.c#279)为参照。共享库及其版本检查是 appfs 的实现选择；并发设置与数据写入的整段操作不是跨 Sentry 的单一内核事务。mmap 沿用 gVisor 的映射行为，不增加逐页写通知或逐访存检查。

属性错误在数据变化前正常返回，不写入真实宿主 security 名称空间作为替代。普通 owner/xattr、旧 FD 后置设置 capability、并发 CREATE/REPLACE、容器删除和提交发布中断的验收见[验证说明](../../development/validation.md#宿主文件系统验收)。
