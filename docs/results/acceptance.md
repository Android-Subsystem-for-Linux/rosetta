# 验收结果

[文档目录](../README.md) · [验收契约](../development/validation.md) · [Box64 官方测试](../development/x64-validation.md)

以下结果属于产品执行端 shim，除“定点验证”一节外。旧执行端 a64shim 已删除，它的历史成绩不再列出。

## 新 shim 的 Hosted 验证

条件：真机（设备序列号 951bc1ce0622）、Cargo release 的独立 Executor、Box64 兼容层加 shim gate、原 Go Sentry/appfs，单核 `c0` 仅作诊断；不是 APK，也不是性能对照。x64rt 动态链接 A64 glibc，测试 rootfs 不包含 x64 动态链接器或 x64 运行库。

| 范围 | 当前结果 |
|---|---|
| Box64 原版 CTest | 按冻结的原版 CTest 清单串行执行 34 项，全部 exit 0 且 stdout 与原始 reference 逐字节一致；覆盖动态装载、A64 glibc wrapping、C++ 线程、fork、contexts、longjmp signals、x87、SSE/AVX、SHA、XSAVE 和 MMX。该结果属于独立 Hosted，不是 APK 或完整 Linux ABI 验收 |
| 静态 x64 探针 | write、bss 分别 exit 37/38，stdout 逐字节符合预期；普通 clone 自定义栈输出并正常回收。裸 brk 探针显示 Box64 使用自身原生 program break，与旧 Rust x64rt 的 ELF 尾页规则不同，不能记为通过。Box64 对 clone3（435）返回 ENOSYS，不能记为 clone3 通过 |
| 信号诊断 | 静态 `signal-ymm` 在新 gate 与原版 Box64 解释器对照中均 exit 139，不能记为新 shim 信号通过；需要动态 glibc 信号用例和完整矩阵重新验收 |
| 执行机制 | 已验证 A64 `HLT` 进入 x64、`x64emu_t` 现场往返、x64 syscall、INT3 bridge、A64 wrapped 库、init/fini 和嵌套 gate；软件事件保留当前 Context，真实原生故障交 Sentry 后重试 |
| 未覆盖 | 完整普通软件与 Linux 生命周期、更多 AVX/AVX2 与 XSAVE 扩展；x64 gVisor 诊断、A64 256 项 baseline 与产品层性能见后文 |

另有固定 CPU7、Cargo release 的独立库测试：889 个真机执行测试中 805 项通过、84 项按文档条件 ignored、0 失败，含 YMM、XSAVE、BRK 恢复、持久缓存与全部其它指令/运行时测试。本轮使用 `--no-emission`，不记作全量逐指令反汇编，也不构成产品性能结论。

这些结果只说明上述输入在独立 Hosted 环境成立，不能折算为普通软件全集或产品验收完成。原始 stdout、退出码、参考 diff 和产物 SHA-256 保存在被忽略的 `tests/build/reports/`，文档不链接实验中间物。

## 新 shim 的产品验证

