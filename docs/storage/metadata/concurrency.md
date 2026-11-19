# 共享文件属性的一致性

[文件系统](../filesystem/architecture.md) · [存储结构](storage.md) · [inode 生命周期](overview.md#inode-生命周期) · [内部实现](../filesystem/implementation.md)

**同一宿主 inode 只有一份 guest 所有权和扩展属性。** hardlink、bind、l2s 别名与已经打开的 FD 都以真实 dev/ino 关联这份属性，不按容器划分；容器删除不清空它。

权威就是[桶内映射表](storage.md)，不再是数据库行。因此"保持一致"退化成两件事：**写者之间靠桶租约互斥，读者与写者之间靠桶租约 + 待办计数**。没有版本发布协议，也没有需要失效的缓存层。

## 三类租约

| 租约 | 载体 | 谁取 |
|---|---|---|
| 名称屏障 | 私有根目录 FD 的 `flock` | 所有操作 SH；恢复、目录改名、挂载源解析 EX |
| 桶 | 桶目录 FD 的 `flock` | 读者 SH；写者 EX |
| 记录与槽 | 无 | 都在所属桶锁内完成 |

顺序只有一条：**名称屏障 → 桶（升序）**。任何持有桶锁的路径都不同时去取名称屏障：读者遇到待办记录时先释放桶锁，再进入恢复。读者也取名称屏障 SH——恢复遍历定位时可能临时调整祖先目录权限，这一步没有桶锁可依，只能靠屏障把读者挡在外面。`create` 的子 inode 桶号要等暂存节点存在才知道，因此它任何时刻只持有一个桶锁，分三段完成，不参与排序。

死亡安全由 `flock` 提供：进程被杀时内核释放文件描述，不会留下无人释放的租约。

## 读者看到什么

读者持桶 SH 时，任何会改变该桶命名或属性的写者都被排除在外，所以它看不到转换中途的 `nlink`、看不到暂存名、也看不到临时补上的权限位。这是"读也要取桶锁"的原因，不是遗留。

取到桶 SH 后先读 `state.pending[bucket]`：

- **0**：没有未完成决定，直接读槽、`statx`、返回。
- **非 0**：释放桶锁 → 取名称屏障 EX → 恢复该桶 → 重试。稳态下这一次原子读是 0，不进慢路径。

## 写者何时需要记录

只有"一次系统调用做不完"的操作才写待办记录：create、l2s 转换/加名/删名/覆盖改名、临时权限。原生 `unlink`、原生 `rename`、`chmod`、`setxattr` 都是单步完成，不产生记录，崩溃只留前态或后态。

记录的作用域按**参与者**分摊：create 只写父目录桶（子 inode 尚无桶号），l2s 操作同时写两个父目录桶和承载对象桶。因为恢复只依据观测状态、每个分支都是赋值而不是增量，多一份副本不会引入二阶段提交，也不需要提交位。

## 换代与重映射

表被重写时 `rename` 是提交点，随后推进 `generation`。每个进程在每次取锁后比较本地映射的 generation，不同就按路径重新 `open` + `mmap` 一次（实测 5 µs，只在真的换代后发生）。旧映射在 `munmap` 之前一直可读，不会 SIGBUS：文件只增大，不缩小。

## 属性操作的顺序

| 操作 | 保证 |
|---|---|
| 路径查询 | 逐级重验证名称与属性，观察其他 Sentry 的修改 |
| FD 属性调用 | 与路径访问同一份槽，不区分入口 |
| xattr CREATE / REPLACE | 存在性判断与写入在同一次桶租约内完成 |
| xattr REMOVE | 按实际移除的条目决定成功或 `ENODATA` |
| 单字段 chown | 只改请求中的 UID 或 GID，另一项保持原值 |
| chown 与 capability | 同一次槽写入：owner 更新时清掉 `security.capability` |

并发修改按实际提交顺序生效，不把多个独立调用合并成原子操作。槽写入是两次 64 字节副本更新，不包住宿主文件 I/O。

## security.capability 与普通写入

`security.capability` 由 decorfs 保存在 inode 的属性槽中。非空普通写入、截断和分配空间在改变数据前持桶排他租约检查该属性，存在时才改槽。更换所有者或组在发布新 UID/GID 的同一次槽写入中清除文件能力，其他扩展属性和模拟链接计数继续保留。

清除语义以 Linux 的 [file_remove_privs](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/mm/filemap.c#3730) 和 [commoncap](https://android.googlesource.com/kernel/common/+/refs/tags/android15-6.6.100_r00/security/commoncap.c#279) 为参照。并发设置与数据写入的整段操作不是跨 Sentry 的单一内核事务；mmap 沿用 gVisor 的映射行为，不增加逐页写通知或逐访存检查。

属性错误在数据变化前正常返回，不写入真实宿主 security 名称空间作为替代。验收见[验证说明](../../development/validation.md#宿主文件系统验收)。
