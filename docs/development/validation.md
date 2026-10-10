# 产品验证与 baseline 验收

[文档目录](../README.md)

**review前仅修订文档。开发期间允许编译和定点验证；整个目标完成后冻结实际安装产物，统一差分、性能和完整baseline。**

```mermaid
flowchart LR
    Review["用户review"] --> Point["编译 / 定点"]
    Point --> Product["真实普通Worker / OCI"]
    Product --> Diff["arm64完整现场差分"]
    Diff --> Perf["过滤 / 生命周期 / 缓存 / 最慢case"]
    Perf --> Freeze["卸载重装 / 冻结同一产物"]
    Freeze --> Baseline["失败项 + 完整255"]
```

| 领域 | 必须覆盖 |
|---|---|
| Worker / KSP | 单一512组件池、ID/Launch/Manager/Service/DAO；所有角色普通应用UID；merged manifest无isolated相关字段；不同角色争抢同槽原子互斥 |
| 角色与装载 | 一进程固定角色；重复绑定原引用；不同launch拒绝；Supervisor不装Go/Rust；executor只装自身native运行依赖；没有probe角色/服务 |
| 新角色抽象 | 只增加Role及AutoService标注的Factory即可发现/启动/停止/恢复；真实Role使用Context，自己的参数/业务适配；无中央枚举/when/联合类型或Room要求；release SPI/混淆与Factory枚举不创建Role、不装native及业务DB可选验证 |
| AIDL / 身份 | IWorker共同连接/自终止，角色业务专属接口；无自注册、万能命令或管理Binder注入executor；旧身份回调不能操作新实例 |
| runsc gRPC | token 通过后才占会话/交付 argv；全部现有命令、空参数、空输入 EOF、二进制 stdio/大输出背压、排空后 Exit、错误与断连取消；guest 不读取大输入时断连仍能回收；Service 取消结束会话子任务 |
| 原生参数边界 | Boot 直接字符串、State 固定快照；Exec argv / 挂载 / ExecutorUsage 同源 PB 批量交付，FFI 调用数不随元素增加；ExecutorBootstrap/ExecutorReady 同源 Go/JVM/Rust 生成，无镜像字段；顺序/数量/无效消息、FD 0/重复/缺项/部分交接失败回收；OCI 与 DB JSON 保留 |
| 协程 / Room | ComponentService.lifecycleScope 为根；WorkerManager 共用父 Job，关闭不取消兄弟任务；销毁取消后代与未完成连接，必要清理完成；runBlocking仅外层且保留父 Job；挂起DAO/事务/Mutex，无锁内Binder/I/O/等待；公共出生快照/容器关系短事务，API26系统SQLite，Room/Go并发锁忙 |
| 生命周期 | 并发启动、初始化失败、取消、晚到绑定/回调、超时；先释放AUTO_CREATE保活避免死亡后重建旧身份，原Binder死亡才释放组件；Supervisor更替认养、失去sentry级联回收、BOOT_COUNT设备重启 |
| 关系与stub | sentry/gofer一对一，executor集合；原available池idle上限4；角色/归属/过滤/连接固定；借出归还零Binder/Room；池压力只退役idle |
| 直接memfd | API26/36普通Worker之间Binder/SCM_RIGHTS共享映射写回、扩缩、futex、guest/tmpfs/地址空间fork与回收；创建失败无普通文件降级 |
| 清理 | 无System/Sandbox、probe、HostPlatform/MemoryBackend、命名内存文件/锁/扫描、ashmem容量分支和对应生成物；不误删上游pgalloc或独立Android兼容 |
| seccomp安装 | 选定策略安装成功或明确不启用后才返回TID；新线程/复用按同一策略，复用不叠加；ART/Binder、D-Bus/cache/a64-syscall无新增过滤；安装错误不隐瞒 |
| seccomp规则 | 最终实际规则及对应真实拒绝行为；初始exec/clone/ptrace/跨PID控制拒绝，同PID源码回退保留；正常信号/退出与guest syscall可用；性能裁剪明确列出，不声称完整沙箱 |
| 缓存FD | sealed memfd阻止写入/扩缩、零长度；pending/disk Load返回原内容FD与逻辑长度；短读/范围/取消/迟到/断线；64轮FD不增长 |
| 缓存同步 | 独立Feed/Ledger、同修订共享全量快照、每连接稀疏变化；Ledger/CachesUpdated、重复/失步/晚到确认，访问零RPC；Tgkill/FilesUpdated不等缓存锁 |
| 映射FD关联 | FileKey与实际dup后访问模式；同数字RO→RW/跨对象复用、同inode不同权限、DBT别名、失败mmap/MAP_FIXED/部分unmap；活跃超过64不淘汰；闲置索引有界、同步回调不误退役借出的资源，淘汰后重新交付，Release/断连回收；不新增gVisor接口 |
| FD所有权 | 缓存payload引用/LoadResult与映射临时dup/OwnedFd/Arc各自持有；发送期间落盘/关闭、部分失败/取消、重复批次FD释放；缓存客户端无fstat/无预打开全部内容；闲置数量不等于字节预算 |
| 缓存存储 | 原子发布/LRU/预算/锁忙/背压；容器业务分区、同容器重启命中、删除同名重建为空；不把同UID分区宣称为内核隔离 |
| DBT / systrap | 完整GPR/Q/NZCV/TLS/故障PC，ART/Go/信号共存，PIC/重定位/独占/W^X/I-cache/SMC/迁移/中断/回收；原共享ABI和映射顺序 |
| 宿主适配 | statx/membarrier/零flags I/O独立兼容保留，API26/36实际产品路径；TTY真实错误、48TiB限制和关闭的实验功能按裁定 |
| 文件元数据 | Sentry树外DB扩展、nil上游逻辑、错误不写宿主；UID/GID/mode/ACL/xattr、capability、hardlink/删除/覆盖/打开FD，Samba/fakeroot等级生命周期 |
| 文件内容 | rootfs原Gofer、无根overlay/COW或权限失败副本；实际宿主拒绝保留；普通I/O无新增SQL/RPC，tmpfs不入DB |
| 资源 | APK assets API与standalone同源embed分别验证；Resources隐藏后端，XML单一源；assets原树只读挂/sys/kernel/x64loader，无宿主副本，随Kernel回收 |
| Box64缓存路径 | /var/cache/x64loader普通rootfs，无专用tmpfs/自动mkdir/权限绕行；本项供给验证不授权新增x64工作量 |

