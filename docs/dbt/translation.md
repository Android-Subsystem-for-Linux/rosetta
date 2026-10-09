# 指令翻译优化与源码依据

[文档目录](../README.md)

**在编译阶段消除多余地址计算和现场写回，用固定入口槽处理已知跳转。本页描述ARM64指令优化；guest syscall沿用gVisor，宿主调用受执行线程安全契约约束。**

```mermaid
flowchart LR
    Decode["解码：区分读与写"] --> Facts["保留未改变的寄存器事实"]
    Facts --> Address["复用已算地址 / 使用硬件寻址"]
    Facts --> Target["已知目标改为固定跳转"]
    Facts --> Save["只写回实际改过的私有保存槽"]
    Address --> Emit["生成更短代码 + 精确现场回译"]
    Target --> Emit
    Save --> Emit
```

| 路径 | 目标行为 | 实现范围与约束 |
|---|---|---|
| 基址与写回 | 基址只被读取时继续复用已算地址；该区域不会写入的 guest 寄存器不重复写回保存槽 | `isa::Decoded` 提供写集合；地址状态、常量事实和别名写回共同使用。未知形状保留全部触碰值的保守写集合；不删除完整可观察 guest 现场 |
| 已知跳转 | `ADR/ADRP` 加已知偏移形成的普通 `BR` 使用现有可替换入口槽 | 仅对这类出口追踪常量，避免普通块增加无用数据流工作；保留 guest 目标寄存器。内存目标保持动态，不折叠认证/返回分支，不截断或向下取整目标 |
| 指针追逐 | 自循环内的 `LDR Xn,[Xn]` 使用硬件寄存器偏移寻址 | 有可借 GPR 时保存 B，`LDR Xn,[B,Xn]` 吸收地址加法；仅限 64 位零偏移 load。故障仍恢复原 PC/逻辑指针；SP、原子、写回、向量和寄存器压力回退沿用既有规则 |
| 动态跳转 | 冷入口准备后，第一个动态目标补入第 0 槽 | 四路轮换容量、空入口判断和失效规则保留；不增加命中写操作，不新增每出口状态 |

B 是该 executor 的宿主映射窗口基址，guest 寄存器仍保存逻辑地址。优化仅把 `B + guest` 的计算交给硬件寻址，不改变 guest 看到的指针。

提示仍在同一 task 的执行所有权与执行闸内访问；上下文重新领取或执行代号改变即清空。不能将共享生成代码中的裸入口指针跨 task 使用。缓存服务、D-Bus 与 systrap 协议均沿用既有实现。

固定出口仍为 `LDR literal → LDAR → CBZ → BR`。不引入区域融合、每出口缓存或运行时分支补丁：这些方案增加状态合流、发布和失效处理，尚无足够测量证明收益。MAMBO/Frida/QEMU 的直接链接作为源码依据保留，不复制其状态机。[MAMBO dispatcher](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/arch/aarch64/dispatcher_aarch64.c#L60)、[Frida backpatch](https://github.com/frida/frida-gum/blob/344b451d417d55fc6b4a6c490ce625cb68fcd38f/gum/backend-arm64/gumstalker-arm64.c#L3964)、[QEMU chaining](https://www.qemu.org/docs/master/devel/tcg.html#direct-block-chaining)。

调用返回保留当前可替换槽与 task 返回提示，guest LR 保持逻辑值。普通块跳转用 `BR`，不伪装为调用；不引入返回影子栈或未经真机测量的 `BLR/RET` 预测方案。[Frida 当前实现](https://github.com/frida/frida-gum/blob/f732b010902e0fe7724f82bd1590e7a79f42463e/gum/backend-arm64/gumstalker-arm64.c#L260)、[Box64 调用与返回](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/dynarec/arm64/dynarec_arm64_helper.c#L391)。

每项先比较生成指令和依赖链，再运行同输入 A/B：单目标/四目标/多出口、指针追逐、只读基址、寄存器压力、嵌套返回。通过完整寄存器/NZCV/FPCR/FPSR、故障回译、SMC、迁移和轮询验证后，才进入产品。单独报告冷译增加量、代码大小和 task 内存；统计指令减少不等于耗时按比例减少。实施完成再统一运行质量门禁与产品 baseline。

## 源码依据

源码用于核对机制；正确性和性能独立验证，固定版本与汇编/运行证据保存在调研及验收产物。

| 参考源码 | 采用机制 | 约束 |
|---|---|---|
| [Frida动态出口](https://github.com/frida/frida-gum/blob/344b451d417d55fc6b4a6c490ce625cb68fcd38f/gum/backend-arm64/gumstalker-arm64.c#L4135) | 少量目标提示，miss后补填；快慢代码分开 | 提示属于当前task，不复制线程身份、guest栈或失效状态机 |
| [MAMBO inline hash](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/arch/aarch64/scanner_a64.c#L435) / [固定边链接](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/arch/aarch64/dispatcher_aarch64.c#L60) | 动态匹配保留NZCV，减少重复分派 | 直接修改代码需要独立发布/失效/回译设计，目标采用现有可替换槽 |
| [Box64地址计算](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/dynarec/arm64/dynarec_arm64_helper.c#L28) / [CALLRET](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/dynarec/arm64/dynarec_arm64_helper.c#L437) | 合法偏移交给硬件，区分普通跳转/真实调用 | x86 flags/x87/AVX/强内存序模拟不用于A64直通；guest LR保持逻辑值 |
| [Box64多遍分析](https://box86.org/2024/07/revisiting-the-dynarec/) | 先明确写集合、前驱和状态，再生成代码 | 不复制整个x86翻译器，不删信号可观察现场 |
| [DynamoRIO寄存器管理](https://dynamorio.org/page_drreg.html) | 应用值与临时值分开，省去未改变值的重复写回 | 不能以后续代码不用为理由丢弃完整guest寄存器 |
| a64dbt（只读） | 基址复用、硬件寻址、回边复用、SP/偏移吸收 | 独立验证寄存器假设、异常回译、独占语义与迁移 |

基址未改时复用已计算地址，目标形状例如：

```asm
ldr x17, [x28, #0x450]  // 窗口基址 B
add x16, x2, x17
ldr x3, [x16]
add x0, x2, #8
ldr x3, [x16]          // x2未改，复用地址
```

不采用无依据的ADD→OR替换、删除guest flags、浮点近似或无条件跨访存LDP/STP合并。静态指令减少不能直接当作耗时收益；按相同arm64 ELF测计算、访存、指针、动态分支、冷译和syscall，模拟器不能证明真机cycles。
