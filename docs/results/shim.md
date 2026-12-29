# 普通程序的执行成本

[文档目录](../README.md) · [测量方法](../testing/performance.md) · [执行引擎概览](../subsystems/execution/overview.md) · [文件操作成本](filesystem.md) · [术语表](../guide/glossary.md)

**以下均为真机双核 Cortex-A78 上 release 独立 Hosted 路径实测，衡量 `shim` 与 `platform/asl` 的指令翻译、系统调用与库调用成本，不代表完整 APK 的启动或内存占用。**

- **公开计算基准（4 项单线程）**：shim A64 为原生 A64 的 **0.63–0.96×**（CoreMark **92.2%**、SciMark2 **96.2%**）；shim x64 为同机原版 Box64 的 **0.98–1.34×**（CoreMark 快 **34%**、SciMark2 快 **2%**，7-Zip 与 SQLite speedtest1 分别差 2.2% 与 2.3%）。
- **系统调用往返**：单线程 A64 `getpid` **0.75 µs**（原生 5.8×）、x64 `getpid` **0.74 µs**（原版 Box64 4.4×，与 shim A64 持平）、x64 8 B `pipe` 往返 **2.85 µs**（3.0×）、`stat(ENOENT)` **2.52 µs**（4.8×）、2 线程 `pipe` 乒乓往返 **11.54 µs**（1.33×）。
- **x64 库调用**：`sin` **28.3 ns**（快于原版 Box64 的 30.6 ns），`strlen` **21.4 ns**（1.70×），64 元素 `qsort` 回调 **42.1 µs**（1.73×）。

```mermaid
flowchart TB
    S["同一份公开基准源码"] --> A["A64 ELF"] & X["x86_64 ELF"]
    A --> N["A64 原生直跑"] & SA["Sentry + decorfs → shim A64"]
    X --> B["同机原版 Box64"] & SX["Sentry + decorfs → xta64 → shim x64"]
    N & SA & B & SX --> V["自检与结果哈希一致后比较三轮中位数"]
```

---

## 公开基准

条件：Redmi 22101317C（SM4375，Android 14，内核 5.4.289），`c0`（双核 Cortex-A78 @ 2.02 GHz），源码 `f5f9043f`，release 独立 Hosted 驱动；输入与协议见 [cpubench](../../tests/bench/cpu/README.md)。A64 原生与原版 Box64（默认配置、无磁盘缓存）在 adb shell 直跑；shim 两列每轮从空 dataDir 起跑；3 轮共 48 次全部退出 0 且 `speedtest1` 结果哈希一致，取中位数。

| 基准（口径） | A64 原生 | shim A64 | 原版 Box64 | shim x64 | shim A64 / 原生 | 原版 Box64 / 原生 | shim x64 / Box64 |
|---|---:|---:|---:|---:|---:|---:|---:|
| CoreMark（iterations/s ↑） | 17,677 | **16,296** | 9,056 | **12,164** | **0.922** | 0.512 | **1.343** |
| SciMark2（MFlops ↑） | 1,765 | **1,698** | 1,075 | **1,092** | **0.962** | 0.609 | **1.016** |
| 7-Zip `b`（MIPS ↑） | 3,003 | **2,610** | 2,263 | **2,214** | **0.869** | 0.754 | **0.978** |
| SQLite `speedtest1`（秒 ↓） | 5.28 | **8.38** | 10.86 | **11.12** | **0.630** | 0.487 | **0.977** |

速度比大于 1 表示更快（`speedtest1` 按用时倒数折算）；shim x64 相对 A64 原生为 **0.48–0.74×**。

---

## 系统调用往返

### 单线程 A64 与 x64 往返

条件：同机 `c0`（双核 A78），源码 `03f11114`，release 独立 Hosted；无 libc 静态程序测 `getpid`（20 万次/pass）、`futex(EAGAIN)`（20 万次/pass）与 8 B `pipe` 往返（1 万次/pass），每轮 6 pass 弃首 pass 取中位数，交替 3 轮取中位数。

| 调用 | A64 原生 | shim A64 | shim A64 / 原生 | 原版 Box64 | shim x64 | shim x64 / Box64 |
|---|---:|---:|---:|---:|---:|---:|
| `getpid` | 0.130 µs | **0.752 µs** | 5.8× | 0.168 µs | **0.742 µs** | 4.4× |
| `futex(EAGAIN)` | 0.231 µs | **1.145 µs** | 5.0× | 0.281 µs | **1.153 µs** | 4.1× |
| `pipe` 8 B 往返 | 0.765 µs | **2.747 µs** | 3.6× | 0.936 µs | **2.848 µs** | 3.0× |

命中 77 项直通白名单的 x64 `SYSCALL` 经纯汇编 `interwork` 直达 `platform/asl` 亲和门铃并在 x64 原地续跑，因此与同机 shim A64 持平；详见[统一纯汇编互调层](../subsystems/execution/x64-compat.md)。

### 路径查找与多线程并发（A64）

条件：同机，源码 `1057761c`，release 独立 Hosted；静态 A64 程序测 `stat(ENOENT)`（1T，10 万次/pass）、并发 `getpid`（1T–8T，每线程 10 万次/pass，总墙钟除以总调用数）与 2T 1 B 双管道乒乓（1 万次/pass），3 轮中位数。`ff` 为全 8 核未绑核绝对成本（同会话无原生对照）。

