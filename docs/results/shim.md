# 普通程序的执行成本

[文档目录](../README.md) · [测量方法](../testing/performance.md) · [文件操作成本](filesystem.md) · [术语表](../guide/glossary.md)

在四个公开的单线程基准中，shim A64 的速度为原生的 0.63–0.90 倍，shim x64 为同机原版 Box64 的 0.94–1.31 倍：CoreMark 比 Box64 快 31%，SciMark2 与 Box64 持平，7-Zip 与 SQLite speedtest1 仍慢 5% 与 6%。这是 release 独立 Hosted 路径上程序自报的计算成绩，不能代表 APK 启动、多线程或系统调用密集的程序。

```mermaid
flowchart TB
    S["同一份公开基准源码"] --> A["编译 A64 ELF"] & X["编译 x86_64 ELF"]
    A --> N["A64 原生直跑"] & SA["Sentry / decorfs<br/>→ shim A64"]
    X --> B["同机原版 Box64"] & SX["Sentry / decorfs<br/>→ xta64 → shim x64"]
    N & SA & B & SX --> V["核对程序自检与结果哈希一致后比较成绩"]
```

## 公开基准

条件：真机 YAL-AL10（Kirin 980，Android 10，内核 4.14），`c0`（CPU6、CPU7，两颗 2.6 GHz 的 A76），源码 `d51f260`，release（独立 Hosted 驱动与执行器，不是 APK）；输入、参数与方法见 [cpubench](../../tests/bench/cpubench/README.md)。

四个程序由同一份源码编成 A64 与 x86_64 glibc ELF。A64 原生与原版 Box64 在 adb shell 中直接运行，Box64 使用默认配置、不用磁盘翻译缓存；shim 两列每次从空 dataDir 开始。固定三轮，48 次运行全部退出 0 并通过各程序的自检，speedtest1 的结果哈希在四条路径、三轮之间一致。表中为三轮中位数。

| 基准（成绩） | A64 原生 | shim A64 | 原版 Box64 | shim x64 | shim A64 / 原生 | 原版 Box64 / 原生 | shim x64 / 原版 Box64 |
|---|---:|---:|---:|---:|---:|---:|---:|
| CoreMark（iterations/s） | 17755 | 15355 | 9131 | 11972 | 0.86 | 0.51 | 1.31 |
| SciMark2（Composite MFlops） | 2006 | 1812 | 1208 | 1200 | 0.90 | 0.60 | 0.99 |
| 7-Zip `b`（MIPS） | 3684 | 3228 | 2779 | 2650 | 0.88 | 0.75 | 0.95 |
| SQLite speedtest1（TOTAL 秒） | 4.71 | 7.51 | 8.96 | 9.58 | 0.63 | 0.53 | 0.94 |

后三列是速度比，大于 1 表示更快；speedtest1 的成绩是用时，按倒数折算。shim x64 对 A64 原生为 0.49–0.72 倍。

### 历史采样归因与当前机制开销

