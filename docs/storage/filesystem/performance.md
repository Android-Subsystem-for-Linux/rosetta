# FileBackend 性能与成本

[架构](architecture.md) · [锁规则](../hardlinks/locking.md) · [验收范围](../../development/validation.md#宿主文件系统验收)

**256 是指定的固定桶数，并非经过比较后宣称的最优值。** 已打开 FD 的 read/mmap 直接走数据路径；write 保留必要的 capability 处理。名称和虚拟属性操作承担协调成本。

## 当前原语成本

下面是 Redmi 22101317C / API34 上独立 Android/arm64 Go 测试的结果，以 App UID 运行；不是容器启动或整个 APK 的性能。测试使用同源 embed 后端，不代表 APK assets API 测量。

GOMAXPROCS=8，每个基准约一秒、五组取中位数，未锁频。没有同条件的原生文件系统对照，因此只报告绝对成本。输入身份见[复现附录](../../development/measurements.json)。

| 操作 | 当前成本 | 范围 |
|---|---:|---|
| 已有目录 Open + Close | 3.730 ms | 含共享 schema 与恢复入口，每组首轮仍含建库 |
| Link + Unlink 一对 | 2.819 ms | 已转换对象增加、删除一个模拟名字；不是首次转换 |
| stat | 35.9 µs | 原 FD 的实时属性查询 |
| Lookup | 51.6 µs | 固定名字和原 inode FD，不含随后独立的 stat |
| 已打开 FD 的 4 KiB read | 625 ns | 数据路径，无日志或 SQL |
| 4 KiB write + KillPriv | 16.1 µs | 共享 capability 为空时的查询及写入，没有 capability 写事务 |
| 第二 SQLite 连接 UPDATE | 61.8 µs | 无名字竞争 |
| Link/Unlink 并发时，第二连接 UPDATE | 135.9 µs | 包含执行与写锁竞争，不是纯等待或尾延迟 |

Link/Unlink 约 355 对/秒，名称和属性操作有协调与事务成本。普通文件名测量不覆盖带 ` (deleted)` 后缀的目录定位，该边界由专项功能测试验证。

## 写事务与数据路径

| 操作 | 典型写事务数 |
|---|---:|
| 新生 inode / 完整内容替换 | 3:意图、属性与提交决定、发布后的日志清理 |
| 首次 l2s 转换 / 增加模拟名字 | 2:意图、计数与日志清理 |
| 删除非最后模拟名字 | 2 |
| 删除或覆盖最后模拟名字 | 3:意图、计数与提交决定、承载对象收尾后的日志清理 |
| 虚拟 owner 与必要 capability 清除 | 同一事务 1 次 |
| 普通原生 unlink / 无模拟覆盖的 rename | 不新增写事务;若需临时 DAC 则另计 |
| 一次临时 DAC 增补与恢复 | 2 |

干净的名称/属性访问按索引查询是否有未完成操作,不写恢复日志。纯 Lookup 在父目录保护下只做一次这类检查;返回属性和打开数据 FD 时再按该 inode 自身协调。SQL 语句可以复用执行计划,不缓存属性值或属性缺失。

已打开 FD 的 read/mmap 不增加 SQL 或桶锁。write 保留原有的共享 capability 检查,清除移到数据修改前;没有 capability 时没有写事务。普通数据写入不承诺整个请求原子完成,也没有逐操作掉电落盘保证,见[恢复边界](recovery.md)。

## FD 与语义验证

- 初始化打开 1 个名称屏障 FD,桶 FD 初始为 0 并按需增加,每实例最多 257 个协调目录 FD。Root 导入一个已删除文件的 FD 只打开其自身桶，不打开其他桶。
- Close 等活跃锁租约结束后关闭目录 FD；目录即使为空也保留原 inode，后续 Open 复用它。
- API26/API36 与真机 App UID 已验证目录 flags、多进程 SH/EX、首末读者、退出/SIGKILL 释放、排序/碰撞、公开 Link 竞争、受限父目录、覆盖/交换、FD/mmap 及 SQL 故障收尾。
- App UID 验证真实 hardlink 拒绝后的 l2s。允许原生 hardlink 的 API26 `su` 诊断域另验证真实/模拟链接混用；诊断只操作测试临时目录，产品权限保持普通 App UID。
