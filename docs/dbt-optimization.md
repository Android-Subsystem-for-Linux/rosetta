# DBT 性能目标与优化

[执行](dbt-execution.md) · [一致性](dbt-consistency.md) · [验收](acceptance.md) · [指令翻译优化](dbt-translation-review.md) · [源码与汇编证据](dbt-translation-sources.md)

**优化热路径指令与依赖链，缓存只帮助冷译/装载。近原生是特定热核目标，不能扩展为所有程序承诺。**

```mermaid
flowchart LR
    Enter["进入循环：计算B+guest基址"] --> Keep["结果保存在寄存器"]
    Keep --> Use["访存直接复用"]
    Use --> Back["循环末尾跳回"]
    Back --> Use
    Update["guest基址被修改"] --> Mirror["同步更新已保存结果"]
    Mirror --> Use
```

循环末尾跳回后继续使用已经计算的基址。编译时证明各路径状态一致；无法保持则重新计算，不增加每轮动态判断。

| 优化方向 | 目标 |
|---|---|
| 基址/硬件寻址 | 循环复用、SP/偏移吸收、硬件寻址合并 |
| 出口/调用返回 | 减少间接慢入口；调用端准备返回入口，返回端复用 |
| 现场存取 | 减少不必要寄存器保存/恢复，保持完整可观察现场 |
| 冷译/装载 | 初始至少16条源码指令准入，按release测量导入/编译净收益 |
| 生命周期 | 原stub池减少AMS/ART/原生引导次数，具体 [executor复用](executor-reuse.md) |

源码失效后下一次入场清除旧返回提示。a64dbt只读参考，独立核对正确性；不得以汇编优化破坏task/context、异常回译、独占语义或轮询出口。

```mermaid
flowchart LR
    PC["动态目标 PC"] --> Hint{"本 task 的四个入口提示命中？"}
    Hint -->|是| Run["执行 canonical 入口"]
    Hint -->|否| Radix["原 radix 跳转表"]
    Radix -->|已有入口| Fill["轮换一个 task 私有提示槽"]
    Fill --> Run
    Radix -->|尚未编译| Compile["原冷编译 / 导入入口"]
    Compile --> Run
    Reset["context 重新领取 / 执行代号变化"] --> Clear["清空提示与替换位置"]
```

radix 已找到的热入口也补回 task 提示，避免 context 重新领取后一直重复查表。补填只保存 PC 与当前执行闸保护的原生入口；零 PC 仍可合法命中，未准备的调用返回入口保留原判断。替换位置与临时寄存器保存槽仅属 a64shim 私有状态，上游 ThreadContext、systrap 消息和 Binder/D-Bus 接口不变。

分别比较计算、规整访存、指针追逐、动态分支、冷译/装载、syscall。简单热态计算/规整访存初始目标≤1.15×native，cache off/on稳态差异目标≤3%；与native/Stalker/MAMBO用同一arm64工作量。Box64的x64工作量需另获授权。

性能证据区分首次出生、命中stub池、映射/失效、退出回收；资源报告包括线程、总PSS、memfd与FD引用回收。结果绑定同一APK/ELF、设备与参数，失败不能由另一轮成绩替代。[a64bench](../tests/bench/a64bench/README.md)
