# 块翻译

[文档目录](../README.md) · [执行模型](execution.md) · [源码一致性](consistency.md) · [性能](performance.md)

块编译器在 `a64shim/src/translate/block/`,输入是一段 guest 指令字和入口契约,输出一个 `Emission`:宿主代码、故障回译表(`FaultRecipe`)、出口与重定位。编译器是纯函数,不读 guest 内存、不访问线程状态,所以同一份发射物可以写进磁盘缓存,在别的进程里重定位后使用。

| 文件 | 职责 |
|---|---|
| `region.rs` | 持有源码快照、按需解码与区域分析；扩取/缩短时复用仍相同的已解码前缀 |
| `aliases.rs` | 引擎寄存器与 guest 同名寄存器的重命名 |
| `mod.rs` | `compile` 入口与 `Compiler`:单条指令、自循环、区域内分支、轮询与字面量池,以及块出口(直接出口、调用/返回配对、间接跳转) |
| `../constants.rs` | 冷编译时的保守常量传播 |

runtime 取得源码后创建一个 DecodedBlock；确定范围、独占区间扩取和实际发射复用它的解码结果。扩取返回的新快照只复用字节仍相同的前缀；寄存器不足而缩短块时重新分析控制流，但不重新解码已有前缀。普通块每条源码指令只解码一次。直接编译入口使用同一分析实现，发布前的源码一致性复核保持原样。

## 块的范围

普通块止于第一处控制边界:分支、`svc`、`isb`、`ic ivau`,以及被拒绝的指令。

有一种例外:`ldxr … stxr` 这样的独占访问区间。如果在中间结束块,块出口的轮询和跳转会清掉硬件的独占监视器,`stxr` 永远失败。所以编译器沿可达路径把有界的独占区间作为一个区域整体发射,跳过分支绕开的数据字节;区域里的条件分支在块内直接跳转,不经过出口。源码范围仍包括中间的全部字节,磁盘缓存的键和代码失效依赖不会漏掉实际执行的位置。

只由普通指令构成、最后一条分支跳回块首的块按自循环编译:循环体展开两遍,回边回到块首的轮询点;如果某个基址在循环里不变,它在循环外算好后一直钉在寄存器里。

## 访存与钉住

guest 寄存器保存逻辑地址 G,宿主地址是 B+G。翻译一条访存指令时,编译器只替换地址基址,偏移、写回和数据寄存器保持原样:

```asm
// guest
ldr x3, [x2, #8]
ldr x4, [x2, #16]
// 宿主:x16 钉住 B+x2,后续访存直接复用
add x16, x2, x17        // x17 = B,从 EngineTlb 读入
ldr x3, [x16, #8]
ldr x4, [x16, #16]
```

- 钉住(pin):x16 保存某个 guest 基址对应的宿主地址,直到该 guest 寄存器被改写。立即数加减会同步更新钉住值,不必重新计算。钉住状态写进入口契约,前驱可以把它带给后继块。
- 硬件寻址:能用立即数偏移、寄存器偏移或写回寻址的形状,都交给硬件完成地址加法。自循环里的指针追逐 `ldr xN, [xN]` 改成 `ldr xN, [B, xN]`。
- SP:硬件 SP 直接保存窗口内地址 B+SP,栈上访存与 `add/sub sp` 原样执行;只有把 SP 当数值读出时才减去 B。
- 写回、PC、LR 以及传给 syscall 的值始终是逻辑地址,guest 看到的指针不会变。

每个访存点都登记一条故障回译记录:宿主代码区间、对应的 guest PC,以及当时每个 guest 寄存器的位置(硬件寄存器、私有保存槽、向量通道或钉住值)。信号处理按这张表还原精确的 guest 现场,再交给 Sentry。

## 引擎寄存器

翻译代码固定占用三个寄存器:

| 寄存器 | 用途 |
|---|---|
| x28 | `EngineTlb` 地址,线程私有状态都从它寻址 |
| x16 | 钉住的访存基址,或分支缓存槽地址 |
| x17 | 临时值,出口与轮询的暂存 |

guest 代码同样会用到这三个寄存器。`Aliases` 在块首为它们分配替身:优先借用块内没有用到的普通寄存器,被借的寄存器在块首存入私有槽、块尾恢复;寄存器全部被占用时,改用 4 个向量通道暂存。没有用到引擎寄存器的块不产生任何保存/恢复指令。

## 轮询

Sentry 需要中断 guest 线程(信号、调度、抢占)时,会置位 `EngineTlb.pending`。块入口检查这个标志:

```asm
ldr  w17, [x28, #pending]
cbz  w17, body
...                     // 写回现场,进入安全点
body:
```

发布时就能建立的直连会跳过目标的轮询,直接进入块体;为了保证中断可以及时送达,这种不经轮询的直连链有上限:静态展开的 guest 指令总数不超过 1024,且链上无环。

## 块出口

### 直接跳转

每个直接出口的形状:

```asm
nop                     // 补丁点
ldr  x17, =slot         // 跳转表里目标入口的槽
ldar x17, [x17]
cbz  x17, miss
br   x17
miss: ...               // 交给运行时编译或导入目标
```

