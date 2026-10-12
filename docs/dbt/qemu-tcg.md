# QEMU TCG 参考与优化方向

[块翻译](translation.md) · [源码一致性](consistency.md) · [性能与测量](performance.md)

**参考 QEMU user mode 的编译与跳转机制，保留 a64shim 的同 ISA 直接发射。优化重点是控制流的固定开销和冷翻译；计算微基准接近原生不代表所有应用接近原生。**

## 源码范围

固定参考 [QEMU `615ece3c406b`](https://github.com/qemu/qemu/tree/615ece3c406b262996e569f29ea6eed0d81c4d8d)，VERSION 为 11.1.50，是主线开发快照。范围为 linux-user、AArch64 guest 翻译器与 AArch64 TCG 后端；没有将 QEMU 接入产品依赖。

| 源码 | 核对的机制 |
|---|---|
| [translate-a64.c](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/target/arm/tcg/translate-a64.c#L532) | 直接出口、BR/BLR/RET 与 TB（翻译块）结束 |
| [AArch64 后端](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/tcg/aarch64/tcg-target.c.inc#L1773) | user mode 的 guest_base 寻址、原子替换一条直接跳转 |
| [cpu-exec.c](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/accel/tcg/cpu-exec.c#L230) · [tb-hash.h](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/accel/tcg/tb-hash.h#L55) | 线程目标缓存、PC 高低位混合与慢路径查找 |
| [optimize.c](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/tcg/optimize.c) · [tcg.c](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/tcg/tcg.c#L6576) | 常量/复制传播、活跃性分析、寄存器分配与发射顺序 |
| [translator.c](https://github.com/qemu/qemu/blob/615ece3c406b262996e569f29ea6eed0d81c4d8d/accel/tcg/translator.c#L127) | 无 gdbstub 且未禁止链接时，user mode 可跨页直连；不能套用 system mode 的限制 |

## 与当前路线的关系

```mermaid
flowchart LR
    Q["QEMU guest 指令"] --> IR["TCG 中间表示<br/>常量传播 / 活跃性 / 寄存器分配"] --> QB["AArch64 后端"]
    A["a64shim guest A64 指令"] --> D["解码 / 寄存器与地址计划"] --> AB["原指令直接发射<br/>必要寻址 / TLS / 出口改写"]
    QB --> H["宿主机器码"]
    AB --> H
```

活跃性分析指判断一个值在被覆盖前是否还会被读取。TCG 用它消除无用临时值、减少搬运；a64shim 可借鉴到引擎临时值与别名计划，但 guest 寄存器还受精确故障回译约束，不能因为后续正常路径不用它就丢掉其值。

| 机制 | a64shim 的取舍 |
|---|---|
| guest_base + 硬件寄存器偏移寻址 | 已有 B+G、基址钉住与硬件 SP；继续复用原 A64 算术、NEON 和 NZCV |
| 直接出口回填、非直连路径才写 PC | 已有延迟直连与冷出口；保持现有发布/失效契约 |
| QEMU BR/RET 更新 PC 后查 TB | 当前 a64shim 已内联查表，调用/返回使用宿主 BL/RET；继续缩短现有路径 |
| PC 高低位混合 | 值得对照；当前 256 项表只取 PC 的第 2–9 位，相隔 1024 字节的目标会落到同槽、互相覆盖 |
| 通用 IR 优化 | 优先复用“已知值在编译期算完”的原则；现有同 ISA 指令无需统一降为通用 IR 再生成 |

## 已确认的成本与证据边界

对当前编译器的 16 组指令序列重新发射并逐条检查。下面是命中路径的静态指令数，不是 CPU 耗时或真实工作负载占比。

| 位置 | 当前形状 | 判断 |
|---|---|---|
| 普通寄存器上的 BR / RET 命中 | 取槽地址 3 条 + LDP/EOR/CBNZ/BR（或 RET）4 条；完整入口另有 BTI 与两条 pending 轮询 | 短块仍有固定开销；不能用含慢路径和字面量的发射物总长度衡量热路径 |
| 已知返回地址的调用 | 根据编译期已知对齐，使用页基址 ADD 与 BFI 两条指令 | 比原三条定位少一条；保持任意合法装载地址的重定位，不固化裸下标 |
| 冷块未命中 | 同一 DecodedBlock 复用范围分析与按需解码结果 | 普通 n 条指令从原约 7n+1 次解码降为 n 次；独占扩取只复用相同源码前缀 |
| 目标表冲突 | PC 低位相同会互相覆盖，回到 radix 查找 | 结构风险已确认；尚无当前真实应用的 miss 占比，不能认定它是全局主要瓶颈 |
| 全寄存器压力 | 引擎寄存器别名可能借向量通道并增加搬运 | 最坏形状探针有覆盖；优化顺序取决于真实代码出现频率 |

```mermaid
flowchart TB
    Target["普通冷块 / 独占区域"] --> P["源码快照 + 可复用的解码/区域结果"]
    P --> Grow["需要扩取时读新快照<br/>保留相同前缀的解码结果"]
    Grow --> P
    P --> E["原编译器 / 故障回译 / 发射"]
    E --> Pub["原一致性复核与发布"]
```

热块之间的直接链接和目标表命中不调用上述 Rust 冷编译过程。冷优化不会自动缩短热态调用/返回；两类收益分别验证。

## 实施优先级

后续优先攻克调用/返回与单目标间接跳转，具体目标见 [控制流优化目标](control-flow.md)。通过有界热区域减少热路径上的跳转和查找；已接近原生的计算、栈和规整访存降低优先级。

以下列出现有优化路径的验收条件与后续候选，静态工作量减少不代表已经取得相同比例的性能收益。跨块入口契约、共享数据发布或轮询规则的调整须先给出具体设计。

| 优先级 | 具体范围 | 验证重点 |
|---|---|---|
| 优先：热区域 | 有界小函数内联、返回路径接续、单目标比较后紧接目标代码 | 详见 [控制流优化目标](control-flow.md)；完整 guest 语义、源码范围、退出与中断 |
| 已完成：冷翻译 | runtime/engine 与 translate/block 的区域分析结果复用；独占区间扩取时复用已解码前缀 | 普通块、跨页独占控制流、寄存器失败重试、缓存命中；不改变源码范围与发布前一致性复核 |
| 已完成：调用取槽 | enter_call 根据已知对齐发射 ADD/BFI，不固化原地址下标 | guest LR、NZCV、RAS 配对与 longjmp；归一化到 PC 0、换地址和跨页返回仍正确 |
| 后续：目标表 | 对比现有索引与混合高位索引，先保留表容量和所有权 | 单目标、四目标、相隔 1024/4096 字节的冲突目标；命中/未命中次数、未对齐取指、清空哨兵与 generation；额外一条计算也可能拖慢无冲突场景 |

QEMU 的 user-mode 目标缓存为 4096 项，不能直接推导本项目应扩容；L1 数据缓存占用和每次跳转的依赖链同样需要测量。出口本地缓存也须先证明比现有表更合适，再设计线程归属、失效和空间预算。

## 接近原生的范围

[当前真机 A/B](performance.md#当前真机-ab)中，debug APK 的计算与栈核约 1.0 倍，规整访存约 1.1–1.2 倍；调用/返回和间接跳转仍约 2–3 倍。冷块首次取用减少约 11.5%，八层调用链减少约 4.4%；这些微基准不能证明整套应用达到相同速度。

原生与翻译代码之间的额外寻址、目标检查、轮询和首次翻译仍存在。长热块可以摊薄固定开销；小函数、虚调用和大量冷代码更难。目标是缩短这些必要路径，不承诺所有工作负载都达到 1.0 倍。

性能验收使用同一真机、同一 ELF、同参数、注明 debug/release 的交替 A/B；分别报告首次翻译、持久缓存命中和热态。没有新真机测量时，只报告代码变化和正确性结果。syscall、Worker 预创建、gVisor/systrap/LISAFS 与缓存存储架构不属于这些翻译优化候选。
