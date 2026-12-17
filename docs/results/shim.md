# 普通程序的执行成本

[文档目录](../README.md) · [测量方法](../testing/performance.md) · [文件操作成本](filesystem.md) · [术语表](../guide/glossary.md)

在四个公开的单线程基准中，shim A64 的速度为原生的 0.63–0.96 倍，shim x64 为同机原版 Box64 的 0.98–1.34 倍：CoreMark 比 Box64 快 34%，SciMark2 快 2%，7-Zip 与 SQLite speedtest1 分别落后 2.2% 与 2.3%；A64 侧 CoreMark 与 SciMark2 分别达到原生的 92.2% 与 96.2%。在同一真机双核 A78 上，当前 `platform/asl` 与统一纯汇编互调层的单线程系统调用往返为 A64 `getpid` 0.75 µs（原生的 5.8 倍）、x64 `getpid` 0.74 µs（原版 Box64 的 4.4 倍，与 shim A64 持平）、x64 8 字节 `pipe` 往返 2.85 µs（3.0 倍，与 shim A64 的 2.75 µs 接近）、`stat(ENOENT)` 2.52 µs（4.8 倍），2 线程 `pipe` 乒乓往返 11.54 µs（1.33 倍）；x64 库调用中 `sin`（28.3 ns）快于原版 Box64（30.6 ns），`strlen` 21.4 ns（1.70 倍），64 元素 `qsort` 回调 42.1 µs（1.73 倍）。以上均为 release 独立 Hosted 路径的实测，不能代表完整 APK 的启动、内存占用或复杂混合服务。

```mermaid
flowchart TB
    S["同一份公开基准源码"] --> A["编译 A64 ELF"] & X["编译 x86_64 ELF"]
    A --> N["A64 原生直跑"] & SA["Sentry / decorfs<br/>→ shim A64"]
    X --> B["同机原版 Box64"] & SX["Sentry / decorfs<br/>→ xta64 → shim x64"]
    N & SA & B & SX --> V["核对程序自检与结果哈希一致后比较成绩"]
```

## 公开基准

条件：真机 Redmi 22101317C（SM4375，Android 14，内核 5.4.289），`c0`（CPU6、CPU7，两颗 2.02 GHz 的 A78），源码 `f5f9043f`，release（独立 Hosted 驱动与执行器，不是 APK）；输入、参数与方法见 [cpubench](../../tests/bench/cpubench/README.md)。

四个程序由同一份源码编成 A64 与 x86_64 glibc ELF。A64 原生与原版 Box64 在 adb shell 中直接运行，Box64 使用默认配置、不用磁盘翻译缓存；shim 两列每次从空 dataDir 开始。固定三轮，48 次运行全部退出 0 并通过各程序的自检，speedtest1 的结果哈希在四条路径、三轮之间一致。表中为三轮中位数。

| 基准（成绩） | A64 原生 | shim A64 | 原版 Box64 | shim x64 | shim A64 / 原生 | 原版 Box64 / 原生 | shim x64 / 原版 Box64 |
|---|---:|---:|---:|---:|---:|---:|---:|
| CoreMark（iterations/s） | 17677 | 16296 | 9056 | 12164 | 0.922 | 0.512 | 1.343 |
| SciMark2（Composite MFlops） | 1765 | 1698 | 1075 | 1092 | 0.962 | 0.609 | 1.016 |
| 7-Zip `b`（MIPS） | 3003 | 2610 | 2263 | 2214 | 0.869 | 0.754 | 0.978 |
| SQLite speedtest1（TOTAL 秒） | 5.28 | 8.38 | 10.86 | 11.12 | 0.630 | 0.487 | 0.977 |

后三列是速度比，大于 1 表示更快；speedtest1 的成绩是用时，按倒数折算。shim x64 对 A64 原生为 0.48–0.74 倍。

### PMU 成本归因与当前机制开销

