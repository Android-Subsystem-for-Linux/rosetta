# 普通程序的执行成本

[文档目录](../README.md) · [测量方法](../testing/performance.md) · [文件操作成本](filesystem.md) · [术语表](../guide/glossary.md)

在四个公开的单线程基准中，shim A64 的速度为原生的 0.63–0.94 倍，shim x64 为同机原版 Box64 的 0.95–1.31 倍：CoreMark 比 Box64 快 31%，SciMark2 快 2%，7-Zip 与 SQLite speedtest1 仍慢 5% 与 3%。在同一真机双核 A78 上，当前 `platform/asl` 的单线程系统调用往返为 A64 `getpid` 0.74 µs（原生的 5.7 倍）、x64 `getpid` 1.08 µs（原版 Box64 的 6.4 倍）、A64 8 字节 `pipe` 往返 2.76 µs（3.6 倍）、`stat(ENOENT)` 2.52 µs（4.8 倍），2 线程 `pipe` 乒乓往返 11.54 µs（1.33 倍）。以上均为 release 独立 Hosted 路径的实测，不能代表完整 APK 的启动、内存占用或复杂混合服务。

```mermaid
flowchart TB
    S["同一份公开基准源码"] --> A["编译 A64 ELF"] & X["编译 x86_64 ELF"]
    A --> N["A64 原生直跑"] & SA["Sentry / decorfs<br/>→ shim A64"]
    X --> B["同机原版 Box64"] & SX["Sentry / decorfs<br/>→ xta64 → shim x64"]
    N & SA & B & SX --> V["核对程序自检与结果哈希一致后比较成绩"]
```

## 公开基准

条件：真机 Redmi 22101317C（SM4375，Android 14，内核 5.4.289），`c0`（CPU6、CPU7，两颗 2.02 GHz 的 A78），源码 `1057761c`，release（独立 Hosted 驱动与执行器，不是 APK）；输入、参数与方法见 [cpubench](../../tests/bench/cpubench/README.md)。

四个程序由同一份源码编成 A64 与 x86_64 glibc ELF。A64 原生与原版 Box64 在 adb shell 中直接运行，Box64 使用默认配置、不用磁盘翻译缓存；shim 两列每次从空 dataDir 开始。固定三轮，48 次运行全部退出 0 并通过各程序的自检，speedtest1 的结果哈希在四条路径、三轮之间一致。表中为三轮中位数。

| 基准（成绩） | A64 原生 | shim A64 | 原版 Box64 | shim x64 | shim A64 / 原生 | 原版 Box64 / 原生 | shim x64 / 原版 Box64 |
|---|---:|---:|---:|---:|---:|---:|---:|
| CoreMark（iterations/s） | 17806 | 15067 | 9133 | 11941 | 0.85 | 0.51 | 1.31 |
| SciMark2（Composite MFlops） | 1766 | 1663 | 1075 | 1099 | 0.94 | 0.61 | 1.02 |
| 7-Zip `b`（MIPS） | 3067 | 2637 | 2305 | 2184 | 0.86 | 0.75 | 0.95 |
| SQLite speedtest1（TOTAL 秒） | 5.20 | 8.27 | 10.71 | 11.09 | 0.63 | 0.49 | 0.97 |

后三列是速度比，大于 1 表示更快；speedtest1 的成绩是用时，按倒数折算。shim x64 对 A64 原生为 0.47–0.71 倍。

### 历史采样归因与当前机制开销

