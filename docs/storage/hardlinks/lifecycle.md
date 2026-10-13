# l2s 生命周期

[架构](architecture.md) · [桶与并发](locking.md) · [共享属性](../metadata/lifecycle.md) · [实施与验证](../filesystem/implementation.md)

**承载名字固定，计数属于原 inode。操作由 FileBackend 的桶锁和名称屏障协调;未完成步骤由[恢复协议](../filesystem/recovery.md)修复,没有永久逐路径账本。**

## 首次转换

```mermaid
sequenceDiagram
    participant H as FileBackend
    participant L as 对象与父目录桶
    participant F as 宿主文件系统
    participant D as 共享 DB
    H->>L: 收集、排序、去重取得 EX
    H->>H: 复核原 FD、源名字和目标名字
    H->>F: 尝试原生 linkat
    Note over H,F: 只有既有允许范围的拒绝才进入模拟
    H->>D: 提交操作意图
    H->>F: 移动原 inode 到桶/object_id
    H->>F: 原名字、目标名字各建直接软链接
    H->>D: 同一事务插入 file_links 计数 2 并删除操作记录
    H->>L: 完成权限恢复，释放锁
```

首次原生尝试只需源 inode 与目标父目录。需要移动原 inode 时，先定位源父目录，释放观察锁，再按完整集合排序取得桶锁；若别的访问者已完成转换，则复用现有对象，不再次搬移。

移动保留 inode、已有真实硬链接、原 FD、映射和虚拟属性。原对象不在同一宿主设备、没有可移动的名字或实际宿主操作被拒绝时保留真实错误；不复制数据模拟成功。

## 后续名字

| 操作 | 对象与计数 |
|---|---|
| 增加模拟名字 | 新软链接指向同一固定对象；短事务计数 +1 |
| 增加原生硬链接 | 原 inode 增加真实名字；模拟计数不变 |
| 普通 rename、父目录 rename | object_id、承载路径与计数均不变 |
| 同原 inode 的源/目标、无特殊 flags 的 rename | 保留 Linux 无操作语义，包括原生/模拟名字混用 |
| 覆盖另一个模拟名字 | 源对象计数不因搬名改变；维护被覆盖对象的模拟计数 |
| RENAME_EXCHANGE | 交换两个名字，不增减模拟名字数量 |
| 删除非最后模拟名字 | 删除对应软链接，计数 -1 |
| 删除最后模拟名字 | 移除承载目录项与计数行，桶目录保留 |

```mermaid
flowchart LR
    N["最后一个模拟名字删除"] --> C["移除 file_links 行与承载目录项"]
    C --> K["桶目录仍在<br/>同一目录 inode 继续承载锁"]
    C --> R["其他真实硬链接 / FD / 映射<br/>继续引用原 inode"]
    R --> End["最后真实引用释放<br/>宿主内核回收"]
```

所有权与 xattr 跟随原 inode，不因最后模拟名字或所有容器消失而删除。容器启停、删除、Supervisor 更替均不清共享对象；确认新的真实 inode 创建时才重置同 ID 的旧记录。

## 普通失败与异常退出

业务表提交前中断时恢复原名字;提交后完成剩余承载对象回收。计数与提交决定在同一短事务中更新。普通补偿失败保留记录,下一实例或访问先恢复再返回;恢复再次被杀可以重做。

路径作为定位使用前核对父目录和原 inode。目录移动前排空并恢复未完成名字操作。未知目录项和真实 I/O 错误不触发覆盖或无条件删除。最后名字删除仍保留原 inode 的 owner/xattr,已有真实硬链接、FD 和映射继续使用它们。

WAL/NORMAL 的保证范围是进程崩溃,没有逐操作的掉电持久化承诺。宿主绕行的删除/重建和计数限制保留;不新增全树扫描、恢复 Worker、旧表迁移或旧目录清理。

验证覆盖真实多进程、同桶碰撞、首次转换竞争、混用链接、覆盖/exchange、无名字 FD、SQL 失败及每个步骤 SIGKILL 后的重复恢复,见[实现与验收](../filesystem/implementation.md)。
