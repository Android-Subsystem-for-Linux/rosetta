# 宿主硬链接兼容（link2symlink）

[文件系统架构](../filesystem/architecture.md) · [桶与并发](locking.md) · [生命周期](lifecycle.md) · [表结构](../metadata/storage.md#file_links) · [术语表](../../guide/glossary.md)

Android 的 App 数据目录不允许创建真实硬链接；appfs 用 link2symlink（l2s）兼容：把原 inode 移入私有桶目录的固定名字下，每个 guest 名字成为指向它的内部软链接，呈现为原文件。

**App 共享固定 256 个桶。每个桶目录既存放承载对象，也直接充当跨进程锁载体。对象按原 inode 选桶，不按容器、rootfs 或挂载源分区。** 文件呈现对标 PRoot；名字直接指向原 inode，DB 保存对象计数。未完成的跨存储操作由同一 appfs 在访问时收尾，不建立后台恢复服务或永久逐路径账本。

硬链接是多个名字指向同一文件对象。link2symlink（l2s）在内部用软链接组织这些名字，再由 appfs 隐藏内部结构并呈现硬链接语义。

```mermaid
flowchart TB
    A["Sentry A / appfs"] --> I["原宿主 dev + ino"]
    B["Sentry B / appfs"] --> I
    I --> H["固定哈希 % 256"]
    H --> D["files/l2s/000～255<br/>目录 FD：flock<br/>目录内容：承载对象"]
    I --> DB[("filesystem.db<br/>file_links：每对象一行")]
    N["不同 rootfs / bind / hardlink 中的模拟名字"] --> O["桶内 object_id<br/>固定名字，原 inode"]
    D --- O
    DB --- O
```

## 唯一布局

```text
<dataDir>/files/l2s/
├── 000/<object_id>
├── 001/<object_id>
├── ...
└── 255/<object_id>
```

- 桶号是三位补零的十进制数。哈希固定为 FNV-1a 64：依次输入 `LE64(host_dev)`、`LE64(host_ino)` 的 16 个字节，无随机种子；结果 `% 256` 直接作为桶号，即 000～255。实现集中在 appfs，不新增 DB 桶号字段。
- `object_id` 是首次转换时生成的 128 位随机标识，沿用其固定十六进制字符串作为文件名；不随计数、名字、容器或进程改变。**十六进制对象名与十进制桶号是两回事。**
- 初始化创建固定的 256 个目录，已有目录保持原样；FD 按需打开。桶目录长期保留，空了也不删除重建；目录内没有额外锁文件。
- 只有真正发生 l2s 转换的对象移入桶，移动原 inode、不复制数据。普通宿主文件留在原位置；不同设备之间无法移动时保留真实 `EXDEV`。
- dataDir 仍规范化到真实路径；`/data/user/0` 与 `/data/data` 不形成两套桶。私有 l2s 目录在 rootfs 树外；宽泛 bind 按其父目录的 dev/ino 与名字隐藏它（查找为 ENOENT，枚举不列出），不经 FD 路径反查，直接导出被拒绝。

## 对象与名字

```mermaid
flowchart LR
    X["rootfs A / a"] -->|"内部软链接"| O["同一桶 / object_id<br/>原始 inode"]
    Y["rootfs B / b"] -->|"内部软链接"| O
    Z["已有真实硬链接"] --- O
    FD["原 FD / 映射"] --- O
```

`file_links` 只存 `object_id`、`host_dev`、`host_ino`、`link_count`：对象 ID 唯一、dev/ino 联合唯一、计数为正；每个对象一行。桶由真实身份推导，表中没有根归属、桶号或逐名字记录。唯一 SQL 定义仍在 `core/assets/files/schema/filesystem.sql`，只由 Go 执行。

模拟名字直接指向固定承载路径，appfs 将它呈现为原对象：类型、dev/ino、open/getdents/readlink 和 FD 语义不泄露内部软链接。原对象本身若是用户软链接，readlink 仍返回其原内容。

guest nlink = `真实 nlink - 1 个承载目录项 + link_count`。原生与模拟硬链接可以混用。名字和父目录 rename 不改变对象 ID；覆盖其他对象、删除最后模拟名字的规则见[生命周期](lifecycle.md)。

App、Supervisor 不增加管理接口；容器启停、删除和 Supervisor 更替均不清除共享承载对象或计数。

PRoot 的[原 inode 移动与名字呈现](https://github.com/termux/proot/blob/a179d3e8a4e045aaa1fb8cc3284f23509d96d353/src/extension/link2symlink/link2symlink.c)用于语义参考；appfs 使用 Go 实现与共享 DB，不增加 ptrace 或私有文件 RPC。

## 名称屏障与恢复

256 个桶继续按原 dev/ino 协调。l2s 的共享顶层目录另提供一个名称屏障，用于目录定位和未完成操作恢复；它不是挂载根注册表，也不按容器或 rootfs 分区。加锁顺序与共享/排他规则见[锁规则](locking.md)，操作阶段见[恢复协议](../filesystem/recovery.md)。

## 成本

**256 是指定值，不宣称最优。** 名字、属性和恢复操作承担协调成本；数据路径不进入这套协调（[共享属性](../metadata/concurrency.md#统一协调)）。实测原语成本见 [宿主文件系统原语成本](../../results/filesystem.md)。

| 操作 | 典型写事务数 |
|---|---:|
| 新生 inode / 完整内容替换 | 3：意图、属性与提交决定、发布后的日志清理 |
| 首次 l2s 转换 / 增加模拟名字 | 2：意图、计数与日志清理 |
| 删除非最后模拟名字 | 2 |
| 删除或覆盖最后模拟名字 | 3：意图、计数与提交决定、承载对象收尾后的日志清理 |
| 虚拟 owner 与必要 capability 清除 | 同一事务 1 次 |
| 普通原生 unlink / 无模拟覆盖的 rename | 不新增写事务；若需临时 DAC 则另计 |
| 一次临时 DAC 增补与恢复 | 2 |

干净的名称/属性访问按[数据库版本核对缓存](../metadata/concurrency.md#元数据缓存如何保持一致)，操作表为空时省略按 inode 的恢复范围查询，不写恢复日志。纯 Lookup 在父目录保护下做这次核对；返回属性和打开数据 FD 时再按该 inode 自身协调，真实宿主 stat 仍重新读取。

初始化打开 1 个名称屏障 FD，桶 FD 初始为 0 并按需增加，每实例最多 257 个协调目录 FD。Root 导入一个已删除文件的 FD 只打开其自身桶。Close 等活跃锁租约结束后关闭目录 FD；目录即使为空也保留原 inode，后续 Open 复用它。功能覆盖见[验收](../../development/validation.md#宿主文件系统验收)。
