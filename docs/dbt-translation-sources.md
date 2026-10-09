# 指令翻译 · 采用机制与源码依据

[指令优化](dbt-translation-review.md) · [性能目标](dbt-optimization.md)

**源码用于核对采用机制，产品正确性和性能必须独立验证。源码版本与汇编/运行证据放在独立调研及验收产物，不在目标正文保存阶段对账。**

| 参考源码 | 采用机制 | 约束 |
|---|---|---|
| [Frida动态出口](https://github.com/frida/frida-gum/blob/344b451d417d55fc6b4a6c490ce625cb68fcd38f/gum/backend-arm64/gumstalker-arm64.c#L4135) | 少量目标提示，miss后补填；快慢代码分开 | 提示属于当前task，不复制线程身份、guest栈或失效状态机 |
| [MAMBO inline hash](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/arch/aarch64/scanner_a64.c#L435) / [固定边链接](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/arch/aarch64/dispatcher_aarch64.c#L60) | 动态匹配保留NZCV，减少重复分派 | 直接修改代码需要独立发布/失效/回译设计，目标采用现有可替换槽 |
| [Box64地址计算](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/dynarec/arm64/dynarec_arm64_helper.c#L28) / [CALLRET](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/dynarec/arm64/dynarec_arm64_helper.c#L437) | 合法偏移交给硬件，区分普通跳转/真实调用 | x86 flags/x87/AVX/强内存序模拟不用于A64直通；guest LR保持逻辑值 |
| [Box64多遍分析](https://box86.org/2024/07/revisiting-the-dynarec/) | 先明确写集合、前驱和状态，再生成代码 | 不复制整个x86翻译器，不删信号可观察现场 |
| [DynamoRIO寄存器管理](https://dynamorio.org/page_drreg.html) | 应用值与临时值分开，省去未改变值的重复写回 | 不能以后续代码不用为理由丢弃完整guest寄存器 |
| a64dbt（只读） | 基址复用、硬件寻址、回边复用、SP/偏移吸收 | 独立验证寄存器假设、异常回译、独占语义与迁移 |

```mermaid
flowchart LR
    Writes["精确写集合"] --> Keep["未改基址继续复用"]
    Keep --> Emit["更短地址计算 / 保存操作"]
    PC["已知ADR/ADRP目标"] --> Slot["现有固定入口槽"]
    Emit --> Verify["完整现场 / 故障 / SMC / 轮询验证"]
    Slot --> Verify
```

基址未改时复用已计算地址，目标形状例如：

```asm
ldr x17, [x28, #0x450]  // 窗口基址 B
add x16, x2, x17
ldr x3, [x16]
add x0, x2, #8
ldr x3, [x16]          // x2未改，复用地址
```

不采用无依据的ADD→OR替换、删除guest flags、浮点近似或无条件跨访存LDP/STP合并。静态指令减少不能直接当作耗时收益；按相同arm64 ELF测计算、访存、指针、动态分支、冷译和syscall，模拟器不能证明真机cycles。
