# 宿主硬链接兼容

[文件系统架构](../filesystem/architecture.md) · [桶与并发](locking.md) · [生命周期](lifecycle.md) · [表结构](../metadata/storage.md#file_links)

**App 共享固定 256 个桶。每个桶目录既存放承载对象，也直接充当跨进程锁载体。对象按原 inode 选桶，不按容器、rootfs 或挂载源分区。** 文件呈现与异常边界对标 PRoot；没有中间软链接、逐路径账本或恢复系统。

```mermaid
flowchart TB
    A["Sentry / directfs 的 HostFS"] --> I["原宿主 dev + ino"]
    B["Gofer / 原 LISAFS 的 HostFS"] --> I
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

- 桶号是三位补零的十进制数。哈希固定为 FNV-1a 64：依次输入 `LE64(host_dev)`、`LE64(host_ino)` 的 16 个字节，无随机种子；结果 `% 256 + 1`。实现集中在 HostFS，不新增 DB 桶号字段。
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

模拟名字直接指向固定承载路径，HostFS 将它呈现为原对象：类型、dev/ino、open/getdents/readlink 和 FD 语义不泄露内部软链接。原对象本身若是用户软链接，readlink 仍返回其原内容。

guest nlink = `真实 nlink - 1 个承载目录项 + link_count`。原生与模拟硬链接可以混用。名字和父目录 rename 不改变对象 ID；覆盖其他对象、删除最后模拟名字的规则见[生命周期](lifecycle.md)。

App、Supervisor 不增加管理接口；容器启停、删除和 Supervisor 更替均不清除共享承载对象、计数、所有权或 xattr。普通已打开 FD 的 read/write/mmap 不新增桶锁或 DB 查询，已有 KillPriv 行为保留。

PRoot 的[原 inode 移动与名字呈现](https://github.com/termux/proot/blob/a179d3e8a4e045aaa1fb8cc3284f23509d96d353/src/extension/link2symlink/link2symlink.c)用于语义参考；HostFS 使用 Go 实现与共享 DB，不增加 ptrace 或 LISAFS 消息。

## 成本与验证

**256 是指定的固定桶数，并非经过比较后宣称的最优值。** 普通已打开 FD 的数据 read/write/mmap 不增加桶锁或 DB 查询；名称和虚拟属性操作承担协调成本。

### 真机原语测量

Redmi 22101317C / Android API34，普通 App UID，Android/arm64 Go 测试 ELF；它不是 debug/release APK 的容器性能结果。未固定 CPU，名称/等待各 5 组、每组约 1 秒；首次初始化另测 7 组，每组仅一次，以下为中位数。

| 测量 | 结果 | 范围 |
|---|---:|---|
| 空目录首次 Open + Close | 62.9 ms | 含 SQLite 建库、创建 256 个目录和测试临时目录准备 |
| 已有目录 Open + Close | 3.09 ms | 复用既有 DB 与 256 目录；桶 FD 尚未打开 |
| Link + Unlink 一对 | 0.977 ms | App 的真实硬链接拒绝路径，复用已有承载对象，含计数读写 |
| 名称操作吞吐 | 2048 次/秒 | 上述 Link、Unlink 各计一次 |
| 8 个独立实例争用同一桶 | 34.0 µs/对 | 取得/释放 EX 的总体吞吐成本 |
| 同一争用中的取得耗时 | 239 µs/次 | 包含进程内/内核锁等待与计时开销，不是无争用 flock 成本 |

测试 ELF SHA-256：`71c97a8815c62879d13893a25cd43e1081879170dba8394928973ca3187f6eb0`。这些数字用于记录局部成本；不代替同一冻结 APK 的 guest 性能和 baseline，不据此改变桶数。

### FD 与语义验证

- 初始化打开 0 个桶 FD；按需增加，每个 HostFS 实例最多 256 个。Root 导入一个已删除文件的 FD 只打开其自身桶，不打开其他桶。
- Close 等活跃锁租约结束后关闭目录 FD；目录即使为空也保留原 inode，后续 Open 复用它。
- API26/API36 与真机 App UID 已验证目录 flags、多进程 SH/EX、首末读者、退出/SIGKILL 释放、排序/碰撞、公开 Link 竞争、受限父目录、覆盖/交换、FD/mmap 及 SQL 故障收尾。
- App UID 验证真实 hardlink 拒绝后的 l2s。允许原生 hardlink 的 API26 `su` 诊断域另验证真实/模拟链接混用；诊断只操作测试临时目录，产品权限保持普通 App UID。