- 发布时目标已存在:在代码可见之前把 `nop` 写成 `b target`,之后的四条指令不再执行。
- 目标尚未发布:先经入口槽转移,出口登记为待链接。目标发布后,运行时把这个 `nop` 原子地改成 `b target`(延迟直连)。代码区是 memfd 的双映射(一份可写、一份可执行),修改只发生在可写视图;单条 `nop`→`b` 的替换符合架构对并发修改代码的要求,其他线程要么执行旧的 `nop`,要么执行新的 `b`。延迟直连一律指向带轮询的完整入口,不改变上一节的无环约束。
- 目标失效时,所有直连到它的前驱一并撤销。

这是已发布代码唯一允许的修改。

### 调用与返回

guest 的 `bl` 翻译成一次真实的宿主 `bl`,guest 的 `ret` 翻译成宿主 `ret`,让 CPU 的返回地址栈(RAS)按配对的调用预测返回目标:

```mermaid
sequenceDiagram
    participant Caller as 调用块
    participant Stub as 调用桩
    participant Callee as 被调块
    participant Pad as 返回垫
    Caller->>Caller: 返回槽[L] = (L, Pad)
    Caller->>Stub: 宿主 bl(RAS 压入 Pad)
    Stub->>Callee: x30 = 逻辑返回地址 L,直接出口
    Callee->>Callee: guest ret:查返回槽[x30]
    Callee->>Pad: 命中则宿主 ret(RAS 预测正确)
    Pad->>Pad: 直接出口跳到 L 处的块
```

- guest x30 始终是逻辑返回地址 L;宿主返回地址只存在硬件 x30 与分支缓存里。
- 返回槽未命中(longjmp、协程切换、guest 改写了 LR)时走间接跳转的通用路径,结果仍然正确,只是这一次没有预测收益。

调用点的 L 已知四字节对齐；返回表基址按页对齐。定位返回槽使用 ADD 页基址和 BFI 位域插入两条指令，将 L 的低 10 位左移两位放入页内偏移；其低两位为零，结果等于 `((L >> 2) & 255) * 16`。不将下标写成原装载地址的常量，缓存归一化到 PC 0、换地址导入仍使用同一发射物。动态 BR/RET 的索引、表容量与清空规则不变。

### 间接跳转

`br xN`、`blr xN` 和未命中的 `ret` 查分支缓存的目标表:命中就直接跳到 canonical 入口;未命中再查两级 radix 跳转表,找到入口后补入目标表;都没有则交给运行时编译。

分支缓存(`a64shim/src/abi/branch_cache.rs`)在 `EngineTlb` 里占两个 4 KiB 页:

| 表 | 键 → 值 | 用途 |
|---|---|---|
| returns | guest 返回地址 L → 返回垫 | 调用/返回配对 |
| targets | guest 目标 PC → canonical 入口 | 间接跳转 |

两张表各 256 项,直接映射,下标是 `(pc >> 2) & 255`。空槽的 PC 取一个不可能落在该下标上的值,所以查表不需要额外的有效位。缓存属于执行线程,随代码 generation 变化整体清空,不跨线程共享入口指针。

### 已知目标的间接跳转

`adr/adrp` 加常量偏移得到的地址再 `br`,冷编译时由常量传播折叠成直接出口。来自内存的目标保持动态,不做截断或对齐。

## 指令覆盖

| 类别 | 处理 |
|---|---|
| 普通整数、浮点、NEON、LSE 原子 | 原样发射(必要时只换基址或引擎寄存器) |
| `mrs/msr tpidr_el0` | 读写 guest TLS |
| `svc` | 结束块,交给 Sentry |
| `isb`、`ic ivau` | 结束块,触发源码页失效,见 [源码一致性](consistency.md) |
| `wfe`、`wfi`、`yield`、`prfm` | 按允许立即完成的语义当作 NOP,guest 线程不会停在宿主 WFE 上 |
| HINT 空间的 PAC(`paciasp`、`autiasp` 等) | NOP。guest 不暴露 PAuth,与 gVisor 的 HWCAP 一致 |
| 其他 PAC、SVE、SME、MTE、MOPS、系统指令 | 拒绝,guest 收到 SIGILL |

## 参考实现

| 参考 | 借鉴的机制 |
|---|---|
| [MAMBO 直接链接](https://github.com/beehive-lab/mambo/blob/dcdf19a751092c18cccc1e31fea684dfc599c8b8/arch/aarch64/dispatcher_aarch64.c#L60) | 目标发布后回填直接跳转 |
| [Frida Stalker backpatch](https://github.com/frida/frida-gum/blob/344b451d417d55fc6b4a6c490ce625cb68fcd38f/gum/backend-arm64/gumstalker-arm64.c#L3964) | 动态目标的小缓存与快慢路径分离 |
| [QEMU TCG 源码对照](qemu-tcg.md) | 直接出口回填、user-mode 目标缓存、编译期常量折叠与活跃性分析的取舍 |
| [Box64 地址计算与 CALLRET](https://github.com/ptitSeb/box64/blob/d58d619e84e03282326e8a26c2cbfe749931b5f8/src/dynarec/arm64/dynarec_arm64_helper.c#L391) | 合法偏移交给硬件寻址;真实调用与普通跳转分开处理 |
| [DynamoRIO drreg](https://dynamorio.org/page_drreg.html) | 应用值与临时值分开,不重复写回未改变的寄存器 |
| a64dbt(只读) | 基址复用、回边复用、SP/偏移吸收;正确性独立核对 |
