# shim 的分层成本

[文档目录](../README.md) · [测量方法](../development/performance.md) · [shim 概览](../shim/overview.md)

**纯计算与访存接近原生；普通程序中 A64 约为原生的 1.45–1.61 倍，x64 为原版 Box64 的 1.11–1.86 倍。可检查的开销包括动态控制转移（跨产物出口查表）、x64 指令展开，以及系统调用往返；完整成本仍需按层测量。**

测量设备见[测量方法](../development/performance.md#条件)。各层的输入和计时范围不同，倍数不能跨层相乘或相加。

## 一览

| 层次 | 当前成本（真机 A78） | 主要剩余成本 |
|---|---|---|
| 普通程序（LuaJIT） | shim A64 为原生的 1.45–1.61 倍；shim x64 为原版 Box64 的 1.11–1.86 倍 | 生成码本体与跨产物出口查表；x64 另有更多生成指令与 bridge 直接调用，见[归因](#归因) |
| 产品中的 DBT 核 | 纯计算与访存 1.00–1.21 倍；单目标间接跳转约 4.7 倍、CALL/RET 约 2.7 倍 | 出口查表，每次约多 2–3 ns |
| 系统调用 | getpid 往返 A64 约 1.9 µs、x64 约 2.6 µs；原生 0.13 µs，原版 Box64 0.17 µs | 上游 systrap 的 Context 交接、分派器轮询与 Go 调度；x64 另有 gate 的 `x64emu_t` 往返 |

## 普通程序

条件：真机 951bc1ce0622，`c0`（两颗 A78），源码 `c7ec5b6`，release（独立 Hosted 驱动与执行器，不是 APK）；A64 原生与原版 Box64 在 adb shell 中以 `taskset c0` 直接运行同一 LuaJIT 与 glibc 输入，shim 经 Go Sentry/appfs 运行同一 ELF。固定三轮按轮反转先后顺序，36 次执行全部退出 0、标准输出与参考逐字节一致；取三轮中位数。原版 Box64 与原生侧计时含进程启动，shim 侧为 Hosted 驱动记录的 guest 运行时间。参考执行的启动异常见[覆盖缺口](#覆盖缺口)。

| 程序（LuaJIT） | A64 原生 | shim A64 | 原版 Box64 | shim x64 | shim A64 / 原生 | shim x64 / Box64 |
|---|---:|---:|---:|---:|---:|---:|
| workload.lua | 1.55 s | 2.33 s | 3.41 s | 4.24 s | 1.51× | 1.24× |
| recursive-fib.lua 40 | 1.39 s | 2.01 s | 4.19 s | 4.66 s | 1.45× | 1.11× |
| binary-trees.lua 16 | 3.26 s | 5.24 s | 5.80 s | 10.79 s | 1.61× | 1.86× |

同一程序原版 Box64 对 A64 原生为 1.78–3.02 倍；shim x64 对 A64 原生为 2.74–3.36 倍。原版 Box64 自身相对原生的成本见 [Box64 原生成本](box64-native.md)。

### 归因

当前普通程序的完整时间已重测，LuaJIT 的全进程指令、周期与 CPU 分段尚未重采。不能从几种程序的时间差直接分配成本，也不能把旧产物的计数当作当前产物的精确构成。当前发射路径中可以逐条核对的开销如下：

| 机制 | 生成代码与条件 |
|---|---|
| 跨产物出口查表 | 可衔接出口约 11–12 条原生指令，取决于目标类型及 RET 的提交；未命中另走冷路径，见[跳转表](../shim/hosted.md#原生分派与发布同步) |
| 延迟标志发布 | 记录尚未发布时，用两条 STP 写回四个 64 位字；目标入口依赖该同步，见[恢复约定](../shim/recovery.md#精确异常与恢复) |
| 普通寄存器 PUSH | 栈槽不跨页时 7 条：地址转换 2、跨页判断 3、STR、SP 更新；跨页另做真实写权限探测。Box64 的连续 PUSH2/STP 不能直接代替两次独立的 guest 故障提交 |
| 条件读取 | 紧邻 CMP/TEST 且 NZCV 来源已知时走直接条件分支；任意入口需要按延迟记录求值，静态分派树包含未执行的分支 |

生成码分析有两种不同口径：按原生模板分类时包含已映射的 A64 与 x64 产物；按 guest 助记符分析时，现有脚本只取最热 60 个产物中的 x64 部分。两者分母不同且相互重叠，不能相加成完整成本构成。未匹配模板的样本也不能称为已经归因的纯指令本体。

助记符分析只识别 `Pc::Guest`，未覆盖 Target 系列等恢复点，因此未归属样本不表示恢复记录缺失。静态词数不等于每次实际执行的指令数，不能仅据此推算整程序收益。文件操作的当前 CPU 采样见[宿主文件系统成本](filesystem.md#成本在哪里)。

## 完整产品中的 DBT 核

条件：真机 951bc1ce0622，源码 `ff07646`，经 Mac runsc → Provider → Supervisor → Worker 在完整容器内运行；原生侧在 adb shell 运行同一 a64bench ELF（`ec2fe4e1…`）。release APK（`59a5930a…`，非 debuggable，debug keystore 签名）与 debug APK（`fcea35f8…`）各自与原生交替两轮，表内为第 2–4 轮（热态）每次操作耗时的中位数，未绑核。release 包不能 `run-as`，容器 rootfs 沿用 debug 包以同一 ELF 布置、经同签名 `install -r` 保留的数据。

| 核 | 原生 ns/次 | release 产品 ns/次 | release 倍数 | debug 倍数 |
|---|---:|---:|---:|---:|
| cpu_int | 2.50 | 2.60 | 1.04× | 1.04× |
| sp_dense | 5.02 | 5.02 | 1.00× | 1.00× |
| rmw_run | 1.27 | 1.54 | 1.21× | 1.11× |
| rmw_adds | 1.27 | 1.46 | 1.16× | 1.12× |
| rmw_regoffset | 1.26 | 1.31 | 1.03× | 1.12× |
| simd_regoffset | 2.53 | 2.51 | 0.99× | 1.03× |
| call_tree | 1.30 | 2.33 | 1.80× | 1.78× |
| callret | 1.13 | 3.01 | 2.68× | 2.67× |
| call_chain | 7.54 | 22.55 | 2.99× | 2.99× |
| ibranch_mono | 0.75 | 3.54 | 4.69× | 4.80× |
| ibranch_poly4 | 2.88 | 2.40 | 0.84× | 0.72× |
| cold_blocks | 11.78 | 60.09 | 5.10× | 7.32× |

纯计算与访存核（cpu_int、sp_dense、rmw、simd）在产品中与原生基本持平（1.00–1.21×），release 与 debug 无实质差别：生成码本身不受 APK 是否 debuggable 影响。成本集中在动态控制转移：单目标间接跳转 ibranch_mono 约 4.7×、callret 约 2.7×、call_chain 约 3.0×，每次出口查表约多 2–3 ns，与 LuaJIT 归因中“出口查表约占生成码 26–30%”一致。ibranch_poly4 比原生快，原生的四目标间接分支在这台设备上预测失败更多，不能据此宣称优于原生。cold_blocks 首轮包含 4096 个入口的本地编译；release 的热态倍数更低（5.1× 对 7.3×），两轮样本较少，差异未归因。

## 完整产品中的普通算法

条件：同上 release APK；`a64bench dbt-normal 5`（优化编译器生成的四种普通算法，输入由固定种子产生），原生与容器交替两轮，取第 2–5 轮中位数，未绑核；两侧校验值逐轮一致。

| 算法 | 原生 ms | release 产品 ms | 倍数 |
|---|---:|---:|---:|
| sort（131072 个整数） | 3.0 | 4.0 | 1.32× |
| text_parser | 51.3 | 62.4 | 1.22× |
| recursive_tree | 24.6 | 49.7 | 2.02× |
| ordered_map（BTreeMap 插入/查询/删除与释放） | 14.1 | 345.8 | 24.5× |

ordered_map 的成本不在生成码。原生运行时它每 5 轮约有 765 次 `mmap` 与 764 次 `munmap`（`strace -c`），容器中每一次都要经 Sentry 处理并引起后续缺页。同一 ELF 在独立 Hosted 驱动下：绑 `c0` 约 5 倍（70 ms 对 14 ms），允许全部核约 21 倍；全部核的采样中，Sentry 进程用户态约 24%、其内核态约 23%，执行线程的 syscall 往返内核态约 11%，生成码约 17%。也就是说，这类负载由 Sentry 的处理与跨核往返支配，生成码只占小部分。Sentry 内部（地址空间编辑、页分配与回收）和执行端的映射往返各占多少尚未分段，因此还不能判断其中有多少能在执行端消除；Sentry 本身按项目边界保持上游。

## 完整产品的内存占用

条件：同上 release APK，容器内运行 `a64bench dbt-normal 200`（约 60 s）期间每 2 s 采样一次 `ps` 与 `dumpsys meminfo`；下表取运行中段一次采样，各次采样之间 RSS 合计波动小于 1%。

| 进程 | PSS MiB | RSS MiB |
|---|---:|---:|
| `com.github.rosetta.app`（主界面） | 72.9 | 196.3 |
| `:supervisor` | 34.4 | 133.9 |
| `:worker0` | 70.1 | 164.0 |
| `:worker1` | 33.3 | 128.0 |
| 合计 | 210.8 | — |

RSS 重复计入各进程共享的 ART、框架与 `.so` 页，不能相加；PSS 按共享比例分摊，合计约 211 MiB，其中容器带来的两个 Worker 进程约 103 MiB。容器退出后两个 Worker 随之回收，只剩主界面与 Supervisor。只测了一个单进程、单线程的计算负载；多容器、fork 密集负载和 xta64 的内存占用未测。

## 系统调用层

条件：真机 951bc1ce0622、源码 `597d6e4`，release 独立执行器；同一份 C 源码编译的静态 A64 与 x64 程序，不经 libc 直接执行 200,000 次 getpid，程序内 5 轮取中位数；每个掩码按原生、原版 Box64、shim A64、shim x64 顺序各运行 2 个进程，表内为两次的范围。该 syscall 分段尚未覆盖 appfs 缓存产物。

| CPU 掩码 | A64 原生 | 原版 Box64（x64） | shim A64 | shim x64 |
|---|---:|---:|---:|---:|
| `c0`（两颗 A78） | 0.128 µs | 0.169 µs | 1.89–1.91 µs | 2.59–2.63 µs |
| `ff`（全部 8 核） | 0.128 µs | 0.168 µs | 1.80–1.90 µs | 2.44–2.70 µs |

单核掩码下上游 systrap 关闭快速路径，每次往返要经 futex 唤醒与同核切换，结果只作诊断，见 [systrap 单核配置](../gvisor/systrap.md#单核配置)。guest 在两次 syscall 之间有计算时的额外成本与自适应轮询见 [systrap 副本](../gvisor/systrap.md#自适应的-sentry-轮询时长)。

往返内部用 CPU 采样分段：`c0`、同一执行器与驱动，`simpleperf` cpu-clock 4000 Hz 不带调用栈，100 万次 getpid；采样使往返变慢到约 1.94 µs，下表只取比例。执行线程与 Sentry 各占一半样本，即两侧各自约满载一颗 CPU。

| 线程 | 占该线程样本 | 内容 |
|---|---:|---|
| 执行线程：`State::run` 与 `take_id` 自身 | 77% | 队列自旋等待并领取 Context（等待循环内联在这里，采样不能再拆分） |
| 执行线程：其余执行端代码 | 23% | Context 完成与载入、寄存器拷贝、入场核对与入退场汇编 |
| Sentry：分派器轮询与读时钟 | 45% | 上游 `fastPathDispatcher` 轮询所有 Context 的状态 |
| Sentry：systrap 队列与切换 | 25% | `contextQueue.add`、`switchToApp`、`waitOnState` 与延迟记录 |
| Sentry：Go 调度 | 24% | `casgstatus`、`findRunnable`、`schedule` 等，来自分派器唤醒任务 goroutine |
| Sentry：任务与 getpid 处理、内核 | 5% | |

x64 比 A64 多出的约 0.7 µs 在 xta64 gate：x64 SYSCALL 先把现场写回约 1 KB 的 `x64emu_t`、回到 A64 调用 Box64 的 syscall 包装，返回后再读回，两次都经受保护的 guest 拷贝；原版 Box64 自身的包装只多 0.04 µs。

## 覆盖缺口

| 缺口 | 影响 |
|---|---|
| 原版 Box64 原生对照的启动可靠性 | 同配置下曾观察到一次 binary-trees 启动退出 139；二进制与输入哈希未变，固定三轮复验全部成功。失败原因未归因，失败样本不计入时延 |
| 端到端（BusyBox shell、sha256sum 等完整程序）在 appfs 下的分段 | 旧的端到端数据测于已删除的 Gofer 文件通道，不再代表当前产物，需要重测 |
| syscall 往返的逐段计时 | 现有分段来自采样比例，跨核缓存行传输没有单独计量 |
| futex / pipe / socket / fork 同层 stress | 只覆盖了最轻的同步往返 |
| x64 的 APK 条件 | x64 普通程序与系统调用来自独立 Hosted 驱动；APK 中只验证了正确性 |
| 短生命周期匿名映射 | ordered_map 一类负载由 Sentry 处理与跨核调度支配，Sentry 内部与执行端映射往返各占多少未分段 |
| A64 CALL/RET | Box64 的 CALLRET（`BOX64_DYNAREC_CALLRET`，默认关闭）未实现：它借用宿主栈记录续点，而 A64 的硬件 SP 是 guest SP，需要每线程影子返回栈 |
