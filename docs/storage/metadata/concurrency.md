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

SQLite 是属性和恢复记录的权威。`filesystem.revision` 是位于同一 dataDir 的共享映射，只用于判断缓存能否复用；它不保存属性，也不提供掉电持久性保证。映射分为 64 字节对齐的槽位：槽 0 发布 `file_operations` 的变化，槽 `1+b` 发布 bucket `b` 的 `file_ownership` / `file_xattrs` / `file_links` 变化。

```mermaid
sequenceDiagram
    participant W as 写者
    participant S as 本事务触碰的槽
    participant D as SQLite
    W->>D: BEGIN IMMEDIATE，取得 SQLite 写锁
    W->>D: 更新属性 / 计数 / 恢复记录
    W->>S: 提交前把每个触碰的槽推进到奇数
    W->>D: COMMIT，释放 SQLite 写锁
    W->>S: 仅当槽仍属于本事务时推进到偶数
```

写事务的固定写连接在 action 内记录实际触碰的 bucket 和 `file_operations`；`store.write` 在 `COMMIT` 前对全部触碰槽 `begin`，成功后逐个 `finish`。提交失败且回滚成功也发布偶数；回滚失败保留奇数。进程在提交与发布之间退出时，只有对应的槽停在奇数，读者对该槽查询 SQLite。不同 bucket 的提交互不失效；普通属性提交不触碰 operations 槽。

| 槽状态 | 读者规则 |
|---|---|
| 与缓存相同的偶数 | 复用该槽的缓存结论（属性条目或“操作表为空”） |
| 不同版本 | 属性：重新查询该 inode 的 owner/l2s 行；operations：重新查询操作表是否为空 |
| 奇数 | 该槽的缓存不可复用，每次查询 SQLite；其他偶数槽不受影响 |
| 写者在提交与发布之间退出 | 该槽保持奇数，读者继续查询 SQLite，能看到已经提交的记录；下一次成功写事务重新发布偶数 |

属性条目只有在“查询前采样的偶数版本”与“查询后复核的版本”一致时才写入；复核失败或版本为奇数时不缓存。未知或非法的槽状态一律按不可复用处理。

稳定版本的奇偶判定参考[Linux 序列计数器](https://docs.kernel.org/locking/seqlock.html)。这里由 SQLite 串行化事务更新，提交后的版本发布可与下一事务重叠，归属由条件原子更新保证；读者遇到未完成发布时查询数据库，允许写者被调度或进程退出，不采用内核 seqlock 的自旋读循环。

| 缓存内容 | 范围与失效 |
|---|---|
| guest owner / l2s 计数 | 每个 bucket 一个分片，最多 16 个 inode；只在该 bucket 的偶数版本未变时命中。满时清空该分片，不影响其他 bucket |
| 恢复记录是否为空 | 只缓存稳定偶数 operations 版本的全局空表结论；非空时仍按真实 inode 的索引查询参与操作。热路径只读原子变量 |
| capability 不存在 | 每个固定 `hostFile` 只记一个 bucket 版本号。查询前后必须为同一偶数，才能记住不存在；后续写入只在该版本仍有效时跳过 SQL |
| xattr 值 | 不缓存；Get/Set/List/Remove 使用共享库 |
| mode / 大小 / 时间 | 由真实宿主 statx 提供，不用虚拟属性缓存代替 |

同一 dataDir 只能由同一次构建的 Sentry 进程共享；升级按卸载重装、空数据部署，发布槽布局不做跨构建兼容。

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
