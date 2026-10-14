# Box64 官方测试

[验收契约](validation.md) · [gVisor x64 诊断资料](x64-failures.md) · [真机性能](../dbt/x64-performance.md)

**x64 的验收集合是 Box64 官方测试集。gVisor x64 的 256 项仅保留主动诊断能力，不纳入默认验收或自动队列。**

```mermaid
flowchart TB
    A["ARM64 验收"] --> G["gVisor 原版 256 项<br/>同产物零回退"]
    X["x64 验收"] --> T["对应成品版本的<br/>Box64 官方测试集"]
    T --> P["现有 binfmt / assets API<br/>Sentry / a64shim"]
    P --> R["原退出码 + 原参考输出<br/>完整测试清单"]
    D["主动诊断"] -.-> V["保留 gVisor x64 runner<br/>结果不作为验收门槛"]
```

## 测试契约

当前成品基线为 `e2345d735af36f7915ab861a55b489d69f2350c7`。测试清单、参数及每项环境变量以其 [CMakeLists.txt](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/CMakeLists.txt#L1587) 为准，判定遵循 [runTest.cmake](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/runTest.cmake)。

| 项目 | 契约 |
|---|---|
| 变体 | 产品是 Linux ARM64/glibc Box64，选上游非 Android 的 x64 测试分支；不因宿主是 Android 而改用 bionic 的 `_android` 测试件 |
| 集合 | 当前共 34 项：32 个启用的编号测试、xsave_xrstor、mmx；test14/AppImage 为上游已注释项，BOX32 未接入 |
| 覆盖 | 启动/syscall、参数、整数/浮点/SIMD、线程/TLS、fork、信号/longjmp、上下文、装载与重定位、锁、页边界 |
| 输入 | 使用同提交的原 ELF、所需测试库及参考文本，保存逐文件 SHA-256；不修改测试体、参考输出或按本系统失败自行删项 |
| 参数 | 保留各项原参数与 FASTROUND、FASTNAN、SYNC_ROUNDING、AVX、X87DOUBLE 等上游逐项设置；所需库路径仅映射到测试输入目录 |
| 判定 | 按上游设置 BOX64_LOG=0、BOX64_NOBANNER=1；退出码为 0，stdout 与参考文件逐字节一致；stderr 独立保存 |
| 产品链 | 同一冻结 APK、runsc、Box64 与测试输入，经现有 binfmt 和 a64shim 实际执行；运行资源继续只从 APK assets API 读取 |
| 失败 | 保存原退出码、输出差异和覆盖；本系统差异修复，上游缺口记录，未定位不算通过 |

运行官方测试不要求恢复 Box64 源码构建、子模块或 fork。DBT 设备探针和真机性能测量独立记录，不折算成这 34 项通过。

## 当前验收状态

当前 `35888a…` 的 ARM64 baseline 为 252/256、零回退；116 项 Rust 单元测试与 37 组 DBT 探针在 API26、API36 和真机均通过。**Box64 官方测试集尚未完成运行，x64 尚未获得该集合的验收成绩。**

## gVisor x64 诊断资料

既有首次完整诊断为 186/256 通过、70 项未通过，其中 16 项超时。这些是诊断结果，不是 Box64 官方测试成绩，不要求为 x64 验收继续全量复验，也不能把全部失败归为上游限制。

### 诊断产物与覆盖

| 项目 | 值 |
|---|---|
| 设备 | Redmi 22101317C / SM4375，API34，4 KiB |
| APK 类型 | debug |
| APK SHA-256 | `2929164aba77ae2896acaa801c9d08b934274a4023543f50e4405bf43faec205` |
| 测试 APK SHA-256 | `62f7cf35706522011caa27b610384b0d432a98a59aca882356947c1f547ad9fd` |
| runsc SHA-256 | `fb2b07b9739e068de2d706058cbd15e7e158c62484906df5a048808eef6bdd32` |
| Box64 SHA-256 | `c5dcc8f2e83a96e9c7a9d713ac46addbc1b50f33f8366830aad039df97d009a8` |
| Box64 / glibc | `0.4.3-3+dfsg-1` / `2.44-2` |
| 上游测试件 | `release-20261005.0` 原版 x86_64 ELF、库与 aux |
| 预算 | Jobs2，每目标总计 600 秒，保留全部子项与原分片 |

共枚举 14,091 个活动子项，完成 12,472 个，1,619 个未完成。未完成来自超时或提前中止，不计通过。`pointer_auth_test` 与 `socketopt_test` 的原版 x64 构建没有 GTest 子项：原始入口成功不代表实现了相应架构能力。四类 App 域外部夹具均实际运行；结束后容器、Worker 记录与物理 Worker 进程为空。

这份诊断成绩不转记给其他 APK，也不折算为 Box64 官方测试通过；当前真机数据见[性能](../dbt/x64-performance.md)。绑定关停与既有生命周期测试的三设备各 9/9 成绩属于此前 `961672…`，不作为新产物的独立测试成绩。

## 已核实的边界

| 类别 | 实际证据与边界 |
|---|---|
| libc 导出缺失 | `arch_prctl`、`sigqueue` 在 Box64 包装表中未启用，实际加载器报告缺失符号；对应目标中止。见[包装表](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc_private.h) |
| 原始 syscall 缺失 | `openat2`、`fadvise64`、`mlock2`、`timer_create`、`setresuid/setresgid`、`sync`、`syslog`、`truncate` 及部分 xattr 没有入口，实际返回 ENOSYS。标准库的其他包装路径可能可用，不能把某个原始入口缺失说成整类功能都不可用。见[syscall 分派](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/emu/x64syscall.c) |
| 其他原始入口 | `faccessat`、`fchdir`、`linkat`、`keyctl`、`ioprio_get`、`ppoll`、`rt_sigqueueinfo` 和新挂载 API 同样缺失，实际日志的 ENOSYS 与上述分派对应。AIO 的 `io_setup` 在 ARM64 的编号为 0，而分派用 0 表示缺席，因此虽有表项仍被拒绝 |
| 目录项与 flags | 旧 getdents 的转换在尚有多项时提前结束；F_GETFL 转换会为非零 flags 加入 x64 的 O_LARGEFILE 位。原日志分别出现丢失目录项及额外 32768。见[目录项转换](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/emu/x64syscall.c#L406)、[flags 转换](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L814) |
| vfork / 信号状态 | vfork 包装明确使用普通 fork；普通 rt_sigaction 路径不校验 sigsetsize；信号处理保存并恢复旧 XMM，没有完整遵循 x64 处理器入口和可修改 fpstate 的语义。对应原始断言见完整矩阵。见[vfork](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L721)、[信号处理](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/libtools/signals.c#L677) |
| 包装改变的可见属性 | mprotect 显式为写权限增加读权限，影响 smaps 的 rd；semctl 的 SEM_STAT/SEM_STAT_ANY 分支未把本地转换结果写回调用者。见[mprotect](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L3742)、[semctl](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L4069) |
| 用户态参数处理 | open 包装在宿主 syscall 前解析传入路径；旧 getdents 在宿主 syscall 前按调用者长度 alloca。原测试分别传 NULL 与 2 GiB，不能得到原 Linux syscall 的 EFAULT/EINVAL，后续子项未完成 |
| 返回值与编号 | libc syscall 包装的 fcntl 分支把结果写进模拟寄存器后固定返回 0；成品反汇编已确认。raw pidfd_open 的编号 434 被当作 fchmodat。见[分派源码](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/emu/x64syscall.c#L1192) |
| ELF 装载 | 原测试允许 p_align 为 0；Box64 的段装载计算 p_align−1 后变成全 1，并尝试在零地址建立映射。原日志明确报告 nil 地址、全 1 对齐掩码及装载失败。另一些非法 ELF 已成功 exec 到 Box64，错误表现为装载器退出而非原 execve 返回错误；不能把这些变化归给 gVisor ELF 装载。见[段装载](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/elfs/elfloader.c#L318) |
| 环境与等待 | Box64 设置四个 SYSINFO 变量和一个 MANGOHUD_CONFIG；原 exec helper 按环境变量数量计算退出码，实际各多 50。cgroup2 的 raw setresuid 失败使子线程提前返回而未 Notify，主线程永久等待；这是已核实的超时因果链。见[变量来源](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/os/sysinfo.c#L171)、[原测试等待](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/test/syscalls/linux/cgroup2.cc#L1649) |
| seccomp / prctl | Box64 的 x64 seccomp 分派直接返回成功并忽略请求；prctl 直接转发 ARM64，TaggedAddrCtrl 因而不同于原生 x64。它们不代表 a64shim 的宿主执行线程过滤未安装。见同一[分派源码](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/emu/x64syscall.c) |
| ptrace 寄存器 | `my_ptrace` 只特殊处理 PEEKUSER/POKEUSER；PTRACE_SETREGSET 直接转发，没有 x64→ARM64 寄存器布局转换。sysret 的两个失败均先在该调用得到 EFAULT。见[包装实现](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L4093) |
| 模拟备用信号栈 | `my_sigaltstack` 允许在备用栈上替换/禁用，也不根据当前 RSP 推导 SS_ONSTACK；禁用时仍报告 init_stack。递归信号帧只递减栈地址，不检查备用栈下界；原版 WalksOffBottom 特意让下方仍是有效内存，实际未按预期终止。见[栈状态](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/libtools/signals.c#L196)、[帧建立](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/libtools/signals.c#L361) |
| raw clone 的 TLS | x64 的 TLS 参数在 R8；Box64 从 R9 保存后又移除 CLONE_SETTLS，子进程入口没有应用保存值。API36 同操作探针中，宿主 ARM64、guest ARM64 均成功，guest x64 明确报告 TLS 不匹配。原版 Go 1.26.3 test_app 辅助程序也在进入 main 前因新线程沿用旧 FSBASE 报 bad g，影响依赖它的 prctl 子项。见[参数与子进程入口](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/emu/x64syscall.c#L701) |
| 默认信号退出 | Box64 遇到模拟 SIG_DFL 时直接调用 abort；BadHandler 及若干异常测试明确打印该路径，退出信号从预期的 SIGSEGV/SIGTRAP 变为 SIGABRT。见[默认处理](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/libtools/signals.c#L83) |
| exec 的 inotify 事件 | Box64 在真正 exec 前先打开、读取并关闭目标以识别格式；原版 Inotify.Exec 因而观察到额外事件，实际 9 个、预期 3 个。不能在本系统隐藏这些真实文件访问。见[exec 包装](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L2798)、[格式预读](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/tools/fileutils.c#L64) |
| vsyscall 的可见性 | Box64 使用固定 x64 地址的替代跳转桥，未建立真实 [vsyscall] 映射。原版唯一失败是读取 /proc/self/maps 后未找到该名字；同一测试后续的 time 调用没有失败。见[替代桥](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/box64context.c#L206) |
| proc 包装不完整 | Box64 只改写部分 self 路径，thread-self/PID exe 仍指向 Box64；模拟栈与真实 ARM64 auxv 不同，初始化环境与 /proc 环境也不同。cpuinfo 包装用 O_RDWR 创建临时共享文件，原测试因而可写；CPU 文本还缺少所需字段。flags 和末尾等待没有合并归因。见[路径与 cpuinfo 包装](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L2053) |
| 已知发布版缺陷 | MXCSR 信号问题与当前采用版本的已知缺陷吻合。libc clone 回调先清除线程模拟器、再重复释放同一对象，已从实际二进制核实；proc UID/GID map 和四项 setns 的子进程日志均报 double free/SIGABRT。不能据此把所有 fork/clone 超时直接记成已解释。见[回调](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/wrapped/wrappedlibc.c#L4343)、[成品边界](../dbt/box64-assets.md#透明性的范围) |
| 本系统已接受的范围 | Termios2 保留真实宿主错误；48 TiB 地址不支持；io_uring/nftables 不启用。mmap 等目标中的其他失败仍单独定位 |

其余断言、信号异常和等待超时保留为未定位，逐目标状态见[完整矩阵](x64-failures.md)。本系统造成的差异仍须修复；没有为通过测试修改 Box64、LISAFS、systrap 或超时。

## 冷路径与时限

完整轮次中 252 个成功列举阶段的中位耗时约 57.5 秒。该值由宿主配置写入至列举结果落地的时间戳计算，包含 adb、容器启动、Box64、ELF 初始化和退出，**不是纯 DBT 翻译时间**。

| 目标 | 完成 / 原始子项 | 观察 |
|---|---:|---|
| socket_inet_loopback_isolated_test | 12 / 166 | 每子项独立 Kernel，600 秒内覆盖不足 |
| socket_bind_to_device_distribution_test | 12 / 16 | 达到 600 秒，不能延长预算记通过 |
| socket_unix_pair_test | 0 / 889 | 首项有 4 个发送线程和 5000 次 fork/reap，尚未区分持续慢与等待异常；后续 888 项未执行 |
| wait_test | 9 / 64 | 到 NonConsumingWaitPrefersGroupExitStatus 后超时 |

Unix pair 的循环与竞态来自[原版测试](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/test/syscalls/linux/socket_unix_peercred.cc#L403)，没有减小循环次数。一个压力子项没完成，不能推断整个 Unix socket 实现不可用。

## TCP_CORK 独立诊断

`AllTCPSockets/TCPSocketPairTest.TCPCork/0` 在完整轮次失败。使用 `961672…`、同一原版 ELF 单项复验仍失败；同一进程重复三次的结果为：

| 轮次 | 子项耗时 | 结果 |
|---|---:|---|
| 首次 | 4173 ms | 失败 |
| 随后 | 190 ms | 通过 |
| 再次 | 22 ms | 通过 |

上游明确说明该测试依赖 200 ms 的 cork 窗口，过长停顿会让数据自动发送，见[原版说明](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/test/syscalls/linux/socket_ip_tcp_generic.cc#L424)。冷／暖差异支持时限敏感的解释，但没有直接测量 write→recv 间隔，尚不能把全部耗时归于翻译。三次重复只是诊断，不替换完整轮次的失败，也不改变网络定时语义。

## 维护优化的因果范围

同一 Box64 0.4.3、优化前 `d7e585…` 与优化后 `f7a199…` 的真机定点对照中，uname 四项和 futex 59 项都通过；fork 都在同一 CloneTest 子项超时，exec 都达到 600 秒，signalfd 都受缺失 sigqueue 影响。说明这些异常早于 IC/ISB 维护优化，不能进一步证明它们全部由 Box64 导致。

尚未完成同版本 Box64 的原生 ARM64 Linux 全量对照。当前不承诺完整透明性，也不以源码中的一个缺陷替代未定位异常的实际归因。

raw clone 的三路探针属于 `35888a…` 的独立诊断，不计入 gVisor 或 Box64 官方测试成绩。它只核实 CLONE_SETTLS 的差异，不把全部 fork、线程或 Go 程序异常归为同一原因。
