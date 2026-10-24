# 历史 FileBackend 原语成本（appfs 迁移前）

[文档目录](../README.md) · [宿主文件系统](../storage/filesystem/architecture.md) · [写事务与 FD 成本](../storage/hardlinks/architecture.md#成本)

**本页保留 appfs 迁移前 directfs/FileBackend/Gofer 架构的历史绝对成本，不是当前 appfs 或同条件对照成绩。**

条件：[测量设备](../development/performance.md#条件)；源码提交 1a004e8；独立 Android/arm64 Go 测试 ELF，以 App UID 运行，使用同源 embed 资源后端；GOMAXPROCS=8，每个基准约一秒、五组取中位数。不是容器或 APK 成绩；没有同条件原生文件系统对照，只报告绝对成本。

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

Link/Unlink 约 355 对/秒。普通文件名测量不覆盖带 ` (deleted)` 后缀的目录定位，该边界由专项功能测试验证。