以下 simpleperf 计数与采样属于历史基线（源码 `8b23052`，早于上表 `d51f260` 公开基准产物），当前产物的构成已经改变（例如 x64 的 PLT 与 bridge 条目已在编译期折叠，见[折叠的 guest 数据](../subsystems/execution/cache-and-coherence.md#折叠的-guest-数据)）。SQLite speedtest1 在 `8b23052` 下用 simpleperf 计数（全进程树，同一组事件）：shim A64 的周期是 A64 原生的 1.66 倍、退休指令 1.79 倍；shim x64 对原版 Box64 为 1.27 倍与 1.36 倍。按退休指令采样 shim A64（带发射物的构建，采样本身使 Rust 侧占比偏高），跨产物出口约占全部退休指令的 18%，其中 PLT 的 `br x17`（目标在 Frame）约 4.5%、VDBE 的分派跳转约 5%、函数返回约 4%；访存的窗口加法约 10%。其余三个基准尚未做同样的采样。不能从几个程序的成绩差直接分配成本，也不能把旧产物的计数当作当前产物的精确构成。当前发射路径中可以逐条核对的开销如下：

| 机制 | 生成代码与条件 |
|---|---|
| 跨产物出口查表 | 常数目标 2 条（读出口槽、BR），动态目标命中查找缓存 7 条，不中再两级查表；RET 另加弹栈，未命中另走冷路径，见[跳转表](../subsystems/execution/cache-and-coherence.md#原生分派跳转表与发布同步) |
| 延迟标志发布 | 记录尚未发布时，用两条 STP 写回四个 64 位字；目标入口依赖该同步，见[恢复约定](../subsystems/execution/recovery.md#精确异常与恢复) |
| 普通寄存器 PUSH | 2 条：递减 x4，再 STR 到 `[X27, X4]`；CALL 另加返回地址常数。规则见[控制流与栈提交](../subsystems/execution/x64-frontend.md#区域扫描真实栈与地址检查)。Box64 的连续 PUSH2/STP 不能直接代替两次独立的 guest 故障提交 |
| 条件读取 | 紧邻 CMP/TEST 且 NZCV 来源已知时走直接条件分支；之后标志已死时比较不写延迟记录，见[延迟标志与原生标志融合](../subsystems/execution/x64-frontend.md#延迟标志与原生标志融合)。任意入口需要按延迟记录求值，静态分派树包含未执行的分支 |

静态指令数与动态耗时不是同一指标；分析还须说明是否覆盖所有 ISA、产物和恢复点。

## 系统调用往返

不经 libc 的静态程序每轮连续执行 20 万次 `getpid` 取单次平均，丢弃首轮，取后五轮中位数，各三次执行取中位数。条件：真机 `951bc1ce0622`，`c0`（两颗 A78），release（独立 Hosted）；与上节不是同一设备。A64 两行来自当前 `platform/asl`（`d145ce73` 叠加 `shim` 入场/离场内循环优化，同会话 `a64bench syscall-null`）；x64 两行保留自同机较早版本 `79099d3`（原 `systrap` 平台），尚未在 `platform/asl` 上重测。

| 路径 | 单次 getpid | 口径 |
|---|---:|---|
| A64 原生 | 0.132 µs | 当前 `platform/asl` 同会话对照 |
| shim A64 | 0.742 µs | 当前 `platform/asl` + `shim` |
| 原版 Box64 | 0.168 µs | 历史基线 `79099d3`（宿主内核） |
| shim x64（xta64） | 2.13 µs | 历史基线 `79099d3`（原 `systrap`） |

在 `79099d3` 历史基线中，shim x64 比同版本 shim A64（1.73 µs）多约 0.40 µs：每次 SYSCALL 都从 enter 返回 xta64，经 Box64 的 `EmuX64Syscall` 发出 A64 系统调用，再调用 enter 回到 x64（见 [xta64 的执行循环](../subsystems/execution/x64-compat.md#xta64-执行循环与信号同步)）。其中 x87/MMX 状态的导入导出约 20 ns（以去掉转换的构建对照测得），其余未逐项归因。

## 库调用

同一份静态链接 A64 程序与它的 x86_64 版本各调用 20 万次，条件与上节 `79099d3` 历史基线相同（真机 `951bc1ce0622`，`c0`，release 独立 Hosted）。shim 两列经 Hosted 运行，原版 Box64 与 A64 原生在 adb shell 中直接运行。

| 调用 | A64 原生 | 原版 Box64 | shim x64 | 说明 |
|---|---:|---:|---:|---|
| `strlen` | 4.7 ns | 12.8 ns | 41 ns | 只有整数参数的 wrapper，经[直接调用](../subsystems/execution/x64-compat.md#直接调用缓存executionbridgecache)进入 A64 库 |
| `sin` | 22.1 ns | 29.5 ns | 48.7 ns | 浮点参数与返回值直接在 V0 |
| `snprintf` | 92.9 ns | 131 ns | 620 ns | 可变参数，由 Box64 的 wrapper 处理 |
| `malloc` + `free` | 9.1 ns | 29.6 ns | 89 ns | |
| `qsort`，64 个元素的比较回调 | 1.68 µs | 24.0 µs | 163 µs | 每次比较都是 x64 回调 A64 比较函数，再回到 x64 |
| `getpid` | 0.135 µs | 0.147 µs | 1.96 µs | 经 libc 包装，比上一节不经 libc 的 2.13 µs 多一次 wrapper 往返 |

可变参数与回调仍要经过 x64 现场与 A64 现场之间的切换：每次约 0.3 µs，比原版 Box64 的 `call_n` 多。直接调用缓存只覆盖参数全部在寄存器中的 wrapper。

## 覆盖缺口

| 未完成的测量或限制 | 如何理解当前结论 |
|---|---|
| 当前 APK 的性能与内存 | 未重测；独立 Hosted 结果不能代替完整产品的启动、PSS 或 Worker 成本 |
| 当前产物的 DBT 微基准与 syscall 分段 | 只测了 A64 `getpid` 往返总时间；Sentry、`platform/asl` 与 `shim` 切换各段未分别计时，x64 `getpid` 与库调用尚未在 `platform/asl` 上重测 |
| 公开基准的全进程成本归因 | 只有 speedtest1 在较早的源码 `8b23052` 上做了计数与按指令采样（见[历史采样归因与当前机制开销](#历史采样归因与当前机制开销)），当前产物没有重新采样；静态指令数不能换算为动态耗时占比。shim A64 在 speedtest1 上为原生的 0.63 倍，此前定位的两大项是跨产物出口与访存的窗口加法 |
| SciMark2 的结果正确性 | 程序不校验计算结果，只核对五个核都完成 |
| JIT 负载 | LuaJIT 这类自己生成代码的程序只用于检查 JIT 路径有没有严重问题，不计入本页结论，见[测量方法](../testing/performance.md#条件) |
| 更多普通程序与并发负载 | 四个单线程计算基准不能覆盖 shell、编译器、长期服务、多线程、fork 密集或映射密集工作负载 |

文件程序的当前完整时间与 CPU 采样见[文件操作成本](filesystem.md)。正确性通过集合另见[验收结果](acceptance.md)，不能由性能样本推导。