| 负载 | `c0` A64 原生 | `c0` shim A64 | `c0` 相对原生 | `ff` shim A64（绝对成本） |
|---|---:|---:|---:|---:|
| `stat(ENOENT)`（1T） | 0.524 µs | **2.519 µs** | 4.8× | 3.804 µs |
| 并发 `getpid`（1T / 2T / 4T / 8T） | 0.140 / 0.070 / 0.069 / 0.054 µs | **0.735 / 0.787 / 0.806 / 0.787 µs** | 5.2× / 11.3× / 11.8× / 14.5× | 0.995 / 0.862 / 0.647 / 0.670 µs |
| 2T `pipe` 乒乓往返 | 8.677 µs | **11.542 µs** | 1.33× | 78.269 µs |

双核 `c0` 下 2T–8T 并发 `getpid` 经自适应轮询与单队列自旋稳定在 0.79–0.81 µs/call；8 核 `ff` 下 4T/8T 摊薄至 0.65–0.67 µs/call，2T 乒乓变慢主要来自大小核未绑核时的跨簇唤醒延迟。

---

## 库调用

条件：同机 `c0`（双核 A78），源码 `f5f9043f`，release 独立 Hosted；glibc 动态程序测 20 万次/pass（`qsort` 2 万次/pass），3 轮中位数。

| 调用 | A64 原生 | 原版 Box64 | shim x64 | shim x64 / Box64 | 通路说明 |
|---|---:|---:|---:|---:|---|
| `strlen` | 5.85 ns | 12.6 ns | **21.4 ns** | 1.70× | 简单 wrapper，经 `ExecutionBridgeCache` 跨 ISA 直调 |
| `sin` | 10.1 ns | 30.6 ns | **28.3 ns** | **0.92×** | 浮点参数与返回值直走 `V0`，快于原版 Box64 |
| `snprintf` | 85.7 ns | 122 ns | **330 ns** | 2.70× | 可变参数，经 `interwork` 离场交 Box64 wrapper |
| `malloc` + `free` | 9.03 ns | 27.8 ns | **53.0 ns** | 1.91× | 经直接调用缓存进 A64 分配器 |
| `qsort`（64 元素回调） | 1.71 µs | 24.3 µs | **42.1 µs** | 1.73× | `DynaCall` 经纯汇编反向回调通道直入 x64 比较函数 |
| `getpid`（libc 包装） | 0.132 µs | 0.148 µs | **0.848 µs** | 5.7× | 经简单 wrapper 调 A64 libc 再经 `platform/asl` 进 Sentry |

---

## PMU 成本归因与当前机制开销

条件：同机 `c0`（双核 A78），源码 `f5f9043f`，release 独立 Hosted；每组 3 事件零复用 `simpleperf stat` + `simpleperf record -e cpu-cycles:u -f 4000`。

| 负载 | 周期（相对对照） | 退休指令（相对对照） | 间接分支（相对对照） | L1I 填充（相对对照） | 用户态周期主占比 |
|---|---:|---:|---:|---:|---|
| `speedtest1` A64（对原生） | 17.56 G（1.65×） | 38.65 G（1.68×） | 1.25 G（1.85×） | 0.36 G（3.36×） | 生成码 89.5%，编译/运行时 5.0%，Sentry 自旋 4.1% |
| `speedtest1` x64（对 Box64） | 24.29 G（1.11×） | 61.69 G（1.18×） | 1.77 G（1.13×） | 0.60 G（0.91×） | 生成码 81.6%，`shim_bridge` 7.4%，编译 5.3%，Sentry 自旋 4.1% |
| `7-Zip` A64（对原生） | 28.19 G（1.20×） | 39.54 G（1.40×） | 0.46 G（3.44×） | 0.06 G（12.4×） | 生成码 94.5%，后端停顿占 46%（4 MiB 字典与分支误预测主导） |
| `7-Zip` x64（对 Box64） | 32.53 G（1.08×） | 49.14 G（1.08×） | 0.30 G（1.58×） | 0.10 G（3.15×） | 生成码 95.0%，编译/运行时 1.8%，Sentry 自旋 2.6% |

- **`speedtest1` A64** 剩余差距主要由大代码足迹 L1I 缺失（3.36×）与跨产物间接跳转/返回缺乏硬件返回栈预测（1.85×）造成；**`speedtest1` x64** 的 L1I 填充（0.91×）与后端停顿（0.97×）均低于原版 Box64，剩余 2.3% 差距集中在 `shim_bridge` 跨 ISA 往返（7.4%，其中返回侧 `LookupCache` 占 3.2%）。
- 主要生成码机制详见各专题：跨产物出口槽与跳转表（[缓存与一致性](../subsystems/execution/cache-and-coherence.md)）、基址影子（[代码生成](../subsystems/execution/codegen.md)）、延迟标志发布（[故障恢复](../subsystems/execution/recovery.md)）与非相邻标志融合（[x86/x64 前端](../subsystems/execution/x64-frontend.md)）。

---

## 覆盖缺口

| 未覆盖项 | 结论边界 |
|---|---|
| 完整 APK 启动与内存 | 以上均为独立 Hosted 路径实测，不代替完整 APK 启动、PSS 或 Employee 生命周期成本 |
| 系统调用分段与 8 核对照 | 未拆分 Sentry、`platform/asl` 与 `shim` 各自段耗时；8 核 `ff` 尚缺同会话原生对照 |
| CoreMark / SciMark2 PMU | 仅 `speedtest1` 与 `7-Zip` 完成了零复用 PMU 采样；SciMark2 只核对五核完成、不校验数值哈希 |
| 16 KiB 宿主页真机性能 | 16 KiB 宿主页目前仅完成模拟器功能闭环，真机 Soft-MMU 性能对照尚待 16 KiB 物理设备补测 |
| 复杂混合负载与自生成 JIT | 单线程计算与微基准不覆盖编译器、shell、fork/映射密集服务；LuaJIT 等仅用于异常检查 |
