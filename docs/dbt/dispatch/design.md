# 控制流优化的选择

[现行翻译](../translation.md) · [布局与汇编](layout.md) · [候选模型](measurements.md) · [分层测量](../../development/performance.md)

**这些方向有用，但不适合用一张全局大表替换所有跳转。推荐保持直接链接和专门的返回路径，优先优化热区域的额外指令，再按调用点的目标稳定性选择特化。** 局部直接索引表可以继续验证；固定入口更适合密集、受控的代码范围。

这里说明候选设计与选择依据，不改变现行架构。a64shim 是纯 Rust 引擎；MAMBO 提供源码和算法参考。

## 已具备什么

| 要求 | 当前实现 | 核对位置 |
|---|---|---|
| guest TLS 不覆盖宿主 TLS | TPIDR_EL0 访问线程私有 image，或区域内寄存器/向量别名；热路径不调用 pthread_getspecific | `translate/block/mod.rs` 的 TpidrRead/Write；`abi/engine.rs` |
| SVC 不执行宿主同名 syscall | 恢复 guest 现场后进入既有 syscall 桥，由 gVisor 处理 | `translate/block/mod.rs` 的 boundary；`runtime/asm.rs` |
| 数据地址 H=B+G，观察值仍为 G | 访存改写地址基址；硬件 SP 保存 B+SP，读出 SP 时还原逻辑值 | [执行模型](../execution.md)、[访存翻译](../translation.md#访存与钉住) |
| 代码自省读取原字节 | 原代码映射与翻译代码分开，不覆盖 guest 源码 | [源码一致性](../consistency.md) |
| 直接分支无需反复查表 | 普通出口发布后修补为 B；热区域内部直接连接 | `arena/lifecycle.rs`；`translate/block/hot.rs` |
| 间接与返回分开处理 | BR/BLR 使用完整 PC 缓存；RET 先匹配返回栈 | [间接跳转](../translation.md#间接跳转)、[返回续点](../returns.md) |

因此，C「调用点特化」和 D「影子返回栈」不是待补的空白功能。需要研究的是覆盖率、额外指令、代码布局和失配成本。

## 瓶颈必须分开看

| 路径 | 已有证据 | 不能据此断言什么 |
|---|---|---|
| 直接 BL/B | 发布器支持立即直连、延迟直连；递归树原函数只有直接 BL 和 RET | 不能把普通递归全部归为 BR/BLR 查表 |
| BR | 常见完整 PC 缓存命中为 8 条指令；随机多目标有硬件预测成本 | 不能认为删去哈希就会消除随机目标的成本 |
| BLR | 除目标解析，还有目标暂存、guest LR、返回记录与现场转换 | 不能把 BR 的短序列当作 BLR 总成本 |
| RET | 先检查返回深度、SP、完整逻辑 LR，再 RET 到原生续点 | 已有影子栈并不代表返回适配免费 |
| 普通递归 | 原函数只有直接 BL 和 RET；应在无 guest syscall 的产品 Engine 中测量 | 混合负载的耗时不能单独证明翻译质量或某个控制流机制的成本 |
| 溢出/未命中 | 私有缓存失配后查询两级 radix，缺入口才进入 Rust | 不能将模型中较短的未命中路径当作产品性能 |

候选模型只提供设计依据，结果见[模型测量](measurements.md)。产品优化按[分层规范](../../development/performance.md)独立验证；APK 整体成绩集中在[性能页](../performance.md)。

## 推荐的混合选择

```mermaid
flowchart TB
    Transfer["guest 控制转移"] --> Kind{"哪一类？"}
    Kind -->|"直接 B / BL"| Direct["区域内直连 / 发布时链接<br/>保留 guest LR"]
    Kind -->|"RET"| Return["专门返回路径<br/>匹配逻辑 LR 与 SP<br/>返回原生续点"]
    Return -->|"不匹配"| Generic["完整目标解析"]
    Kind -->|"BR / BLR"| Stable{"调用点是否稳定？"}
    Stable -->|"强偏斜且能反复复用"| Inline["完整目标守卫<br/>接续热区域或直接目标"]
    Stable -->|"少态，实测值得"| Few["有界的少量预测<br/>失配走通用路径"]
    Stable -->|"随机 / 不稳定"| Generic
    Inline -->|"失配"| Generic
    Few -->|"失配"| Generic
    Generic --> Cache["现有私有目标缓存 + radix<br/>局部直接表作为可比较候选"]
```

「少态」指一个调用点经常在少量目标间切换。必须按真实分布选型；四个均匀随机目标和 90% 流量指向同一目标，不能使用同一结论。不能给所有 BR/BLR 无条件加四次比较。

优先级如下：

1. **普通块与热区域使用一致的循环发射。** 函数被内联后，继续复用同一套地址表示、连续展开和有界轮询，保留每次条件判断、精确故障PC和区域内后继。适用条件、展开工作量及发布预算统一见[块翻译](../translation.md#块的范围)。
2. **热区域内少执行额外工作。** 在产品 Engine 中分别测递归、访存、分支与正常算法；检查 B 的重复加载、地址基址复用、逻辑 SP/LR 转换和必要的返回检查。区域内借用未使用寄存器保存 B 必须计入入口保存、出口恢复及故障还原。此前结论按相同计时和构建条件复核，不以混合成绩定取舍。
3. **加强适合的调用点特化。** 沿用完整目标守卫和现有有限采样。单目标强偏斜优先；少量目标只有在大小核、代码足迹和失配率共同支持时才扩大。保留不稳定终态，避免不断重编译。
4. **局部直接索引表。** 对已证明范围的热代码片段比较紧凑全宽指针、压缩偏移与现有缓存；计入范围选择、两个临时寄存器、并发发布和稀疏页成本。它是地址映射后端调整，不能作为三条指令的小补丁直接替换。
5. **固定入口或固定主体槽作为受限候选。** 密集目标的微基准有机会，但跨页分布已经出现明显退化；不作为全窗口默认架构。

## MAMBO 可以吸收什么

官方 AArch64 [scanner](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/arch/aarch64/scanner_a64.c) 已有 TPIDR_EL0 的私有 tls 读写改写，以及 BR/BLR/RET 的内联哈希查询；普通 load/store 大量原样复制，不能直接提供本项目的 B+G 数据映射。其 [SVC wrapper](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/arch/aarch64/dispatcher_aarch64.S) 与 [插件 API](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/api/plugin_support.c) 支持 syscall 前后处理、bypass 和返回值。

更值得吸收的是连续热代码布局、限制预测范围、减少无效预测和使用硬件返回预测。[AArch64 研究](https://research.manchester.ac.uk/en/publications/optimising-dynamic-binary-modification-across-64-bit-arm-microarc/)中的 Trace Restricted IBI，是只对热 trace 及合适目标使用间接分支内联；不能把论文中的性能数字或全部算法认定为公开 master 已实现。

公开源码还记录了同步信号处理与跨线程失效限制，`notify_vm_op` 中也保留全线程 flush 的 TODO。它们不符合本项目已经要求的正确性边界；应参考算法，不替换掉本项目的信号还原、JIT 保护和发布机制。[官方已知问题](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/README.md#known-issues)、[VM 操作实现](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/dbm.c#L586)。

## 最小验证步骤与位置

| 顺序 | 实现/诊断位置 | 必须回答的问题 |
|---|---|---|
| 归因 | 产品 Engine 的现有设备探针、probe_emission/probe_link_counts | 相同机器码和输入、无 guest syscall 的热区间中，冷翻译与稳态分别耗时多少？发射代码和选型检查均在计时外 |
| 局部发射优化 | `translate/block/hot.rs`、`aliases.rs`、`mod.rs` | 少一次加载是否引入更多 spill？故障时能否准确还原全部现场？ |
| 调用点预测 | `abi/engine.rs` 的统计、`runtime/engine.rs` 的选型、`hot.rs` 的目标守卫 | 1/2/4 个预测何时收益，何时应停止？不得牺牲完整目标检查 |
| 直接表候选 | `arena/table.rs`、`arena/mem.rs`、`abi/engine.rs`、`mod.rs::indirect` | 虚拟窗口、页表、发布、未翻译目标和任意非法 PC 是否闭环？ |
| 生命周期 | `arena/lifecycle.rs`、`runtime/engine.rs`、必要的故障回译 | 新表/入口与现有写闸、直接依赖和回收一起撤销；不新增内核通知 |
| 产品验收 | `translate/block/tests.rs`、现有设备探针、a64bench | 完整 GPR/Q/NZCV/SP/TLS、信号、JIT、并发、地址复用全部通过后，再比较 debug/release APK 与原生 |

真正改变表结构、固定入口布局或调用机制之前，须 review 对应生命周期设计。独立模型的正确输出和更短序列，不构成产品实现获批或正确性证明。