条件：同上真机 Redmi 22101317C，`c0`（双核 A78），源码 `f5f9043f`，release（独立 Hosted）；按每组 3 个事件零复用运行 `simpleperf stat`（全进程树）并辅以 `simpleperf record -e cpu-cycles:u -f 4000` 热点采样（A64 原生与原版 Box64 对照来自同机同参数采集）。

| 负载 | 周期（相对对照） | 退休指令（相对对照） | 间接分支（相对对照） | L1I 填充（相对对照） | 采样主占比（用户态周期） |
|---|---:|---:|---:|---:|---|
| speedtest1 A64（对原生） | 17.56 G（1.65×） | 38.65 G（1.68×） | 1.25 G（1.85×） | 0.36 G（3.36×） | 生成码 89.5%，编译/运行时 5.0%，Sentry 自旋 4.1% |
| speedtest1 x64（对 Box64） | 24.29 G（1.11×） | 61.69 G（1.18×） | 1.77 G（1.13×） | 0.60 G（0.91×） | 生成码 81.6%，`shim_bridge` 7.4%，编译 5.3%，Sentry 自旋 4.1% |
| 7-Zip A64（对原生） | 28.19 G（1.20×） | 39.54 G（1.40×） | 0.46 G（3.44×） | 0.06 G（12.4×） | 生成码 94.5%，后端停顿占总周期 46%（4 MiB 字典与 322 M 分支误预测主导） |
| 7-Zip x64（对 Box64） | 32.53 G（1.08×） | 49.14 G（1.08×） | 0.30 G（1.58×） | 0.10 G（3.15×） | 生成码 95.0%，编译/运行时 1.8%，Sentry 自旋 2.6% |

speedtest1 A64 的主要剩余差距来自大代码足迹下的 L1I 缺失（3.36× 原生）与跨产物间接跳转/返回无硬件返回栈预测（1.85× 原生）；speedtest1 x64 的 L1I 填充（0.91×）与后端停顿（0.97×）均低于原版 Box64，剩余 2.3% 差距主要集中在 `shim_bridge` 跨 ISA 往返（占用户态周期 7.4%，其中返回侧 `LookupCache` 占 3.2%）。CoreMark 与 SciMark2 未单独做 PMU 采样。当前发射路径中可以逐条核对的开销如下：

