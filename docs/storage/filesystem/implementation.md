# 宿主文件系统 · 实施与清理

[目标架构](architecture.md) · [后端与接缝](backend.md) · [所有权](../metadata/overview.md) · [DAC](../metadata/dac.md)

**本页定义实施、删除与验收范围。文件属性按真实 inode 共享；不按容器隔离，不做数据迁移。**

## 范围

| 文件 / 模块 | 目标改动 |
|---|---|
| `core/pkg/hostfs`（新增） | 同源原生文件后端、稀疏所有权/已有 xattr、PRoot l2s、临时 DAC、原 FD 生命周期 |
| `core/pkg/roles/sentry`、`core/pkg/sentry/boot` | 挂载使用 directfs 和可选 HostFS 接缝；移除完整 GuestMetadata 注入 |
| `core/pkg/roles/gofer` | 捐赠原 Mount 消息支持的根 FD；保留原 RPC 的后端使用同源 HostFS |
| `core/bind/roles_android_arm64.go` | SentryBoot 的路径参数改为 dataDir；GoferBoot 接收 dataDir；直接类型化参数 |
| `workers` 的 SentryRole/GoferRole 与出生参数 | 各自从 Context 取得 dataDir；Gofer 不接收元数据分区身份；无新 Role/Factory/管理链 |
| `ISentry.aidl`、SentryBootstrap 与调用方 | 目录由 Role Context 提供，移除已无剩余职责的 dbFile 载体；initialize 仅接收原 host 接口，同步全部调用方 |
| `core/assets/files/schema/shared.sql` | 稀疏 file_ownership、file_xattrs 都按真实 dev/ino 共享且无外键依赖；一张共享 file_link_counts |
| `core/pkg/database`、RosettaDatabase 及 schema 测试 | 同源三表校验；删除所有权/xattr 的 container_id 及容器分区清理；不新增 Room 实体或删除流程 |
| gVisor `pkg/sentry/fsimpl/gofer` | 重做原元数据主题补丁，接入必要文件操作边界，保留原 VFS/auth 算法与 nil 默认路径 |
| Go/Android 定点测试、验收 docs | 文件语义、原 FD、真实 chmod、DAC、权限上限、原版 ELF 与性能对照 |

HostFS 仅为 Go 内部契约，不引入 Kotlin/Rust 镜像结构或新 protobuf schema。不修改 KSP、Gradle/CMake、依赖架构、Worker 管理框架、Rust DBT、systrap 或 LISAFS 协议。

## 删除与收窄

| 对象 | 目标处理 |
|---|---|
| `core/pkg/sentry/extensions/filemetadata` 的完整权限 Store | 拆出必要所有权和已有 xattr 到 HostFS；旧入口、完整 Metadata/Update 与调用方删除 |
| GuestMetadataView 的 Mode/ACL/CtimeNS/Revision | 删除；不留下旧接口、别名或兼容分支 |
| DB mode / access_acl / default_acl / metadata_ctime_ns / revision | 全部删除，mode 从真实文件读取 |
| 所有权/xattr 的容器分区及 unlink 立即删除 | 删除；原 inode 的 DB 属性跨容器、跨启停保留，确认新建时重置旧 ID |
| 虚拟 chmod / 固定 0600/0700 创建 | 删除，恢复实际 mode 与明确的临时 DAC 适配 |
| guest access/default ACL 持久化、mask/继承层 | 删除宿主文件的完整虚拟实现；保留 tmpfs 与通用 helper |
| `file_xattrs` 值与 API | 保留，不迁到宿主 user.*，不增加新 RPC 或扩大 LISAFS 长度 |
| l2s 持久布局 | 固定承载文件名、直接软链接及单表计数；不实现中间软链接或文件名计数字段 |
| l2s 逐名字记录、操作日志、恢复系统 | 不引入；每个承载对象只有一行计数 |
| App/Supervisor 的 l2s 管理、资源副本、COW | 不引入；不增加旧目录迁移或清理 |

## gVisor commit 主题

文件后端接缝维护为 `gofer: add an optional host filesystem backend` 单一主题。删除/收窄树内变更时重做该主题提交，不追加 revert、反向补丁或一串修补提交。

目标主题为可选文件后端接缝；实际补丁只保留原生文件边界、必要 guest xattr/capability 接入及其生成物。LISAFS、通用 VFS/auth、MM、systrap 不加入业务实现。现有另外六个主题与上游基线保持原样；不为凑固定数量合并独立主题，也不为每个撤销动作新增提交。

实施时先核对原主题逐文件 diff，重做后核对最终系列与默认路径，再由主仓提交更新子模块指针。提交按实际 topic 划分、英文描述；不自动推送或强推远端。

## 实施顺序

1. 固定 directfs 后端接缝的逐调用点清单，证明 Gofer-only 扩展无法拦截相应本地操作；按已确定接缝修改树内。
2. 实现 HostFS 的原生/所有权/xattr、原 FD 与单一 schema，再接入 directfs；不保留旧完整元数据层双写。
3. 接入同源 Gofer 保留路径，核对 socket/根 FD 及两端锁顺序；实现单表计数 l2s 和限定范围的临时 DAC。
4. 删除清单中的代码、字段和过时契约，做定点正确性与真机性能验证。
5. 冻结同一份新产物，复验失败项、运行 256 目标 baseline，逐项与既有集合比较。

## 验证

| 领域 | 必须覆盖 |
|---|---|
| directfs | 普通 App UID 的真实创建/打开/属性/目录/删除；根 FD、socket 保留路径；默认无后端路径与上游对照 |
| 所有权 / mode | 默认映射、非默认 owner、跨容器可见性、新建/SGID、真实 chmod 前后、真实错误；同 inode 多别名、稀疏行与 xattr 独立 |
| DAC | mode 000、无搜索位目录、文件/目录 FD、仅 App owner、只读、并发 chmod、恢复失败与原已打开 FD；O_TRUNC/写入后不恢复已清除的 SUID/SGID |
| ACL / xattr | 宿主文件明确的 ACL 收窄；真实 chmod 与宿主 ACL 联动；tmpfs 原 ACL；现有 xattr namespace/size/flags/capability 与 64KiB 本地后端 |
| l2s | 原 inode、固定文件名、DB 单表计数与原生/模拟链接混用、DB busy/错误的局部收尾；getdents/O_NOFOLLOW/proc 路径、rename flags、共享 rootfs、原 FD/mmap、stream/seqpacket 全生命周期 |
| 共享属性 | 两个独立后端与真实容器交错操作；全部容器删除后文件属性仍有效；另一容器持有已删除 FD；新建 inode 清旧记录；capability 后置设置与旧写 FD |
| 数据路径 | 原 DataFD/MapFile、RO→RW、mmap/unmap、普通 read/write；读取/映射无属性查询；必要权限清除读取共享存储，不改执行端协议 |
| 性能 | 同一真机注明 debug/release，比较元数据、目录与数据操作的耗时、RPC/SQL/FD 数；不把上游 directfs 收益转记给 Android |

定点加入真正宿主 bind 的测试目录；不能仅用 `/tmp` tmpfs 的通过替代宿主文件验证。保持原版 ELF、完整子项、Jobs2、600 秒和零回退标准，不为新方案减少测试覆盖。

assets-only、真实宿主错误、无 COW 的边界继续验证。48TiB MapFixed64、实验 io_uring/nftables、TTY 降级及 72 小时稳定性验证不在本轮范围。