以下 simpleperf 计数与采样属于历史基线（源码 `8b23052`，早于上表 `1057761c` 公开基准产物），当前产物的构成已经改变（例如 x64 的 PLT 与 bridge 条目已在编译期折叠，见[折叠的 guest 数据](../subsystems/execution/cache-and-coherence.md#折叠的-guest-数据)）。SQLite speedtest1 在 `8b23052` 下用 simpleperf 计数（全进程树，同一组事件）：shim A64 的周期是 A64 原生的 1.66 倍、退休指令 1.79 倍；shim x64 对原版 Box64 为 1.27 倍与 1.36 倍。按退休指令采样 shim A64（带发射物的构建，采样本身使 Rust 侧占比偏高），跨产物出口约占全部退休指令的 18%，其中 PLT 的 `br x17`（目标在 Frame）约 4.5%、VDBE 的分派跳转约 5%、函数返回约 4%；访存的窗口加法约 10%。其余三个基准尚未做同样的采样。不能从几个程序的成绩差直接分配成本，也不能把旧产物的计数当作当前产物的精确构成。当前发射路径中可以逐条核对的开销如下：

| 机制 | 生成代码与条件 |
|---|---|
| 跨产物出口查表 | 常数目标 2 条（读出口槽、BR），动态目标命中查找缓存 7 条，不中再两级查表；RET 另加弹栈，未命中另走冷路径，见[跳转表](../subsystems/execution/cache-and-coherence.md#原生分派跳转表与发布同步) |
| 延迟标志发布 | 记录尚未发布时，用两条 STP 写回四个 64 位字；目标入口依赖该同步，见[恢复约定](../subsystems/execution/recovery.md#精确异常与恢复) |
| 普通寄存器 PUSH | 2 条：递减 x4，再 STR 到 `[X27, X4]`；CALL 另加返回地址常数。规则见[控制流与栈提交](../subsystems/execution/x64-frontend.md#区域扫描真实栈与地址检查)。Box64 的连续 PUSH2/STP 不能直接代替两次独立的 guest 故障提交 |
| 条件读取 | 紧邻 CMP/TEST 且 NZCV 来源已知时走直接条件分支；之后标志已死时比较不写延迟记录，见[延迟标志与原生标志融合](../subsystems/execution/x64-frontend.md#延迟标志与原生标志融合)。任意入口需要按延迟记录求值，静态分派树包含未执行的分支 |

静态指令数与动态耗时不是同一指标；分析还须说明是否覆盖所有 ISA、产物和恢复点。

## 系统调用往返

### 单线程 A64 与 x64 往返

条件：同上真机 Redmi 22101317C（SM4375，Android 14），`c0`（双核 A78），源码 `1057761c`，release（独立 Hosted）；不经 libc 的静态程序分别连续执行 `getpid`（20 万次/pass）、`futex(EAGAIN)`（20 万次/pass）与 8 字节 `pipe` 往返（`write` + `read`，1 万次/pass），每轮 6 pass 弃首 pass 取中位数，交替执行 3 轮取中位数。

| 调用 | A64 原生 | shim A64 | shim A64 / 原生 | 原版 Box64 | shim x64 | shim x64 / 原版 Box64 |
|---|---:|---:|---:|---:|---:|---:|
| `getpid` | 0.130 µs | 0.738 µs | 5.7× | 0.169 µs | 1.080 µs | 6.4× |
| `futex(EAGAIN)` | 0.232 µs | 1.121 µs | 4.8× | 0.283 µs | 1.489 µs | 5.3× |
| `pipe` 8 B 往返 | 0.756 µs | 2.756 µs | 3.6× | 0.924 µs | 5.760 µs | 6.2× |

shim x64 的 `getpid` 与 `futex(EAGAIN)` 比同机 shim A64 多 0.34–0.37 µs，`pipe` 往返（两次系统调用）多 3.00 µs：每次 x64 `SYSCALL` 都从 enter 返回 xta64，经 Box64 的 `EmuX64Syscall` 发出 A64 系统调用，再调用 enter 回到 x64（见 [xta64 的执行循环](../subsystems/execution/x64-compat.md#xta64-执行循环与信号同步)）。

### 路径查找、多线程并发与跨线程往返（A64）

条件：同上真机与源码 `1057761c`（release 独立 Hosted）；静态 A64 程序分别测 `stat(ENOENT)`（1 线程，10 万次/pass）、并发 `getpid`（1/2/4/8 线程，每线程 10 万次/pass，总墙钟时间除以总调用次数）与 2 线程双管道 1 字节乒乓往返（1 万次往返/pass），每轮 6 pass 弃首 pass 取中位数，交替 3 轮取中位数。`c0` 绑定双核 A78（4T/8T 对应 2×/4× 超订）；`ff` 为全部 8 核（2×A78 + 6×A55，未绑核），该列未在同一会话采集原生对照，按当前绝对成本呈现。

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

条件：同机 Redmi 22101317C（`c0`，release 独立 Hosted），保留自历史基线 `79099d3`（原 `systrap` 平台），尚未在 `platform/asl` 上重测。同一份静态链接 A64 程序与它的 x86_64 版本各调用 20 万次；shim 列经 Hosted 运行，原版 Box64 与 A64 原生在 adb shell 中直接运行。

| 调用 | A64 原生 | 原版 Box64 | shim x64 | 说明 |
|---|---:|---:|---:|---|
| `strlen` | 4.7 ns | 12.8 ns | 41 ns | 只有整数参数的 wrapper，经[直接调用](../subsystems/execution/x64-compat.md#直接调用缓存executionbridgecache)进入 A64 库 |
| `sin` | 22.1 ns | 29.5 ns | 48.7 ns | 浮点参数与返回值直接在 V0 |
| `snprintf` | 92.9 ns | 131 ns | 620 ns | 可变参数，由 Box64 的 wrapper 处理 |
| `malloc` + `free` | 9.1 ns | 29.6 ns | 89 ns | |
| `qsort`，64 个元素的比较回调 | 1.68 µs | 24.0 µs | 163 µs | 每次比较都是 x64 回调 A64 比较函数，再回到 x64 |
| `getpid` | 0.135 µs | 0.147 µs | 1.96 µs | 经 libc 包装，属于 `79099d3` 历史基线 |

可变参数与回调仍要经过 x64 现场与 A64 现场之间的切换：每次约 0.3 µs，比原版 Box64 的 `call_n` 多。直接调用缓存只覆盖参数全部在寄存器中的 wrapper。

## 覆盖缺口

| 未完成的测量或限制 | 如何理解当前结论 |
|---|---|
| 当前 APK 的性能与内存 | 未重测；独立 Hosted 结果不能代替完整产品的启动、PSS 或 Worker 成本 |
| 系统调用分段计时与库调用重测 | 已覆盖 A64/x64 常见系统调用与 1T–8T 并发/乒乓总往返，但 Sentry、`platform/asl` 与 `shim` 内部各段未分别计时，8 核 `ff` 尚缺同会话原生对照，libc `库调用` 尚未在 `platform/asl` 上重测 |
| 公开基准的全进程成本归因 | 只有 speedtest1 在较早的源码 `8b23052` 上做了计数与按指令采样（见[历史采样归因与当前机制开销](#历史采样归因与当前机制开销)），当前产物没有重新采样；静态指令数不能换算为动态耗时占比。shim A64 在 speedtest1 上为原生的 0.63 倍，此前定位的两大项是跨产物出口与访存的窗口加法 |
| SciMark2 的结果正确性 | 程序不校验计算结果，只核对五个核都完成 |
| JIT 负载 | LuaJIT 这类自己生成代码的程序只用于检查 JIT 路径有没有严重问题，不计入本页结论，见[测量方法](../testing/performance.md#条件) |
| 更多普通程序与复杂服务负载 | 四个单线程计算基准与系统调用微基准不能覆盖 shell、编译器、长期服务、fork 密集或映射密集工作负载 |

文件程序的当前完整时间与 CPU 采样见[文件操作成本](filesystem.md)。正确性通过集合另见[验收结果](acceptance.md)，不能由性能样本推导。
