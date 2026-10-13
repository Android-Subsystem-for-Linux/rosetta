# 验收

[文档目录](../README.md) · [上游测试接入](upstream-tests.md) · [DBT 性能](../dbt/performance.md)

一组改动完成后,用同一份安装产物做三类验证:上游 syscall baseline、定点功能验证和性能对照。开发过程中只需要编译、单元测试和针对改动的定点测试。

## baseline

| 项目 | 要求 |
|---|---|
| 输入 | 固定 release 的原版 arm64 ELF(当前 256 个目标),不修改 ELF、子项或循环次数 |
| 设备 | API 36、4 KiB 页;arm64/API 26 另做兼容验证 |
| 参数 | Jobs2,每个目标 600 秒,覆盖全部子项与分片 |
| 结果 | 与上一次冻结的通过集合逐项比较,零回退;历史下限为 229 项通过。`tests/upstream/compare.py` 按 `tests/upstream/reference/pass-sets.json` 自动检查 |
| 绑定 | `freeze.json` 记录 APK、测试 APK、runsc、ELF 指纹、dexopt 状态与设备环境 |

当前冻结 debug APK `6ff643d34d0a7ab6398e9c9c117901c7e5a19dedc90ee165ea35d5257442552a`：API36、4 KiB，**252/256 通过，零超时，14044 个子项覆盖一致**。上一冻结 252 项及历史 231/240/250 集合均零回退，失败子项集合也相同。bind_external 的 8 项全部通过。

| 保留失败 | 完整覆盖 / 失败 | 原因 |
|---|---:|---|
| host_pty_test | 3 / 1 | Termios2 的真实宿主权限拒绝 |
| iouring_test | 26 / 26 | 实验功能保持关闭 |
| socket_netlink_netfilter_test | 251 / 251 | nftables 保持关闭，包含参数化子项 |
| mmap_test | 118 / 1 | 48 TiB MapFixed64 超出当前窗口 |


先复验失败目标,再跑完整 baseline。不能用加大超时、减少子项、跳过检查或另一轮的单跑成绩掩盖失败。运行方法与陷阱见 [上游测试接入](upstream-tests.md) 和 `tests/upstream/README.md`。

### x64 baseline

x86_64 经 Box64 进入同一产品链；当前仅有[真机初步实验](../dbt/x64-performance.md)，尚无完整 x64 成绩。正式输入与 ARM64 固定在同一上游 release，架构、ELF/库/aux 指纹、活动子项及冻结 APK 分开记录。目标数以该 release 的原版 x64 构建为准，不能把 ARM64 未编入的子项当作 x64 通过，也不套用 ARM64 的 252 项通过集合或 229 项下限。

JIT 适配完成后，先复验异常和原始失败，再按 Jobs2、每目标总计 600 秒执行完整 x64 集合；同一新 APK 仍须满足原 ARM64 零回退约束。具体接入见[x86_64 接入](upstream-tests.md#x86_64-接入)。

**x64 不要求达到 ARM64 的通过率；验收要求对同一份官方 Box64 透明。** 对每个失败分别记录本系统缺陷、已证实的 Box64 行为或尚未定位的问题。本系统造成的差异必须修复；Box64 自身的缺口只记录，不维护补丁或 fork。归因需要源码、实际执行证据及必要的同版本 ARM64 Linux 对照；不能仅凭失败名称归咎于上游，也不能把未定位问题记成已解决。

## 定点验证清单

改动涉及哪个领域,就覆盖对应的检查:

| 领域 | 必须覆盖 |
|---|---|
| Worker / KSP | 512 组件池、ID/Launch/Manager/Service 的完整链路;所有角色使用普通应用 UID;merged manifest 没有 isolated 字段;不同角色争抢同一槽位时原子互斥 |
| 角色 | 一个进程一个固定角色;重复绑定返回原引用;不同 launch 被拒绝;Supervisor 不加载 Go/Rust;新角色只加 Role 与 Factory 即可被发现、启动、停止、恢复 |
| 生命周期 | 并发启动、初始化失败、取消、晚到回调与超时;Binder 确认死亡后才释放组件;Supervisor 更替后的认养;失去 sentry 时级联回收 |
| 空闲 stub | 只在本 sentry 复用,最多 4 个;借出与归还不写 Room、不调 Binder |
| runsc gRPC | token 校验后才占会话;空参数、空输入 EOF、二进制 stdio 与大输出背压、退出排空、断连取消 |
| 原生参数 | 集合与引导消息使用同源 Protobuf;FD 缺项、重复或部分交接失败时全部回收 |
| 协程 / Room | `lifecycleScope` 为根;WorkerManager 共用父 Job;锁内没有 Binder、I/O 或等待 |
| memfd | 跨 Worker 共享映射的写回、扩缩、futex、fork 与回收;创建失败直接报错 |
| seccomp | 选定策略安装成功后才发布 TID;复用不叠加;ART/Binder 与辅助线程不安装;实际规则与拒绝行为记录在报告里 |
| DBT 缓存 | 跨进程/容器兼容复用、不同源码/编译条件不误命中、装载地址重定位；唯一临时文件与 rename、SIGKILL/短读/坏包/ENOSPC、读期间 unlink、code_cache 被清除；近似预算与残留整理；重复读写后 FD 数不增长 |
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
| 操作恢复 | 出生、替换、l2s 和临时 DAC 在宿主变更及 SQL 提交点被 SIGKILL；重复恢复、父目录移动、无名字 FD、正常错误与不误删其他对象 |
| 新建与属性 | 新 inode 交付前完成稀疏所有权和旧 ID 清理；确认新建才重置，既有/已删除 FD 导入不重置 |
| 原功能 | 原 FD 所有权、readonly、真实宿主错误、私有目录保护、所有权/xattr/capability、普通数据路径 |
| 性能 | 真机记录名字吞吐、锁等待、初始化时间、FD 数及采样条件；256 是指定固定值，不预先宣称最优 |

普通数据 read/write/mmap 不新增桶锁或元数据查询，既有必要的 capability 清除保留。还要覆盖真实宿主 bind 与 App 域夹具。

## 性能

- 原生与容器使用同一 ELF、同一输入、同一设备,分别比较计算、规整访存、指针追逐、动态分支、冷翻译、syscall 与 fork。
- 报告首次 Worker 出生、空闲 stub 命中、退出回收各自的耗时,以及线程数、PSS 与 FD。
- seccomp 的成本用开/关对照测量,覆盖热计算、futex、迁移与冷翻译;零 syscall 的热循环不能证明过滤成本为零。
- 注明 APK 是 debug 还是 release:debuggable 应用的 Worker 出生约慢一倍。
- 模拟器结果不代表真机 cycles。

## 限制

不做 72 小时稳定性验证。未支持的页大小和 TTY 降级不在验收范围内,遇到时如实报告。x64 单独建立验收集合，不转记 ARM64 成绩。

宿主属性定点测试显式配置操作所需的 guest capabilities；UID 0 不等于已经拥有 CAP_CHOWN。测试夹具授予必要能力，不借验证修改产品默认权限。

FileBackend 原生 socket 测试在 App UID 的 run-as 调试环境及 App 数据目录执行；shell_data_file 的 SELinux 策略可能拒绝创建 sock_file，不能据此判断产品能力。原生调试域验证不替代真实 Worker/App 域测试；宿主 UDS 还须经原版 ELF 与 App 夹具验证。