| 机制 | 生成代码与条件 |
|---|---|
| 跨产物出口查表 | 常数目标 2 条（读出口槽、BR；含 A64/x64 PLT GOT 折叠与 x64 折叠 `INT3` 跨 ISA 出口槽），动态目标命中查找缓存 6–7 条，不中再两级查表；RET 另加弹栈，未命中另走冷路径，见[跳转表](../subsystems/execution/cache-and-coherence.md#原生分派跳转表与发布同步) |
| 基址影子与访存地址 | A64 直线段 `x16` 复用、驻留别名直访与循环体空闲 GPR 影子（至多 2 槽），x64 4 槽基址影子（`x29/x30` + 共享 `x25/x26`），见[基址影子](../subsystems/execution/codegen.md#基址影子) |
| 延迟标志发布 | 记录尚未发布时，用两条 STP 写回四个 64 位字；目标入口依赖该同步，见[恢复约定](../subsystems/execution/recovery.md#精确异常与恢复) |
| 普通寄存器 PUSH | 2 条：递减 x4，再 STR 到 `[X27, X4]`；CALL 另加返回地址常数。规则见[控制流与栈提交](../subsystems/execution/x64-frontend.md#区域扫描真实栈与地址检查)。Box64 的连续 PUSH2/STP 不能直接代替两次独立的 guest 故障提交 |
| 条件读取与立即数 ALU | 跨至多 8 条无冲突指令的非相邻标志融合（覆盖 `Jcc`、`CMOVcc`、`SETcc`）与死标志立即数直编，见[延迟标志与原生标志融合](../subsystems/execution/x64-frontend.md#延迟标志与原生标志融合)。任意入口仍按延迟记录按需求值 |

静态指令数与动态耗时不是同一指标；分析还须说明是否覆盖所有 ISA、产物和恢复点。

## 系统调用往返

### 单线程 A64 与 x64 往返

条件：同上真机 Redmi 22101317C（SM4375，Android 14），`c0`（双核 A78），源码 `03f11114`，release（独立 Hosted）；不经 libc 的静态程序分别连续执行 `getpid`（20 万次/pass）、`futex(EAGAIN)`（20 万次/pass）与 8 字节 `pipe` 往返（`write` + `read`，1 万次/pass），每轮 6 pass 弃首 pass 取中位数，交替执行 3 轮取中位数。

| 调用 | A64 原生 | shim A64 | shim A64 / 原生 | 原版 Box64 | shim x64 | shim x64 / 原版 Box64 |
|---|---:|---:|---:|---:|---:|---:|
| `getpid` | 0.130 µs | 0.752 µs | 5.8× | 0.168 µs | 0.742 µs | 4.4× |
| `futex(EAGAIN)` | 0.231 µs | 1.145 µs | 5.0× | 0.281 µs | 1.153 µs | 4.1× |
| `pipe` 8 B 往返 | 0.765 µs | 2.747 µs | 3.6× | 0.936 µs | 2.848 µs | 3.0× |

命中 77 项直通白名单的 x64 `SYSCALL` 直接在纯汇编 `interwork` 中校验并经 `platform/asl` 亲和门铃交 Sentry，在 x64 原地续跑而不经过 xta64 与 Box64 的 `EmuX64Syscall`，因此 `getpid`、`futex(EAGAIN)` 与 `pipe` 往返耗时与同机 shim A64 基本一致（`pipe` 中的 `read` 同时经无锁精确区间过滤，常规栈/堆缓冲不触发监视页误扫；见[统一纯汇编互调层](../subsystems/execution/x64-compat.md#统一纯汇编互调层interwork直通系统调用与反向回调)）。未在白名单内的状态型系统调用仍经纯汇编离场交 `EmuX64Syscall` 处理。

### 路径查找、多线程并发与跨线程往返（A64）

条件：同上真机 Redmi 22101317C（Android 14），源码 `1057761c`（release 独立 Hosted）；静态 A64 程序分别测 `stat(ENOENT)`（1 线程，10 万次/pass）、并发 `getpid`（1/2/4/8 线程，每线程 10 万次/pass，总墙钟时间除以总调用次数）与 2 线程双管道 1 字节乒乓往返（1 万次往返/pass），每轮 6 pass 弃首 pass 取中位数，交替 3 轮取中位数。`c0` 绑定双核 A78（4T/8T 对应 2×/4× 超订）；`ff` 为全部 8 核（2×A78 + 6×A55，未绑核），该列未在同一会话采集原生对照，按当前绝对成本呈现。

| 负载 | `c0` A64 原生 | `c0` shim A64 | `c0` 相对原生 | `ff` shim A64（绝对成本） |
|---|---:|---:|---:|---:|
| `stat(ENOENT)`（1T） | 0.524 µs | 2.519 µs | 4.8× | 3.804 µs |
| 并发 `getpid`（1T） | 0.140 µs | 0.735 µs | 5.2× | 0.995 µs |
| 并发 `getpid`（2T） | 0.070 µs | 0.787 µs | 11.3× | 0.862 µs |
| 并发 `getpid`（4T） | 0.069 µs | 0.806 µs | 11.8× | 0.647 µs |
| 并发 `getpid`（8T） | 0.054 µs | 0.787 µs | 14.5× | 0.670 µs |
| 2T `pipe` 乒乓往返 | 8.677 µs | 11.542 µs | 1.33× | 78.269 µs |

在双核 `c0` 上，并发 `getpid` 2T–8T 经 [协询等待集](../subsystems/kernel/asl-platform.md#进程模型池化与自适应轮询) 与单队列自旋维持在 0.79–0.81 µs/call；在 8 核 `ff` 下 4T/8T 进一步摊薄至 0.65–0.67 µs/call。`ff` 下 2T `pipe` 乒乓耗时高于 `c0`，主要反映大小核未绑核时的跨簇迁移与唤醒调度延迟。

## 库调用

条件：同上真机 Redmi 22101317C（SM4375，Android 14），`c0`（双核 A78），源码 `f5f9043f`，release（独立 Hosted）；同一组测试源码编译为 A64 与 x86_64 glibc 动态程序（`qsort` 每 pass 2 万次，其余每 pass 20 万次），每轮 6 pass 弃首 pass 取中位数，交替执行 3 轮取中位数；shim 列经 Hosted 运行，原版 Box64 与 A64 原生在 adb shell 中直接运行。

| 调用 | A64 原生 | 原版 Box64 | shim x64 | shim x64 / 原版 Box64 | 说明 |
|---|---:|---:|---:|---:|---|
| `strlen` | 5.85 ns | 12.6 ns | 21.4 ns | 1.70× | 整数参数简单 wrapper，经[直接调用](../subsystems/execution/x64-compat.md#直接调用缓存executionbridgecache)与跨 ISA 出口槽进入 A64 库 |
| `sin` | 10.1 ns | 30.6 ns | 28.3 ns | 0.92× | 浮点参数与返回值直接在 V0，快于同机原版 Box64 |
| `snprintf` | 85.7 ns | 122 ns | 330 ns | 2.70× | 可变参数，经纯汇编 `interwork` 离场/入场交 Box64 wrapper 处理 |
| `malloc` + `free` | 9.03 ns | 27.8 ns | 53.0 ns | 1.91× | 经直接调用缓存进入 A64 分配器 |
| `qsort`（64 元素比较回调） | 1.71 µs | 24.3 µs | 42.1 µs | 1.73× | Box64 `DynaCall` 经纯汇编 `EXECUTION_CALL` / `EXECUTION_CALLBACK_RETURN` 直通回调 x64 比较函数 |
| `getpid`（经 libc 包装） | 0.132 µs | 0.148 µs | 0.848 µs | 5.7× | 经简单 wrapper 调 A64 libc 再经 `platform/asl` 进入 Sentry |

直接调用缓存覆盖参数全部在寄存器中的简单 wrapper；可变参数等非简单 wrapper 走纯汇编 `interwork` 离场/入场与 Box64 wrapper 交互，A64→x64 反向回调（如 `qsort` 比较函数）经零侵入 `DynaCall` 拦截与纯汇编 `EXECUTION_CALL` / `EXECUTION_CALLBACK_RETURN` 通道直通执行（见[统一纯汇编互调层](../subsystems/execution/x64-compat.md#统一纯汇编互调层interwork直通系统调用与反向回调)）。

## 覆盖缺口

| 未完成的测量或限制 | 如何理解当前结论 |
|---|---|
| 当前 APK 的性能与内存 | 未重测；独立 Hosted 结果不能代替完整产品的启动、PSS 或 Employee 成本 |
| 系统调用分段计时与多核对照 | 已覆盖 A64/x64 常见系统调用、libc 库调用与 1T–8T 并发/乒乓总往返，但 Sentry、`platform/asl` 与 `shim` 内部各段未分别计时，8 核 `ff` 尚缺同会话原生对照 |
| 公开基准的全进程成本归因 | 已在 `f5f9043f` 上完成 `speedtest1` 与 `7-Zip` 的零复用 `simpleperf stat` 与用户态周期采样（见[PMU 成本归因与当前机制开销](#pmu-成本归因与当前机制开销)）；CoreMark 与 SciMark2 未做同等采样，静态指令数不能换算为动态耗时占比 |
| SciMark2 的结果正确性 | 程序不校验计算结果，只核对五个核都完成 |
| JIT 负载 | LuaJIT 这类自己生成代码的程序只用于检查 JIT 路径有没有严重问题，不计入本页结论，见[测量方法](../testing/performance.md#条件) |
| 更多普通程序与复杂服务负载 | 四个单线程计算基准与系统调用微基准不能覆盖 shell、编译器、长期服务、fork 密集或映射密集工作负载 |

文件程序的当前完整时间与 CPU 采样见[文件操作成本](filesystem.md)。正确性通过集合另见[验收结果](acceptance.md)，不能由性能样本推导。