条件：API36.1 ARM64 模拟器、debug APK、workers 使用 shim、x64rt 使用 Box64 兼容层加 shim gate；模拟器只证明正确性，不作为性能结果；真机 Worker 的产品层成本见[分层成本](shim.md#完整产品中的-dbt-核)。

| 范围 | 当前结果 |
|---|---|
| 产品 x64 官方测试 | 通过实际安装 APK 与现有产品 runner 执行原版 Box64 CTest，34/34 通过；测试件、参数、参考输出和判定规则未修改 |
| ExecutorPressure | 7/7 通过：失败 exec 重试、失败 init 回收、共享宿主 inode、idle 复用与替换、组件压力、持久缓存生命周期均通过；缓存测试按 shim 的 `databases/cache.db` 核对 |
| 未覆盖 | 普通软件全集 |

## 新 shim 的 Worker 验证

条件：API26 ARM64 模拟器、debug APK、真实 AMS Worker/Binder/UniFFI 接缝和原 Go Sentry/appfs；只证明正确性，不作为性能结果。

| 范围 | 当前结果 |
|---|---|
| 执行与生命周期 | `failedExecPreservesKernelAndAllowsRetry`、六个 executor 的三轮复用、idle 替换、失败 init 回收、512 组件预留压力、共享宿主 inode 元数据，以及 `stdoutStderrAndExitDrainBeforeContainerDeletion` 均通过，覆盖实际 BusyBox 执行、stdout/stderr 和 exit 37 |
| 上游定点诊断 | `fork_test` 22/22、`exec_test` 67/67、`wait_test` 64/64、`rtsignal_test` 4/4、`signalfd_test` 18/18、`futex_test` 59/59、`sched_test` 14/14 全部通过；`mmap_test` 117/118，只有 `MapFixed64` 的 48 TiB 窗口限制。选靶诊断不等于完整 256 项 baseline |
| FD 接管修正 | Binder 返回的 FD 由 `descriptors::take` 在取得所有权时设置 CLOEXEC；不再要求发送方预设该描述符标志。修正前 attach 在 `bind termination pipe` 被拒绝，修正后上述用例通过 |
| 持久缓存生命周期 | API36.1 ARM64 模拟器、debug APK：`sharedCodeCacheSurvivesContainerDeletionAndPlatformClear` 通过。删除一个容器后 `databases/cache.db` 保留，清空平台 `codeCacheDir` 不影响该数据库，后续容器继续执行；只记此 API 级别 |
| 未覆盖 | 多块 bundle、普通绝对内存地址的重定位、API26 模拟器复测。真机首次安装需在手机上手动确认；真机 Worker 路径已在[产品层性能](shim.md#完整产品中的-dbt-核)中实际执行 |

## 新 shim 的 ARM64 baseline

条件：API36.1 ARM64 模拟器（8 CPU、4 KiB 页）、debug APK（dexopt verify）、源码提交 `68504c4`、原版 256 目标、Jobs2 与上游分片时限。

| 项目 | 结果 |
|---|---|
| 目标 | 256 个中 252 通过：有上游声明的 251 个通过 247 个，无声明的 5 个补充诊断全部通过 |
| 回退 | 历史 231、240、250、252 项通过集合逐项零回退；相对上一轮完整 baseline，target/shard/body 三层零回退，新增通过 1 个目标（`sigstop_test`）、1 个分片、2 个子项 |
| 失败 | host_pty、iouring、mmap、socket_netlink_netfilter，均为[已知限制](../architecture/overview.md#已知限制) |
| sigstop_test | 通过，296.9 s / 上游 300 s 预算，余量约 3 s。第四项（100 线程 × 10 次 fork）占大部分时间；在模拟器 debug APK 下仍贴近时限，不能视为 fork 成本问题已解决 |

## x64 gVisor 诊断

这是[主动诊断](../development/upstream-tests.md#x86_64-诊断)，不纳入默认验收门槛，也不以它判定 Box64 官方测试。

条件：API36.1 ARM64 模拟器（8 CPU、4 KiB 页）、debug APK（dexopt verify）、源码提交 `ff07646`、原版 256 目标、Jobs2、上游目标/分片时限。

| 项目 | 结果 |
|---|---|
| 目标 | 256 个中 **190 通过**、66 失败（57 个 rc=1，9 个超时） |
| 回退 | 与此前三轮完整运行（真机，180–186 通过）相比：三轮都通过的 175 项零回退，三轮并集 188 项零回退；新增通过 `preadv_test`、`socket_ip_tcp_generic_loopback_test` |
| 超时 | cgroup2、fork、fcntl、mmap、mount、pidfd、prctl_setuid、proc、ptrace；以 fork 密集与大量子项为主，成本构成见[已知限制](../architecture/overview.md#已知限制) |
| 失败构成 | 同机 A64 也失败的 4 项（host_pty、iouring、mmap、socket_netlink_netfilter）属[已知限制](../architecture/overview.md#已知限制)；其余是 x64 特有：此前三轮按日志归属为 Box64 兼容层长尾（syscall 表、open 标志换算、未 wrap 符号、ELF 装载器）约 51 项、执行端 x64 信号/现场问题约 10 项，本轮尚未逐项重新归属 |

前三轮与本轮的设备不同（真机对模拟器），通过集合的比较只说明没有目标从“过”变成“不过”，不说明耗时。x64 特有缺口属于 x64rt 兼容层与 shim x64 前/后端的能力边界，不是环境限制；在补齐前，x64 只作为诊断能力，不宣称与 A64 同级。

## 定点验证

以下记录于切换前的构建（执行端为旧 a64shim），覆盖 Worker、Binder 与 runsc 框架行为；切换后由“新 shim 的 Worker 验证”与完整 baseline 间接覆盖，未逐项重跑。

| 验证 | 条件 | 结果 |
|---|---|---|
| stub 复用与生命周期 | 真机、API26、API36；记录于 3759551 | 各 5 项，共 15 项通过；六个空闲实例保留，三轮复用全部原 Worker ID/Binder |
| 组件压力 | 同上 | 测试数据库占满 512 个组件预留（不启动 512 个进程）；回收六个 idle 后可创建另一容器，原 active 继续运行与暂停/恢复 |
| 清理与错误 | 同上 | 容器删除后原 Binder 全部死亡，无容器/Worker 残留；失败 exec 重试、停止 idle 后替换、失败 init 回收通过 |
| executor 最终退役 | API26/API36 模拟器与真机；记录于 3ff56cc | Go 定点每设备 700 个顶层测试，共 2,100 次；Android 定点 22 项（真实 Binder 重要绑定、原实例死亡、池满/压力退役、失败引导、空闲复用、管理停止后继续执行）；同一 APK 完整 baseline 252/256、零超时 |
| Mac runsc 接入 | API26/API36 模拟器；记录于 4ffce98 | 冷启动、暖 Binder 复用、并发 CLI、exec/信号、Supervisor 进程死亡后的管理恢复通过；空输入、17 字节、1 MiB 二进制逐字节一致，stdout/stderr 分离，Exit=37；8 MiB 输入背压时可取消；产品 Provider 注入 SDK 回调验证共享绑定、断连、死绑定重绑、迟到回调、拒绝与空 Binder；注入一次启动 ACK 丢失后两条流只发送一次业务 Start；连续 20 次 CLI 后 FD 数与 reverse 无增长 |

API26 没有 SDK 的 `onNullBinding` 回调，该错误路径直接调用产品自身 override 验证。
