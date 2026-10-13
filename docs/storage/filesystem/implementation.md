# FileBackend 的实现与验收

[文件系统架构](architecture.md) · [后端接缝](backend.md) · [操作恢复](recovery.md)

FileBackend 是 `core/pkg/filebackend` 的同源 Go 后端。directfs 在 Sentry 中调用它,保留的 LISAFS 路径在 Gofer 中调用它。两侧共用 inode 身份、属性存储、锁和恢复协议。

## 模块职责

| 模块 | 职责 |
|---|---|
| `filesystem.go` | 256 桶、名称屏障、锁租约、名称复核、受影响访问前恢复、固定挂载源 FD |
| `file.go` | 真实文件操作、原 inode 引用、暂存出生及内容替换、l2s、DAC 与同步 |
| `operation.go` | 有界操作记录、提交决定、按身份恢复及可重复收尾 |
| `store.go` | 稀疏属性、计数、操作与参与者索引,短 SQL 事务 |
| `connection.go`、`control.go`、`open.go`、`socket.go` | 原 LISAFS 服务适配及 FD 所有权 |
| `core/assets/files/schema/shared.sql` | 全部文件后端表和索引的唯一 SQL 定义 |
| `core/bind/rootfs_android_arm64.go` | Gofer 内准备默认测试 rootfs 的同源入口 |
| gVisor `fsimpl/gofer` | 可选 FileBackend 接缝、修改前权限清除、同步与失败收尾 |

LISAFS 消息、编码、协商、原 VFS/auth 算法、systrap、Worker 框架、KSP、构建链和依赖架构保持既有契约。没有旧接口别名、表迁移、旧目录清理或新恢复服务。

## 验收契约

| 领域 | 检查 |
|---|---|
| 并发 | 多进程 SH/EX、桶碰撞、锁排序、Close 等待租约、目录改名前恢复 |
| 出生 | 文件／目录／symlink 的暂存、属性提交、发布各阶段被杀后保持完整 |
| 链接 | 首次转换、增名、删除、覆盖、最后承载对象回收;原 inode 与已有 FD 保持 |
| 重复恢复 | 恢复前／恢复后尚未删记录时再次 SIGKILL,不重复计数或误删 |
| DAC | 有名字、目录及无名字 FD 的临时权限恢复;不恢复已清除的特殊位 |
| 属性 | owner 与 capability 原子提交、单字段 chown、xattr flags 与共享可见性 |
| 交付 | 固定挂载源 FD、socket 生存期、失败回收、readonly 与真实 errno |
| 同步 | 原生错误和 DB 错误传播;fsync 包含虚拟属性,fdatasync 保持数据范围 |
| 性能 | 真机比较初始化、名称操作、Lookup/stat、数据路径和共享 DB 写入等待 |

模拟器证明对应 API/页大小的正确性,性能结论来自真机并注明 APK 类型或原生测试 ELF。完整验收使用同一冻结 APK 与输入:256 目标、Jobs2、每目标 600 秒,逐项零回退且至少 229 项通过。运行 baseline 或容器时不安装 APK。