独立原生测试不能代替真实AMS/OCI链路；Miri只用于适用纯Rust边界。全部gVisor接入与所选上游逐项diff，LISAFS协议diff为空，systrap必要AMS接缝与新增执行线程过滤分别解释。

## 性能

```mermaid
flowchart TB
    Same["同设备 / 同ELF / 同输入"] --> Native["native"]
    Same --> DBT["DBT / cache off-on"]
    DBT --> Filter["seccomp off-on诊断A/B"]
    Native --> Six["计算 / 规整访存 / 指针追逐<br/>动态分支 / 冷译装载 / syscall"]
    Filter --> Six
    Six --> Report["各阶段耗时 / PSS / FD / 最慢case"]
```

过滤A/B覆盖热计算、futex/迁移、冷译、代码发布和源码故障回退；若产生可重复性能回退，缩短BPF、裁剪规则，必要时取消新增过滤。最终产物与报告明确实际策略，不要求为安全牺牲性能。另测首次Worker出生、同sentry池命中、unmap/失效、退出回收、启动就绪和缓存并发。不得用零syscall热循环成绩证明整个过滤成本为零。

比较native/Stalker/MAMBO时工作量一致；Box64 x64工作量另获授权。报告线程、RSS/PSS、FD和内存最终引用释放，不再测产品内存降级磁盘块；仅重启Supervisor不保证回收存活Worker内存。近原生目标见[性能契约](../dbt/optimization.md)。

## 完整 baseline

上游运行前提、真实 PTY/外部 IPC、子项隔离和分片按[测试接入契约](upstream-tests.md)执行；root/cgroup/NIC 的产品装配见[内核能力](../runtime/kernel-capabilities.md)。单目标 600 秒覆盖全部子项/分片，最多两个活跃测试 Kernel；不将每个隔离子项分别扩成 600 秒。

```mermaid
flowchart LR
    Frozen["同一份最终策略arm64安装产物"] --> All["255唯一case<br/>固定600s / Jobs2"]
    All --> Count["至少229 PASS"]
    All --> Zero["历史原231通过项<br/>与上一冻结通过集合逐项零回退"]
    Count --> Results["失败集合 / 最慢case / 性能归因"]
    Zero --> Results
```

绑定APK/库/ELF指纹、系统与页大小、原始OCI输入、逐子项输出和超时参数。上一已冻结通过集合的提升也不能遗失；本轮中间构建不冒充有完整baseline成绩。

新架构完整卸载重装，空库创建，排除自动备份恢复旧数据；无接口/格式编号、数据迁移或旧目录启动清理。重构完成后先重跑失败项，再统一全255，不扩大超时或跳子项掩盖回退。

arm64/API26与API36/4KiB验收；未支持页大小明确报告。不做72小时验证；真机仅在获得相应设备授权后使用，模拟器不证明真机cycles；无未授权x64或第三方推送。

## 文件元数据专项验证

| 定点验证 | 必须覆盖 |
|---|---|
| 默认路径 | nil 扩展与原上游对比；无查询 DB、无新增 RPC、无属性转换；目录/文件/FD/失败结果保持 |
| 元数据 | 宿主真实属性前后不变；guest 初始域/子 namespace；chmod/chown、ACL mask/继承、xattr size/flags、capability exec/清除 |
| 文件操作 | mode000 创建可取得原数据 FD；登记失败回滚；混合 SetStat 的部分成功；宿主拒绝、OCI readonly、非 owner 反例、无 COW |
| 生命周期 | hardlink/多挂载别名、rename 覆盖、最后 unlink/open FD、扩展按同一 container_id 重开/分区删除、Supervisor 认养；stopped 容器按[进程生命周期](../workers/lifecycle.md)处理；确认新建清旧、正常删除/覆盖/失败的记录处理；外部绕行限制不作为全识别验收项 |
| 性能与 DB | 冷导入、热权限、普通 I/O、创建/元数据更新的 SQL/RPC 计数和延迟；锁忙/空值/错误；Room 同库建表与分区清理 |

同时核对系统镜像、API、内核、逻辑 CPU 数、页大小和输入，历史通过集合的跨环境差异不直接归因为代码回退。测试环境前提不满足时，保留原始失败与原生对照证据，明确归因边界并提交验收裁定；不把失败改写为通过。

缓存/映射重构专项按[实施与验收](slow-cases.md)执行：定点通过后冻结同一新产物，先复验失败项，再执行完整255 baseline。架构review前不构建或跑测试，文档检查不代替产品验证。
