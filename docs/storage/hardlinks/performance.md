# 固定桶的成本与验证

[架构](architecture.md) · [锁规则](locking.md) · [验收范围](../filesystem/implementation.md)

**256 是指定的固定桶数，并非经过比较后宣称的最优值。** 普通已打开 FD 的数据 read/write/mmap 不增加桶锁或 DB 查询；名称和虚拟属性操作承担协调成本。

## 真机原语测量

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

## FD 与语义验证

- 初始化打开 0 个桶 FD；按需增加，每个 HostFS 实例最多 256 个。Root 导入一个已删除文件的 FD 只打开其自身桶，不打开其他桶。
- Close 等活跃锁租约结束后关闭目录 FD；目录即使为空也保留原 inode，后续 Open 复用它。
- API26/API36 与真机 App UID 已验证目录 flags、多进程 SH/EX、首末读者、退出/SIGKILL 释放、排序/碰撞、公开 Link 竞争、受限父目录、覆盖/交换、FD/mmap 及 SQL 故障收尾。
- App UID 验证真实 hardlink 拒绝后的 l2s。允许原生 hardlink 的 API26 `su` 诊断域另验证真实/模拟链接混用；诊断只操作测试临时目录，产品权限保持普通 App UID。
