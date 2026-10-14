# 宿主硬链接兼容

[文件系统架构](../filesystem/architecture.md) · [桶与并发](locking.md) · [生命周期](lifecycle.md) · [表结构](../metadata/storage.md#file_links)

**App 共享固定 256 个桶。每个桶目录既存放承载对象，也直接充当跨进程锁载体。对象按原 inode 选桶，不按容器、rootfs 或挂载源分区。** 文件呈现对标 PRoot；名字直接指向原 inode，DB 保存对象计数。未完成的跨存储操作由同一 FileBackend 在访问时收尾，不建立后台恢复服务或永久逐路径账本。

```mermaid
flowchart TB
    A["Sentry / directfs 的 FileBackend"] --> I["原宿主 dev + ino"]
    B["Gofer / 原 LISAFS 的 FileBackend"] --> I
    I --> H["固定哈希 % 256 + 1"]
    H --> D["files/l2s/001～256<br/>目录 FD：flock<br/>目录内容：承载对象"]
    I --> DB[("同一 rosetta.db<br/>file_links：每对象一行")]
    N["不同 rootfs / bind / hardlink 中的模拟名字"] --> O["桶内 object_id<br/>固定名字，原 inode"]
    D --- O
    DB --- O
```

## 唯一布局

```text
<dataDir>/files/l2s/
├── 001/<object_id>
├── 002/<object_id>
├── ...
└── 256/<object_id>
```

- 桶号是三位补零的十进制数。哈希固定为 FNV-1a 64：依次输入 `LE64(host_dev)`、`LE64(host_ino)` 的 16 个字节，无随机种子；结果 `% 256 + 1`。实现集中在 FileBackend，不新增 DB 桶号字段。
- `object_id` 是首次转换时生成的 128 位随机标识，沿用其固定十六进制字符串作为文件名；不随计数、名字、容器或进程改变。**十六进制对象名与十进制桶号是两回事。**
- 初始化创建固定的 256 个目录，已有目录保持原样；FD 按需打开。桶目录长期保留，空了也不删除重建；目录内没有额外锁文件。
- 只有真正发生 l2s 转换的对象移入桶，移动原 inode、不复制数据。普通宿主文件留在原位置；不同设备之间无法移动时保留真实 `EXDEV`。
- dataDir 仍规范化到真实路径；`/data/user/0` 与 `/data/data` 不形成两套桶。私有 l2s 目录在 rootfs 树外，宽泛 bind 隐藏它，直接导出被拒绝。

## 对象与名字

```mermaid
flowchart LR
    X["rootfs A / a"] -->|"内部软链接"| O["同一桶 / object_id<br/>原始 inode"]
    Y["rootfs B / b"] -->|"内部软链接"| O
    Z["已有真实硬链接"] --- O
    FD["原 FD / 映射"] --- O
```

`file_links` 只存 `object_id`、`host_dev`、`host_ino`、`link_count`：对象 ID 唯一、dev/ino 联合唯一、计数为正；每个对象一行。桶由真实身份推导，表中没有根归属、桶号或逐名字记录。唯一 SQL 定义仍在 `core/assets/files/schema/shared.sql`，Room 与 Go 执行同一文件。

模拟名字直接指向固定承载路径，FileBackend 将它呈现为原对象：类型、dev/ino、open/getdents/readlink 和 FD 语义不泄露内部软链接。原对象本身若是用户软链接，readlink 仍返回其原内容。

guest nlink = `真实 nlink - 1 个承载目录项 + link_count`。原生与模拟硬链接可以混用。名字和父目录 rename 不改变对象 ID；覆盖其他对象、删除最后模拟名字的规则见[生命周期](lifecycle.md)。

App、Supervisor 不增加管理接口；容器启停、删除和 Supervisor 更替均不清除共享承载对象、计数、所有权或 xattr。普通已打开 FD 的 read/write/mmap 不新增桶锁或 DB 查询，已有 KillPriv 行为保留。

PRoot 的[原 inode 移动与名字呈现](https://github.com/termux/proot/blob/a179d3e8a4e045aaa1fb8cc3284f23509d96d353/src/extension/link2symlink/link2symlink.c)用于语义参考；FileBackend 使用 Go 实现与共享 DB，不增加 ptrace 或 LISAFS 消息。

## 名称屏障与恢复

256 个桶继续按原 dev/ino 协调。l2s 的共享顶层目录另提供一个名称屏障，用于目录定位和未完成操作恢复；它不是挂载根注册表，也不按容器或 rootfs 分区。加锁顺序与共享/排他规则见[锁规则](locking.md)，操作阶段见[恢复协议](../filesystem/recovery.md)。

## 成本与验证

桶 FD 按需打开，初始为零；每实例另持有一个名称屏障目录 FD，最多 257 个协调目录 FD。Root 导入已删除文件的原 FD 只选自身 inode 的桶，不锁全部桶。目录为空也不删除重建；Close 等已进入的操作完成后释放 FD。

**256 是指定值，不宣称最优。** 名字、属性和恢复操作承担协调成本；已打开 FD 的 read/mmap 不新增这套锁或查询，write 保留必要的共享 capability 检查。

真机原语对照、初始化与锁竞争边界统一见[性能与成本](../filesystem/performance.md)；完整功能覆盖见[验收](../../development/validation.md#宿主文件系统验收)。
