# QEMU TCG 与参考实现

[块翻译](translation.md) · [控制流区域](control-flow.md) · [性能测量](../development/performance.md)

**借鉴编译期分析、直接链接和快慢路径组织，保留 a64shim 的同 ISA 直接发射。其他项目的跑分不能转记为本项目收益。**

## 固定源码

QEMU 参考点为 [615ece3c406b](https://github.com/qemu/qemu/tree/615ece3c406b262996e569f29ea6eed0d81c4d8d)，VERSION 为 11.1.50，属于主线开发快照；没有加入产品依赖。

| 源码 | 核对内容 |
|---|---|
| [translate-a64.c](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/target/arm/tcg/translate-a64.c#L532) | AArch64 分支与翻译块结束 |
| [AArch64 后端](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/tcg/aarch64/tcg-target.c.inc#L1773) | guest_base 寻址、原子替换直接跳转 |
| [cpu-exec.c](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/accel/tcg/cpu-exec.c#L230) · [tb-hash.h](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/accel/tcg/tb-hash.h#L55) | 线程目标缓存、PC 混合与慢路径查找 |
| [optimize.c](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/tcg/optimize.c) · [tcg.c](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/tcg/tcg.c#L6576) | 常量/复制传播、活跃性分析、寄存器分配 |
| [translator.c](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/accel/tcg/translator.c#L127) | user mode 在允许链接时可跨页直连，不能套用 system mode 的限制 |

## 与 a64shim 的关系

```mermaid
flowchart LR
    Q["QEMU guest 指令"] --> IR["TCG 中间表示<br/>传播 / 活跃性 / 寄存器分配"] --> QB["AArch64 后端"]
    A["a64shim guest A64 指令"] --> Plan["解码 / 地址与寄存器计划"] --> AB["原指令直接发射<br/>必要寻址 / TLS / 出口改写"]
    QB --> Host["宿主机器码"]
    AB --> Host
```

活跃性分析判断值在被覆盖前是否还会使用。它可减少引擎临时值搬运，但 guest 寄存器还受精确故障回译约束，不能只因正常后继不用它就丢弃。

| 机制 | 本项目的契约与代价 |
|---|---|
| guest_base 寻址 | B+G、基址钉住和硬件 SP；同一稳定基址复用，其他访存仍承担必要地址转换 |
| 直接出口回填 | 已发布代码只允许原子 NOP→B；版本替换经过执行写闸 |
| 调用/返回 | 有界内联与[配对返回续点](returns.md)，保留完整目标与 SP 检查 |
| 目标缓存 | 1024 项目标表，XOR 混合索引，命中核对完整 PC；冲突时查 radix 表，见[间接跳转](translation.md#间接跳转) |
| 冷翻译 | 同一个 DecodedBlock 复用解码与区域分析；新增快照仅复用内容相同的前缀 |
| 通用 IR | 同 ISA 运算优先直接发射；不能为套用其他后端而默认引入另一套通用编译器 |

目标表索引、寄存器压力和重复轮询仍有研究空间，但需先测真实负载中的占比。扩容、增加地址计算或省掉一次检查，都不自动带来净收益；中断上限、源码一致性与精确故障现场必须保持。

MAMBO、Frida Stalker、Box64 与 DynamoRIO 的对应源码见[参考实现](translation.md#参考实现)。当前真机成绩、冷成本和仍超过两倍的情况集中在[性能](../development/performance.md)，不在各架构页重复保存历史跑分。
