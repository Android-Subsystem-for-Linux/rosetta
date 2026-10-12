# 宿主文件系统 · 实施与验收

[目标架构](architecture.md) · [后端接缝](backend.md) · [l2s 布局](../hardlinks/architecture.md) · [锁规则](../hardlinks/locking.md)

**HostFS 在 App 范围使用固定 256 桶和 file_links 单表计数。只改同源文件后端、共享 schema、必要测试和相关文档；既有 gVisor 接缝保持原样。**

## 修改范围

| 文件 / 模块 | 职责 |
|---|---|
| `core/pkg/hostfs/filesystem.go` | 固定桶、目录 FD、共享读者与锁租约、排序去重、名称复核；保留 Root(fd, readonly)、dataDir 规范化及私有目录保护 |
| `core/pkg/hostfs/file.go` | 删除文件的根归属；使用真实 inode/父目录参与协调；首次转换、计数、rename/unlink 与局部收尾保持原 inode |
| `core/pkg/hostfs/store.go` | file_links 的四字段读写；短事务出生初始化和必要计数，不保存根或桶字段 |
| `core/assets/files/schema/shared.sql` | file_links 的唯一 SQL 定义；object_id 唯一、dev/ino 联合唯一、正计数约束 |
| HostFS Go 测试及 `SharedSchemaTest.kt` | 同源 schema、固定桶、真实并发与原 FD 生命周期；只改必要测试，不改 Worker 框架 |
| 相关 docs | 布局、锁顺序、字段、失败边界及统一验收 |

Room 与 Go 执行同一 schema，不另建 Room 实体、表定义、DB 或逐路径账本。不修改 gVisor、LISAFS/systrap 协议、Worker 框架、构建链、KSP 或依赖。

## 彻底清理

| 对象 | 处理 |
|---|---|
| 计数表的根归属列及 Go linkCount.root | 删除，不保留别名或兼容入口 |
| 仅承担锁域/归属的 root 类型、Filesystem.roots、rootFor、File.root | 删除，换成固定 256 桶；不保留空根注册表 |
| newFile 的根归属参数与所有传递点 | 删除；File 保留原 FD、id、只读和对象类型等实际职责 |
| 按路径前缀找所属根、从 DB 恢复根归属 | 删除；私有目录保护和首次移动所需的名字解析继续保留 |
| 按根承载目录、锁文件与 lockRoots | 删除；桶目录直接 flock，不另建锁文件 |
| 旧表、旧根目录与历史数据 | 不迁移、不清理、不双写，新部署卸载重装 |

真正的挂载根、Root(fd, readonly)、根 FD 捐赠与引用生命周期继续存在；它们不再是 l2s 的分区或锁域。

## 实施顺序

1. 验证 API26/API36 的目录 FD flock、独立打开的跨进程锁与退出释放；同源 SQL 只更改指定计数表。
2. 实现固定桶和正确的本地共享读者生命周期、按需 FD、Close 等待锁租约；无文件操作或 flock 等待持有实例管理 Mutex。
3. 改名称、FD 导入、属性和 DAC 的锁集合；排序去重、锁内重查，补齐首次转换与尚未转换文件的竞争。
4. 删除根归属代码和旧接口；完成普通错误的局部补偿，核对不误删其他对象。
5. 定点验证与真机性能记录完成后，和主会话已批准的 DBT 控制流优化一起冻结新产物，再统一复验失败项、运行完整 baseline；不提前启动。

## 验证

| 领域 | 必须覆盖 |
|---|---|
| 桶与 FD | 编号 001～256、独立进程哈希一致、同桶碰撞与同桶去重；同实例最多 256 目录 FD，按需打开、Close 释放 |
| 内核/本地锁 | API26/API36 目录指定 flags；真实多进程 SH/EX、第一读者退出仍持锁、最后读者及 SIGKILL 释放；同一 FD 本地读者不提前解锁 |
| 加锁顺序 | 多父目录、多 inode、编号逆序的调用均按排序取得；发现新身份不持锁补拿，变化时释放重查 |
| 首次转换 | 与普通 unlink/rename、另一次 link、临时权限调整竞争；不存在计数行也协调 |
| 共享身份 | 不同容器、不同挂载路径、hardlink/bind/固定 FD 指向同 inode 时同桶同对象；没有根归属 |
| 原语义 | 原生/模拟链接混用、rename 覆盖与 exchange、最后模拟名字删除、原 FD/mmap 及真实硬链接继续生存 |
| 局部失败 | 创建/移动/计数失败、权限恢复失败、DB busy、收尾失败；只撤回本次步骤，不误删其他对象 |
| 新建与属性 | 新 inode 交付前完成稀疏所有权和旧 ID 清理；确认新建才重置，既有/已删除 FD 导入不重置 |
| 原功能 | 原 FD 所有权、readonly、真实宿主错误、私有目录保护、所有权/xattr/capability、普通数据路径 |
| 性能 | 真机记录名字吞吐、锁等待、初始化时间、FD 数及采样条件；256 是指定固定值，不预先宣称最优 |

完整验收保持原 ELF、256 目标、Jobs2、每目标 600 秒、完整子项与零回退；只绑定同一冻结 APK 与输入。API26 做对应兼容定点，模拟器仅证明正确性。数据 read/write/mmap 不新增桶锁或 DB 查询，既有必要 KillPriv 保留。

assets-only、真实宿主错误、无 COW 的边界继续保持。48TiB MapFixed64、实验 io_uring/nftables、TTY 降级及 72 小时稳定性验证不在范围内。没有新恢复系统、后台清理或旧目录清理。
