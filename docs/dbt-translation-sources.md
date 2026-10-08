# 翻译优化 · 源码与汇编依据

[指令翻译优化](dbt-translation-review.md) · [性能目标](dbt-optimization.md)

参考项目已在本地 clone 并逐函数核对。下方静态问题以 `19105f6` 为起点，目标实现见优化页。固定版本与本次远端 HEAD、文件 SHA、16 个纯翻译探针的完整汇编存于 [调研证据](../.tools/research/translation-optimization-20261008/findings.json) / [源码身份](../.tools/research/translation-optimization-20261008/sources.json)。初始 16 组探针只生成、解码 ARM64 指令；实现验证另存于 [本轮证据](../.tools/handoffs/dbt-translation-20261008/frozen-artifacts.json)。

| 源码 | 可借鉴的机制 | 适用边界 |
|---|---|---|
| [Frida：出口提示与 miss 插入](https://github.com/frida/frida-gum/blob/344b451d417d55fc6b4a6c490ce625cb68fcd38f/gum/backend-arm64/gumstalker-arm64.c#L4135) / [生成汇编](https://github.com/frida/frida-gum/blob/344b451d417d55fc6b4a6c490ce625cb68fcd38f/gum/backend-arm64/gumstalker-arm64.c#L5281) | 每个块的动态出口有自己的少量目标提示，miss 后新目标放在首位；快慢代码分开 | 可评估目标局部性和代码布局；不能照搬其线程身份、guest 栈借用与失效方式 |
| [MAMBO：inline hash](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/arch/aarch64/scanner_a64.c#L435) / [固定边链接](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/arch/aarch64/dispatcher_aarch64.c#L60) | 非 flags 指令完成动态匹配；已解析固定边直接跳过分派与入口恢复；trace 片段共用现场 | 保留 NZCV 的原则已采用；直接修改生成代码需要另行设计失效、发布和回译 |
| [Box64：地址计算](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/dynarec/arm64/dynarec_arm64_helper.c#L28) / [CALLRET](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/dynarec/arm64/dynarec_arm64_helper.c#L437) | 合法偏移交给硬件寻址；区分普通 `BR` 和真实调用的 `BLR/RET`；返回不匹配有普通查找出口 | 借鉴指令选择和调用意图；x86 flags、x87/AVX、强内存序模拟不适用于 A64 原指令直通 |
| [Box64：多遍数据流分析](https://box86.org/2024/07/revisiting-the-dynarec/) | 先分析控制流、前驱、需要保留的状态，再生成代码 | 可用于精确读写集合及区域内状态合流；不复制整套四遍 x86 翻译器 |
| [DynamoRIO：寄存器管理](https://dynamorio.org/page_drreg.html) / [AArch64 后端](https://dynamorio.org/page_aarch64_port.html) | 保存、恢复应用值与工具临时值分开；A64 短分支有 ±128 MiB 范围 | 不能以“后续代码不用”删除信号可观察的 guest 值；先消除未修改值的重复写回 |
| a64dbt 的 `translate.rs` / `emit.rs`（只读） | 地址复用、硬件寻址吸收、回边复用、调用落点 | 部分已进入目标实现；不能按其固定寄存器假设复制，也不能代替独立正确性验证 |

截至本次调研，Frida 远端 `f732b010` 的 ARM64 Stalker 文件与固定 `344b451d` 完全相同；MAMBO 远端仍为 `dcdf19a7`。Box64 远端 `b00d767d` 的近期变化包含 x86 carry 的 FlagM 指令选择与 x87 NaN 处理，地址/调用返回 helper 未变化。这些近期改动没有给 A64 原指令直通增加直接收益。

Frida 的 [说明页](https://frida.re/docs/stalker/) 仍介绍旧返回影子栈，但 [所核对源码](https://github.com/frida/frida-gum/blob/344b451d417d55fc6b4a6c490ce625cb68fcd38f/gum/backend-arm64/gumstalker-arm64.c#L270) 明确不用它；返回进入出口提示路径。方案以源码为准。

| `19105f6` 生成汇编 | 已确认的静态浪费 | 目标实现 |
|---|---|---|
| `LDR x3,[x2]; ADD x0,x2,#8; LDR x3,[x2]` | x2 只被读取，却重新生成窗口读取和地址加法；相关块体共 7 条 | 精确写集合保留地址，块体降为 5 条 |
| `MOV x0,x16` | 为借用寄存器装入 guest x16 后，出口又把未改变值写回原保存槽 | 保留必要装入与被借寄存器恢复，仅省未改变 guest 值的写回 |
| `ADR x9,PC+32; BR x9` | 普通区域仍产生动态出口，未利用已知相对目标 | 原寄存器值保留，出口改为既有固定槽 |
| 普通 `BR x5` 的四路提示 | 第 0/1/2/3 槽命中分别执行 6/10/14/18 条出口指令，不含入口轮询；首次 warm refill 从第 1 槽开始 | 首次补填进入第 0 槽；后续保持四路轮换，热命中不增加写操作 |
| 自循环中的 `LDR x0,[x0]` | 块体是窗口读取、地址加法、原 load；地址加法在依赖链上 | 可借 GPR 时保存 B，让 64 位零偏移寄存器 load 吸收加法；无法借用则保留既有路径 |

例如基址只读时，目标块体为下方 5 条指令；guest 的 `ADD x0,x2,#8` 仍正常执行：

```asm
ldr x17, [x28, #0x450]  // 读取窗口基址 B
add x16, x2, x17
ldr x3, [x16]
add x0, x2, #8
ldr x3, [x16]          // 直接复用地址，不再重算 x16
```

**不把静态条数当作性能成绩。** 产品微核已有整数 1.10×、栈访存 1.02× native；单目标间接跳转 4.13×、四目标 1.69×、调用返回 2.05×。[同 ELF 测量](../.tools/handoffs/target-architecture-20261008/performance-hint-refill-api26/comparison.txt)。结果来自模拟器；[Arm 对 RET 提示的说明](https://developer.arm.com/-/media/Files/pdf/graphics-and-multimedia/Porting%20to%20ARM%2064-bit.pdf) 不能替代本项目的真机收益测量。

不采用无依据的 ADD→OR 地址替换、guest flags 删除、浮点近似或跨 guest 访存的无条件 LDP/STP 合并。减少执行端私有保存槽的操作，与改变 guest 指令的故障/浮点/指针语义，是不同修改。
