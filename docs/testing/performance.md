# 性能测量方法

[文档目录](../README.md) · [shim 分层成本](../results/shim.md) · [测试](overview.md) · [术语表](../guide/glossary.md)

**优化先回答当前产物的时间花在哪里，再用同层对照解释原因；局部候选隔离验证，最后以完整程序和功能回归验收。**

```mermaid
flowchart TB
    B["1. 建立当前产物与原生基准对照"] --> P["2. 分段计时、硬件采样并标明覆盖缺口"]
    P --> H["3. 定位瓶颈并提出可检验归因"]
    H --> E["4. 同层受控实验验证候选方案"]
    E --> A["5. 完整普通程序、资源占用与正确性验收"]
```

## 优化分析的必需证据

| 证据 | 必须回答的问题 |
|---|---|
| 当前完整对照 | 哪个设备、产物、debug/release、输入、原生路径、缓存与调度条件？完整耗时、重复样本与波动是多少？ |
| 成本与覆盖 | 生成代码、翻译准备、发布、源码/映射/缓存维护、辅助线程各花多少 CPU？墙钟分段测到哪里？采样丢样、符号覆盖与未知占比是多少？ |
| 工作量与重复原因 | 成本来自处理量大、单次处理贵，还是重复次数多？主导操作的输入量、次数与单次成本各是多少？ |
| 可检验的原因 | 哪条代码路径或数据结构造成成本？给出能区分竞争解释的计数或受控实验；热点函数名只能定位调查方向。 |
| 候选与验收 | 候选针对哪项成本、理论覆盖上限与实际 A/B 变化是多少？正确性、冷启动、稳态、空间与完整程序是否回退？ |

未取得的部分明确标为“未测量”。CPU 时间与墙钟时间分别记账，辅助线程的 CPU 秒不能直接相加当作用户等待时间。

## 分层

| 层次 | 入口与输入范围 | 能回答的问题 | 结果页 |
|---|---|---|---|
| **DBT 计算** | 同一 ELF 与输入，原生与 shim 交替运行（`//tests/device -- cpubench` 经独立 Hosted `opt`；固定指令核经完整容器），计算区间无 syscall。 | 翻译准备成本，以及地址改写、分支、寄存器维护与布局的执行成本。 | [执行成本](../results/shim.md) |
| **系统调用** | 工作量明确的 `getpid`、`futex`、`pipe`、`stat`、`socket`、`fork` 微基准。 | 桥接、Sentry 处理、等待与唤醒的完整往返成本。 | [执行成本](../results/shim.md#系统调用往返) |
| **x64 对照** | 同一源码编译为 ARM64 与 x86_64，对照原生 ARM64、原版 Box64 与 shim x64 前端。 | Box64 自身开销及 shim 相对同机原版 Box64 的开销；Box64 成绩不代表 shim。 | [执行成本](../results/shim.md#公开基准) |
| **文件系统** | `decorfs` 宿主存储层 Go 微基准与 Sentry VFS `Shared`/`Exclusive` 路径对照，辅以完整容器文件遍历。 | 桶/锁/写能力检查耗时、`Exclusive` 缓存收益与端到端遍历成本。 | [文件系统成本](../results/filesystem.md) |
| **图形与桌面** | 真机前台 `DisplayScreen`（`top-app`）：`graphics` 9 项回归门禁、`gpubench`（GFXBench 4.0/5.0 与 `vkmark` 原生对照），以及实屏桌面 FPS、帧时间分位、HWC 图层、PSS 与 `EGL mtrack`。 | 桌面呈现流畅度、离屏 GLES3/Vulkan 相对原生比例、Tier 1/2 差异与显存/CPU 开销。 | [图形与桌面实测](../results/graphics-and-desktop.md) |
| **音频** | `//tests/device -- audio-oboe` 硬件通路探测与容器内 `pacat` 播放回归，记录空闲与活跃态 CPU%、PSS、FD、硬件延迟、`memfd + srbchannel` A/B 与 Rewind 响应。 | AAudio MMAP 通路延迟、零拷贝收益、多流混音开销与空闲归零回收。 | [音频实测](../results/audio.md) |
| **网络** | `//tests/device -- netbench`（预编译 ARM64 `iperf3` + `netperf`），覆盖 `native_lo`、`guest_lo`、`host`、`sandbox`、`bridge`、`bridge_c2c` 与 `-p` 发布 7 条路径及分进程 CPU%。 | 各网络路径吞吐、PPS、RR/CRR 延迟与 `dockerd`/Sentry/执行端单位 CPU 效率。 | [网络实测](../results/network.md) |
| **端到端** | 完整 APK 与真实应用负载，保留进程分配、系统调用与多阶段交互。 | 用户真实等待时间与整体资源占用是否回退。 | 各专题结果页 |

各层输入、布局与计时边界不同：不能跨层相加、相减或相乘倍数，也不能把一次 syscall 总往返全归给 Sentry。

## 条件

- 性能结论只在真机得出；模拟器只证明正确性。
- debug 与 release 分开报告，注明 Bazel 实际编译模式（debug 下 Rust `-Copt-level=2`、gfxstream `opt`、Go 与其余 C++ `fastbuild`；release 全量 `opt`）及 dexopt 状态。
- 固定 CPU 亲和与 nice 在实际执行 TID 上核对，Android 拒绝时记为失败。单核结果只作诊断，见 [asl 单核配置](../subsystems/kernel/asl-platform.md#单核配置)。
- **DBT 协议**：同一 ELF 与参数交替运行、逐轮反转先后，至少 2 轮（普通程序 3 轮）取中位数；首轮单列；输出与校验值逐轮核对，不一致样本作废。计时只含程序自报计算区间（`cpubench`）或 Hosted 驱动记录的 guest 等待时间，见 [cpubench](../../tests/bench/cpu/README.md) 与 [hosted-tests](../../tests/hosted/hosted-tests/README.md)。
- 普通程序结论以 `cpubench` 公开基准为准。LuaJIT 等自生成代码运行时只用于检查 JIT 路径异常，不作为普通程序性能结论。
- 低于原生的结果须核对机器码与布局；原生对布局敏感时并列保留多种布局。
- **测量设备**：以各结果表条件行为准，不锁频、实验串行。常用基线真机为 Redmi 22101317C / SM4375 / API 34（4 KiB 页，CPU6–7 为 Cortex-A78，CPU0–5 为 Cortex-A55）。

## 取舍

| 证据 | 判断 |
|---|---|
| 只有混合负载结果 | 不能归因到某个 DBT 机制，补隔离测量；出现可靠整程序回退时不接受为默认实现。 |
| 差异小于重复波动 | 标为未确定，检查计时、选型与布局后复测。 |
| 隔离后在对应形状稳定获益 | 仍仅作候选；须核查完整负载、冷路径、资源与维护成本。 |
| 隔离后稳定退化 | 不作为通用默认。 |
| 结果或故障语义不一致 | 淘汰。 |

局部收益不能代替整程序结果；一组改动完成后须运行完整 baseline。

## 报告

先给绝对时间，再给原生倍数。每张结果表附一行条件：设备、源码提交、debug/release 与方法。A/B 过程与原始样本留在被忽略的 `tests/build/reports/`，文档不链接。
