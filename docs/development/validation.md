# 验收

[文档目录](../README.md) · [上游测试接入](upstream-tests.md) · [DBT 性能](../dbt/performance.md)

一组改动完成后，用同一份安装产物验证 ARM64 gVisor baseline、相关定点功能和分层性能。涉及 x64 且已获得授权时，另验证 Box64 官方测试集；普通 ARM64 优化不自动排入 x64 测试。开发过程中使用编译、单元测试和定点测试。

## ARM64 baseline

| 项目 | 要求 |
|---|---|
| 输入 | 固定 release 的原版 arm64 ELF(当前 256 个目标),不修改 ELF、子项或循环次数 |
| 设备 | API 36、4 KiB 页;arm64/API 26 另做兼容验证 |
| 参数 | Jobs2；超时、分片与隔离按固定上游 release 声明，覆盖全部子项与分片；[时限规则](upstream-tests.md#超时口径) |
| 结果 | 与上一次冻结的通过集合逐项比较,零回退;历史下限为 229 项通过。`tests/upstream/compare.py` 按 `tests/upstream/reference/pass-sets.json` 自动检查 |
| 绑定 | `freeze.json` 记录 APK、测试 APK、runsc、ELF 指纹、dexopt 状态与设备环境 |

## 已完成的验证

**当前最终debug APK已满足完整ARM64 baseline的既定验收要求。** 当前结果与历史参考分别冻结在[复现附录](measurements.json)；四个已知失败保留原判定，没有转为通过。

指令、现场与缓存项对应最新源码。Worker复用、组件压力、原版wait和API26兼容记录是另行绑定产物的机制参考，不能借此视为最新APK的完整回归。

| 验证 | 范围与结果 |
|---|---|
| 最新完整baseline | 256目标中252通过；正式上游247/251、补充5/5；462片、14,044活动子项均有终态，零超时；历史231、240、250、252项通过集合全部零回退 |
| stub 复用与生命周期 | 真机、API26、API36各5项，合计15项通过；六个空闲实例保留，三轮复用全部原Worker ID/Binder |
| 组件压力 | 测试专用数据库占满512个组件预留，不启动512个进程；回收六个真实idle后可创建另一容器，原active继续运行和暂停/恢复 |
| 清理与错误 | 容器删除后原Binder全部死亡，无容器/Worker残留；失败exec重试、停止idle后替换、失败init回收通过 |
| 原版wait的机制参考 | 真机64/64，原分片和时限；完整身份在复现附录，不转记最新APK性能 |
| 最新APK原版sigstop | API36完整5/5；五项共用原上游300秒预算，实际284.917秒，保留100线程×10fork与信号/wait检查 |
| 最新Rust与原生现场 | 宿主96项、Android145项通过（另1个既有helper按设计忽略）；真机A78/A55的debug/release各198项，API36 debug237项差分通过；不可用能力另列 |
| 最新缓存互操作 | 真实Engine跨实例导入、多进程8并发发布及写入三阶段SIGKILL验证通过 |
| 最新Box64官方集 | 原34项双边完整配对及重点六项各五对，共128次原退出码与逐字节参考通过 |
| API26兼容覆盖 | 冻结参考的debug/release各184项通过；最新源码未重新执行，不计为最新版本的兼容回归完成 |

差分核对正常及故障路径的GPR、Q、NZCV、SP、PC、TLS与FP现场。数据映射机制参考在无关guest循环持续执行时完成64次map、128次权限变更、64次unmap，DBT暂停为0；影响源码可写别名时仍暂停。API26使用信号发布回退；设备未提供的能力逐项列为不可用，不计为通过。最新指令与缓存探针对应当前APK的Engine源码，各专项完整身份见复现附录。

### sigstop的原生能力与执行成本

原版第四项包含100线程×10fork，同一ELF在同App UID下直接原生运行，可在数秒内完成。原生能力与产品路径的独立诊断见[gVisor同机对照](gvisor-native-dbt.md)，不能把产品耗时解释成设备本身无法完成该工作量。最新APK的API36结果只用于正确性与原300秒预算核对，距离截止约15秒，不能称性能问题已消除。

原生通过glibc loader执行原ELF，run-as与实际Worker的SELinux域、进程树及调度条件仍不同；两个exec子项不能用这种方式等价执行。第四项对照不能声称原生完整五项通过，也不能把整栈差额全部归入纯ISA翻译。

数据映射只在确认原范围及全部backing别名没有已发布源码使用者时省去DBT暂停，仍执行真实宿主操作、权限及错误处理；影响源码的变化保留原维护路径，见[源码一致性](../dbt/consistency.md#数据映射变更)。空闲stub复用减少进程再次出生，不省略映射清理、上下文恢复、Sentry处理和执行通信。

### 已知限制

TTY的Termios2宿主权限错误、未开启的io_uring与nftables，以及48TiB的MapFixed64超出当前窗口，仍保留原能力边界。当前完整运行的四个非零目标为host_pty、iouring、mmap、socket_netlink_netfilter，共279条失败；全部子项终态和原始退出均绑定当前安装产物。历史参考另行保留。

运行器核对分片配置、实际截止时间、原子项索引、单Kernel或逐body独立Kernel、完整覆盖和原始退出码。修改预算字段不能使旧统一600秒记录通过验收。运行方法见[上游测试接入](upstream-tests.md)和`tests/upstream/README.md`。

### 独立复核暴露的波动

另一个历史产物的独立完整复核曾出现第二次 connect 返回 `ECONNREFUSED`，不是本轮总预算超时的同一个问题。当前完整覆盖没有复现该断言，但没有定位其根因，不能宣称已经修复该历史波动。输入身份见复现附录；诊断边界见[TCP端点复用](tcp-reuse.md)。需要修改产品逻辑时另行 review。

## x64 验收

x64 验收使用与当前成品对应的 **Box64 官方测试集**，经现有 binfmt、APK assets API、Sentry 与 a64shim 执行。测试输入、参数、所需库、环境变量及参考输出以固定上游提交为准；退出成功且 stdout 按上游规则匹配参考输出才通过。具体范围与当前状态见[Box64 测试](x64-validation.md)。

**gVisor 的 256 项不作为 x64 验收标准，不纳入默认验收或自动队列。** 保留 `TEST_ARCH=x86_64` 的主动诊断能力，已有结果仅作诊断资料；不要求继续复验这些失败或达到 ARM64 的通过率、通过集合及 229 项下限。每份新产物仍须满足 ARM64 零回退约束。诊断入口见[x86_64](upstream-tests.md#x86_64-诊断)。

本系统造成的 Box64 测试差异必须修复；Box64 自身的缺口只记录，不维护补丁或 fork。归因需要源码、实际执行证据及必要的同版本 ARM64 Linux 对照；不能仅凭失败名称归咎于上游，也不能把未定位问题记成已解决。原生 DBT 探针和性能报告独立记录，不折算为 Box64 测试通过。

## 定点验证清单

改动涉及哪个领域,就覆盖对应的检查:

| 领域 | 必须覆盖 |
|---|---|
| Worker / KSP | 512 组件池、ID/Launch/Manager/Service 的完整链路;所有角色使用普通应用 UID;merged manifest 没有 isolated 字段;不同角色争抢同一槽位时原子互斥 |
| 角色 | 一个进程一个固定角色;重复绑定返回原引用;不同 launch 被拒绝;Supervisor 不加载 Go/Rust;新角色只加 Role 与 Factory 即可被发现、启动、停止、恢复 |
| 生命周期 | 并发启动、初始化失败、取消、晚到回调与超时;Binder 确认死亡后才释放组件;Supervisor 更替后的认养;失去 sentry 时级联回收；停止期间保持重要绑定，原 Binder 死亡后解绑，无 AMS 替代进程 |
| 空闲 stub | 只在本 sentry 复用,不设额外空闲数量上限;超过四个实例的并发峰值仍全部保留并按原 Worker ID/Binder 复用;借出与归还不写 Room、不调 Binder |
| Mac runsc / Provider | API26/API36 shell 冷启动、共享绑定、gRPC 协商 FGS、死绑定重绑、迟到回调、初始化失败；正常启动一次 content attach、业务 Start 首次发送前后断线边界，接入后只用 gRPC；非法引导/Start、token、专用 reverse 回收、并发 CLI；空参数/EOF、二进制 stdio、背压、退出排空、断连取消 |
| 原生参数 | 集合与引导消息使用同源 Protobuf;FD 缺项、重复或部分交接失败时全部回收 |
| 协程 / Room | `lifecycleScope` 为根;WorkerManager 共用父 Job;锁内没有 Binder、I/O 或等待 |
| memfd | 跨 Worker 共享映射的写回、扩缩、futex、fork 与回收;创建失败直接报错 |
| 执行端信号 | API26/API36 的 Binder FD 交接;目标线程自绑定、进程强杀绑定;写满合并后恢复、并发关闭、PID/TID 复用、绑定线程退出后强杀;见[信号端点契约](../ipc/executor-signals.md) |
| executor 最终退役 | 先撤销原实例的终止端点，再等原 Binder 死亡，最后回收共享分配；真实重要绑定、关闭/压力、失败引导、空闲复用及管理停止回归见[退役契约](../workers/executor-pool.md#最终退役)，产物与结果见[复现附录](measurements.json) |
| seccomp | 选定策略安装成功后才发布 TID;复用不叠加;ART/Binder 与辅助线程不安装;实际规则与拒绝行为记录在报告里 |
| DBT 缓存 | 跨进程/容器兼容复用、不同源码/编译条件不误命中、装载地址重定位；SQLite 事务在 started/written/committed 阶段 SIGKILL 后只见完整包；坏 BLOB 与 SQLITE_FULL 回滚、共享字节/包数配额、索引淘汰、空闲页复用；长读者使 WAL 停止增长，释放后恢复；解码前结束读事务，code_cache 清理不影响 databases/cache.db |
| 映射 FD | 同数字 RO→RW、同 inode 不同权限、DBT 别名、失败的 mmap、`MAP_FIXED` 与部分 unmap、闲置淘汰后重新交付 |
| DBT / systrap | 完整 GPR/Q/NZCV/FPCR/TLS 与故障 PC;ART/Go/信号共存;独占语义、W^X、I-cache、自修改代码、迁移、中断与回收;共享 ABI 与映射顺序保持上游 |
| 宿主兼容 | statx/membarrier/零 flags I/O 回退在 API 26 与 36 的实际路径;TTY 保留真实错误 |
| 宿主文件系统 | [完整文件后端验收](#宿主文件系统验收)：directfs/保留后端、共享属性、真实权限、固定桶与 inode/FD 生命周期 |
| 资源 | APK assets API 与同源 embed 分别验证;assets 原树只读挂在 `/sys/kernel/x64loader`,没有宿主副本 |

独立的原生测试不能代替真实的 AMS/OCI 链路。

## 宿主文件系统验收

| 领域 | 必须覆盖 |
|---|---|
| 桶与 FD | 编号 001～256、独立进程哈希一致、同桶碰撞与同桶去重；每实例 256 个按需桶 FD 加 1 个名称屏障 FD，Close 释放 |
| 内核/本地锁 | API26/API36 目录指定 flags；真实多进程 SH/EX、第一读者退出仍持锁、最后读者及 SIGKILL 释放；同一 FD 本地读者不提前解锁 |
| 加锁顺序 | 多父目录、多 inode、编号逆序的调用均按排序取得；发现新身份不持锁补拿，变化时释放重查 |
| 首次转换 | 与普通 unlink/rename、另一次 link、临时权限调整竞争；不存在计数行也协调 |
| 共享身份 | 不同容器、不同挂载路径、hardlink/bind/固定 FD 指向同 inode 时同桶同对象；没有根归属 |
| 原语义 | 原生/模拟链接混用、rename 覆盖与 exchange、最后模拟名字删除、原 FD/mmap 及真实硬链接继续生存 |
| 局部失败 | 创建/移动/计数失败、权限恢复失败、DB busy、收尾失败；只撤回本次步骤，不误删其他对象 |
| 操作恢复 | 出生、rename 覆盖、l2s 和临时 DAC 在宿主变更及 SQL 提交点被 SIGKILL；重复恢复、父目录移动、无名字 FD、正常错误与不误删其他对象 |
| 新建与属性 | 新 inode 交付前完成稀疏所有权和旧 ID 清理；确认新建才重置，既有/已删除 FD 导入不重置 |
| 原功能 | 原 FD 所有权、readonly、真实宿主错误、私有目录保护、所有权/xattr/capability、普通数据路径 |
| 性能 | 真机记录名字吞吐、锁等待、初始化时间、FD 数及采样条件；256 是指定固定值，不预先宣称最优 |

普通数据 read/write/mmap 不新增桶锁或元数据查询，既有必要的 capability 清除保留。还要覆盖真实宿主 bind 与 App 域夹具。

## 性能

- 遵守[分层性能研究](performance.md)：DBT 用无 guest syscall 的产品 Engine 对照；系统调用另做 stress；完整 APK/混合负载最后验证整体收益与回退，不单独决定翻译优化的取舍。
- 原生与翻译执行使用同源机器码、同一输入、同一设备和匹配构建条件；冷翻译、预热稳态、入场/退场成本分别报告。
- 报告首次 Worker 出生、空闲 stub 命中、退出回收各自的耗时,以及线程数、PSS 与 FD。
- seccomp 的成本用开/关对照测量,覆盖热计算、futex、迁移与冷翻译;零 syscall 的热循环不能证明过滤成本为零。
- 注明 APK 是 debug 还是 release:debuggable 应用的 Worker 出生约慢一倍。
- 模拟器结果不代表真机 cycles。

## 限制

不做 72 小时稳定性验证。未支持的页大小和 TTY 降级不在验收范围内,遇到时如实报告。x64 单独建立验收集合，不转记 ARM64 成绩。

宿主属性定点测试显式配置操作所需的 guest capabilities；UID 0 不等于已经拥有 CAP_CHOWN。测试夹具授予必要能力，不借验证修改产品默认权限。

FileBackend 原生 socket 测试在 App UID 的 run-as 调试环境及 App 数据目录执行；shell_data_file 的 SELinux 策略可能拒绝创建 sock_file，不能据此判断产品能力。原生调试域验证不替代真实 Worker/App 域测试；宿主 UDS 还须经原版 ELF 与 App 夹具验证。
