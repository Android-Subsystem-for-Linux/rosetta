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

最近一次完整验收(API 36 模拟器,debug APK `8d85968764e2`,源码 `32434d8`):256 个目标通过 252 个,与上一冻结 252 项及历史 231/240/250 通过集合均零回退,零超时、零缺失或额外子项。剩余 4 项为 host_pty 的 Termios2 宿主权限拒绝、保持关闭的 io_uring/nftables,以及尚不支持的 48TiB MapFixed64；这些目标的失败子项集合与上一冻结结果相同。bind_external 的 8 个子项全部通过。

先复验失败目标,再跑完整 baseline。不能用加大超时、减少子项、跳过检查或另一轮的单跑成绩掩盖失败。运行方法与陷阱见 [上游测试接入](upstream-tests.md) 和 `tests/upstream/README.md`。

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
| 宿主文件系统 | [统一验收范围](../storage/filesystem/implementation.md#验收契约)：directfs/同源后端与原默认路径；稀疏所有权、真实 chmod、PRoot DAC、宿主 ACL 联动与 guest ACL 收窄；现有 xattr/capability；l2s 固定 256 桶、目录 flock、多进程共享读者/退出释放、首次转换竞争、跨挂载同 inode 与原 FD/mmap；真实宿主 bind 定点验证；普通数据 I/O 无新增 SQL，记录 RPC/SQL/FD 与真机性能 |
| 资源 | APK assets API 与同源 embed 分别验证;assets 原树只读挂在 `/sys/kernel/x64loader`,没有宿主副本 |

独立的原生测试不能代替真实的 AMS/OCI 链路。

## 性能

- 原生与容器使用同一 ELF、同一输入、同一设备,分别比较计算、规整访存、指针追逐、动态分支、冷翻译、syscall 与 fork。
- 报告首次 Worker 出生、空闲 stub 命中、退出回收各自的耗时,以及线程数、PSS 与 FD。
- seccomp 的成本用开/关对照测量,覆盖热计算、futex、迁移与冷翻译;零 syscall 的热循环不能证明过滤成本为零。
- 注明 APK 是 debug 还是 release:debuggable 应用的 Worker 出生约慢一倍。
- 模拟器结果不代表真机 cycles。

## 限制

不做 72 小时稳定性验证。未支持的页大小、x64 工作量和 TTY 降级不在验收范围内,遇到时如实报告。

宿主属性定点测试显式配置操作所需的 guest capabilities；UID 0 不等于已经拥有 CAP_CHOWN。测试夹具授予必要能力，不借验证修改产品默认权限。

FileBackend 原生 socket 测试在 App UID 的 run-as 调试环境及 App 数据目录执行；shell_data_file 的 SELinux 策略可能拒绝创建 sock_file，不能据此判断产品能力。原生调试域验证不替代真实 Worker/App 域测试；宿主 UDS 还须经原版 ELF 与 App 夹具验证。
