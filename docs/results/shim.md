# shim 的分层成本

[文档目录](../README.md) · [测量方法](../development/performance.md) · [shim 概览](../shim/overview.md)

条件：[测量设备](../development/performance.md#条件)。除特别注明外，系统调用与端到端为 release 独立执行器 + 原 Go Sentry/Gofer（[hosted-tests](../../shim/tools/hosted-tests/README.md)）；普通程序一节的提交与构建见该节。都不是 APK 成绩。

| 层次 | 当前成本（A78，与同机原生对照） | 主要剩余成本 |
|---|---|---|
| 普通程序（LuaJIT） | shim A64 为原生的 1.50–1.67 倍；shim x64 为原版 Box64 的 1.14–2.07 倍 | 生成码本体与跨产物出口查表（binary-trees 中约占生成码的 26–30%）；x64 另有 bridge 直接调用约 7%，见下文归因 |
| 系统调用 | 多核下 getpid 往返约 1.8 µs，原生 0.129 µs | 按采样比例约 0.75 µs 在执行端的 Context 交接与入场，约 1.1 µs 在上游 systrap 分派器与 Go 调度；getpid 处理本身很小 |
| 端到端 | 16 MiB sha256sum 308 ms（原生 105 ms）；短 shell 318 ms（原生 2.8 ms） | 独立驱动中 Sentry 启动约 110 ms、关闭 25–60 ms，以及每个地址空间一次 Executor 进程出生；guest 运行区间相对原生的余量未分段 |

## 普通程序与 DBT 执行

条件：真机 951bc1ce0622，`c0`（两颗 A78 大核），release（Hosted 驱动与执行器均为 release 构建；A64 原生与原版 Box64 使用同一 LuaJIT、同一 glibc 输入）。A64 原生与原版 Box64 是源码提交 `caf40e1` 时在设备上以 `taskset c0` 直接运行同一 ELF 的单次样本，与 shim 无关；shim A64 为提交 `70013c3`、shim x64 为提交 `353e9c7` 的执行器（本次改动只影响 x64，A64 与前一步对照无差异），经同一 Hosted 驱动与前一版本交替运行 3 轮取中位数，标准输出与参考逐字节一致。原始样本留在被忽略的 `tests/build/reports/`，不在此链接。

| 程序（LuaJIT） | A64 原生 | 原版 Box64 | shim A64 | shim x64 |
|---|---:|---:|---:|---:|
| workload.lua | 1.54 s | 3.43 s | 2.32 s | 7.10 s |
| recursive-fib.lua 40 | 1.38 s | 4.09 s | 2.07 s | 4.67 s |
| binary-trees.lua 16 | 3.26 s | 5.85 s | 5.44 s | 11.55 s |

jitbench（同一次 Hosted 驱动，设备与掩码同上；patch 模式每轮改写并重新执行一段代码）：

20 万次迭代（两 ISA 同一迭代数，固定开销按次摊薄）：

| 模式 | shim A64 | shim x64 |
|---|---:|---:|
| call（跨产物调用往返） | 5.0 ns | 10.4 ns |
| stable（已准入的稳定片段） | 6.4 µs | 39.1 µs |
| patch（每轮改写后执行） | 16.9 µs | 44.8 µs |

x64 binary-trees 的归因（提交 `a98b596`，`simpleperf` 按 instructions 事件每 20 万条采样一次、10 s，开启产物捕获以映射匿名生成码；捕获本身约占 10%，不计入下面的比例）：生成码约占全部样本的 38%，其中出口查表占 26%、指令本体占 74%；两段 bridge 汇编约 7%（cpu-clock 采样约 9%），29M 次 bridge 中 memset 一项占 99.99%，全部走 [bridge 直接调用](../shim/x64rt.md#bridge-直接调用)；内核约 10%，编译约 2%。延迟标志记录本身曾是主要成本：每条写标志的寄存器 ALU 都要写左右操作数、结果与类型。编译期标志活跃性分析让“在下一次完整写入之前没有读取者”的写入只计算目的后（提交 `353e9c7`），同一程序里记录维护指令从约占生成码的四分之一降到约 3%；三段 LuaJIT 程序的 x64 时间因此分别下降 19.6%、4.1%、6.4%（见上表）。早先同一程序的指令计数为 shim x64 107.9G 条、原版 Box64 38.1G 条，两者每秒指令数相近，差距来自多执行的指令而不是停顿。A64 binary-trees：出口查表约占生成码样本的 30%（常数目标约 5%，寄存器目标约 25%），其余为指令本体。同程序原版 Box64 对 A64 原生为 1.79 倍，shim A64 为 1.67 倍。

旧版本（`be8db16`）的库级微基准测的是哈希槽会话戳与逐会话源码核对路径，已被 2026-11 的每 ISA 跳转表与失效事件驱动源码一致性取代，不再代表当前成本，表已删除；需要分项对比时按 [测量方法](../development/performance.md) 重测。

### 完整产品中的 DBT 核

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

### 完整产品中的普通算法

条件：同上 release APK；`a64bench dbt-normal 5`（优化编译器生成的四种普通算法，输入由固定种子产生），原生与容器交替两轮，取第 2–5 轮中位数，未绑核；两侧校验值逐轮一致。

| 算法 | 原生 ms | release 产品 ms | 倍数 |
|---|---:|---:|---:|
| sort（131072 个整数） | 3.0 | 4.0 | 1.32× |
| text_parser | 51.3 | 62.4 | 1.22× |
| recursive_tree | 24.6 | 49.7 | 2.02× |
| ordered_map（BTreeMap 插入/查询/删除与释放） | 14.1 | 345.8 | 24.5× |

ordered_map 的成本不在生成码。原生运行时它每 5 轮约有 765 次 `mmap` 与 764 次 `munmap`（`strace -c`），容器中每一次都要经 Sentry 处理并引起后续缺页。同一 ELF 在独立 Hosted 驱动下：绑 `c0` 约 5 倍（70 ms 对 14 ms），允许全部核约 21 倍；全部核的采样中，Sentry 进程用户态约 24%、其内核态约 23%，执行线程的 syscall 往返内核态约 11%，生成码约 17%。也就是说，这类负载由 Sentry 的处理与跨核往返支配，生成码只占小部分。Sentry 内部（地址空间编辑、页分配与回收）和执行端的映射往返各占多少尚未分段，因此还不能判断其中有多少能在执行端消除；Sentry 本身按项目边界保持上游。

### 完整产品的内存占用

条件：同上 release APK，容器内运行 `a64bench dbt-normal 200`（约 60 s）期间每 2 s 采样一次 `ps` 与 `dumpsys meminfo`；下表取运行中段一次采样，各次采样之间 RSS 合计波动小于 1%。

| 进程 | PSS MiB | RSS MiB |
|---|---:|---:|
| `com.github.rosetta.app`（主界面） | 72.9 | 196.3 |
| `:supervisor` | 34.4 | 133.9 |
| `:worker0` | 70.1 | 164.0 |
| `:worker1` | 33.3 | 128.0 |
| 合计 | 210.8 | — |

RSS 重复计入各进程共享的 ART、框架与 `.so` 页，不能相加；PSS 按共享比例分摊，合计约 211 MiB，其中容器带来的两个 Worker 进程约 103 MiB。容器退出后两个 Worker 随之回收，只剩主界面与 Supervisor。只测了一个单进程、单线程的计算负载；多容器、fork 密集负载和 x64rt 的内存占用未测。

## 系统调用层

原始静态 A64 `a64bench syscall-null 200000 5`：每进程 5 轮、每轮 200,000 次真实 getpid，主指标取程序循环内计时，不含进程创建、装载与回收。每进程第 2–5 轮取中位数，再对同侧两个进程取中位数。原生工作线程 nice 1；Hosted 的 Sentry nice 0、执行线程 nice 1。每个掩码按原生、Hosted 交替启动独立进程。

| CPU 掩码 | 原生 µs/次 | Hosted µs/次 | 倍数 | Hosted 进程树 CPU / 墙钟 |
|---|---:|---:|---:|---:|
| `c0`（两颗 A78） | 0.129 | 1.846 | 14.4× | 3.84 s / 2.03 s |
| `ff`（全部 8 核） | 0.129 | 1.794 | 14.0× | 4.26–5.65 s / 2.11–2.79 s |
| `80`（单颗 A78，诊断） | 0.128 | 14.49 | 113× | 13.6–15.7 s / 13.8–15.9 s |
| `1`（单颗 A55，诊断） | 0.188 | 41.75 | 222× | 41.0–41.5 s / 42.0–42.5 s |

多核下 Hosted 进程树的 CPU 约为墙钟的两倍，几乎全是用户态（`c0` 3.7 s）：上游 systrap 快速路径下 Sentry 和执行线程各自自旋等待对方，下面的采样确认了两侧的自旋。单核掩码的行为见 [systrap 副本](../gvisor/systrap.md#单核配置)。

往返内部用 CPU 采样分段：`c0` 掩码、同一执行器与驱动，`simpleperf` cpu-clock 4000 Hz 带调用栈。采样使往返变慢到约 2.2 µs，下表只取比例。

| 线程 | 占该线程样本 | 内容 |
|---|---:|---|
| 执行线程：等待 | 55% | 队列自旋，等 Sentry 回交 Context |
| 执行线程：执行端工作 | 41% | Context 完成与载入（含协议原子字与寄存器拷贝）、`State::entry` 的锁、查找与来源核对、引用计数、入退场汇编 |
| 执行线程：内核 / 生成码 | 4% / 0.6% | 内核样本主要是时钟中断与采样本身 |
| Sentry：快速路径分派器轮询与读时钟 | 41% | 上游 `fastPathDispatcher` 轮询所有 Context 的状态 |
| Sentry：Go 调度 | 24% | `casgstatus`、`findRunnable`、`schedule` 等；推断主要来自分派器唤醒任务 goroutine |
| Sentry：systrap 队列与切换 | 19% | `contextQueue.add`、`switchToApp`、`waitOnState` |
| Sentry：任务与 getpid 处理 | 4% | |
| Sentry：内核与零散符号 | 13% | |

执行线程一直满载，Sentry 侧合计约一颗 CPU。按比例推算，1.8 µs 中执行端工作约 0.75 µs，其余约 1.1 µs 在上游 systrap/Go 一侧，大部分是分派器轮询、Go 调度和队列切换。这是采样比例，不是逐段计时；跨核缓存行传输分摊在两侧样本里，没有单独拆出。

## 端到端层

原始 BusyBox 经普通 rootfs、`execve`/ELF 装载运行；原生与 Hosted 使用同一 BusyBox、rootfs 与数据，墙钟为计时器 fork→wait4 的整棵进程树，每种组合 3 次、交替顺序，表内为中位数。shell 脚本依次执行 printf、mkdir、重定向写文件、cat、ls、true（4 个子程序）；sha256sum 读取 16 MiB 文件。Hosted 的三段由驱动记录：启动是 Sentry Boot 与 Start（含首个 ELF 装载和首个 Executor），运行是 Start 返回到 guest init 退出，关闭是 WaitDone 与 Stop。

| 负载 / 掩码 | 原生 ms | Hosted ms | Hosted CPU ms | 启动 | 运行 | 关闭 | Executor 进程数 |
|---|---:|---:|---:|---:|---:|---:|---:|
| shell / `c0` | 2.8 | 317.7 | 353.6 | 106.8 | 125.7 | 59.2 | 4 |
| sha256sum / `c0` | 105.4 | 308.0 | 303.3 | 111.7 | 147.5 | 25.0 | 2 |
| shell / `ff` | 12.1 | 787.7 | 1,084.3 | 195.3 | 413.3 | 121.3 | 4 |
| sha256sum / `ff` | 122.8 | 572.2 | 733.1 | 179.6 | 298.8 | 50.5 | 2 |
| shell / `80`（诊断） | 3.3 | 454.7 | 385.7 | 122.0 | 225.2 | 69.7 | 4 |
| sha256sum / `80`（诊断） | 106.5 | 338.5 | 302.1 | 122.9 | 157.5 | 32.2 | 2 |
| shell / `1`（诊断） | 5.7 | 1,040.6 | 955.9 | 321.4 | 465.6 | 191.9 | 4 |
| sha256sum / `1`（诊断） | 312.6 | 979.6 | 921.7 | 289.7 | 530.6 | 81.2 | 2 |

所有运行的输出、空 stderr、guest 退出码与全部角色回收均已核对。`ff` 允许调度到 A55，原生与 Hosted 都比 `c0` 慢，属于调度条件差异。

- 启动与关闭是独立驱动中 Go Sentry/Gofer 的成本；产品经 AMS Worker 出生，路径不同，本组不代表 APK 启动时间。
- 每个地址空间对应一个 Executor 进程。shell 的运行段包含 4 个子程序及其 Executor 出生，没有逐项计时，不能据短 shell 的倍数判断翻译代码慢了同样倍数。
- sha256sum 的运行段比原生整程序多约 42 ms，其中首次编译、syscall、缺页与 Executor 出生各占多少未分段。

## x64 普通程序

上表已给出同输入、同构建条件下的对照：x64 相对原版 Box64 为 fib 1.14 倍、workload 2.07 倍、binary-trees 1.97 倍；相对 A64 原生为 3.38、4.61、3.54 倍。x64 的正确性以原版 Box64 CTest 34/34（真机 Hosted，参考输出逐字节一致）与 shim 设备测试为据；x64 gVisor 256 项只作为主动诊断能力保留，不纳入验收。当前没有 APK 条件下的 x64 性能数据。

## 覆盖缺口

| 缺口 | 影响 |
|---|---|
| syscall 往返的逐段计时 | 现有分段来自采样比例，跨核传输未单独计量 |
| futex / pipe / socket / fork 同层 stress | 只覆盖了最轻的同步往返 |
| 端到端运行段的分段与 Executor 出生成本 | 整程序余量不能归因 |
| APK 端到端与资源占用 | release/debug APK 的 DBT 核、普通算法与单容器 PSS/RSS 已测；多容器、fork 密集与 x64rt 的占用、Arena 用量未测 |
| 短生命周期匿名映射 | ordered_map 一类每轮上百次 mmap/munmap 的负载在产品中慢一个数量级，成本在 Sentry 与跨核调度，未单独分段 |
| x64 的 APK 条件 | 普通程序与归因来自独立 Hosted 驱动；未测 APK 中 x64rt 的性能 |
| A64 出口查表与 CALLRET | binary-trees 的出口查表约占生成码时间 30%，多数是寄存器目标（RET、BR）；Box64 的 CALLRET（`BOX64_DYNAREC_CALLRET`，默认关闭）未实现——它借用宿主栈记录续点，而 A64 的硬件 SP 是 guest SP，需要每线程影子返回栈 |
| debug 构建矩阵 | 只有 release |
