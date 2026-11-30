# shim 闲置宿主 VA 与动态跳转优化：定案及实施门槛

## 1. 决策

**否决把 100 多 GiB 闲置 VA 直接做成全局一级跳转表并替换当前 LookupCache 的方案。** 在当前 39 位宿主 VA、336 GiB guest 窗口、A64/x64 双 ISA、API 26 和现行精确恢复契约下，完整无冲突平坦指针表放不下；折叠索引的共享稀疏表必须做精确 tag 校验，不能免费消掉当前热路径的查找成本。扩大 VA 可以减少冲突，不能推出 cycles 下降。main 已经有低成本的线程私有 L1，不能拿旧版每次两级查表的 11 条指令当作当前基线。

**批准的研究范围只有两类具体热路径：**

- 第一优先：对稳定的动态出口做调用点特化，复用现有数据出口槽与失效机制。寄存器目标命中 5 条，Frame/Home 目标命中 6 条；不需要巨型 VA。优先检查 A64 PLT 是否能严格复用 x64 的只读入口数据折叠机制；没有完整恢复与一致性证据时，使用带完整 PC 比较的特化，而不是猜测 GOT 永不变化。
- 闲置 VA 方向仅保留一个可证正确的隔离实验：**32 GiB 的 A64 PackedSparseJumpTable，只优化 Frame/Home 动态出口**，命中 9 条对 main 的 11 条，不动寄存器动态出口、x64、常数出口与权威两级表。它是用户提出的空间换时间假设中值得实际测量的一种实现，不是已经证明优于 main 的默认实现。若命中率、cycles、PSS 或 dTLB 不过门槛，整个实验删除，不留下第三套长期分派路径。

本文件不是实施许可，也不预报一个未经真机测量的百分比。数学上可以证明正确性、静态指令数和冲突条件；工程上可以确定所需的所有权、发布与恢复机制。端到端性能是否更优必须由下面的对照决定。当前结论是**不批准全局替换，不缩 guest 窗口，不恢复旧 a64shim**。如果只接受已经证实更优的正式实现，则本次不应修改 main 的生产代码。

## 2. 基线与历史证据

源码审查固定在 main 的 [d92c05f6b1c5359047b6e6e0164eaa61322a392f](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/d92c05f6b1c5359047b6e6e0164eaa61322a392f)，不是旧 a64shim，也不是 38 位跳转表。

| 位置 | 当前事实 |
| --- | --- |
| [attach.rs](../../shim/src/runtime/hosted/attach.rs) | 默认 336 GiB；承诺容量精确申请，最大 512 GiB；先 reserve guest/stub，再初始化 State |
| [reservation.rs](../../shim/src/runtime/memory/reservation.rs) | 匿名 PROT_NONE / MAP_NORESERVE 连续区，两侧各一宿主页保护带 |
| [state/control.rs](../../shim/src/state/control.rs) | GUEST_BITS=39，ROOT_SHIFT=20，A64 按 4 字节、x64 按任意字节索引；LOOKUP_BITS=14 |
| [native/table.rs](../../shim/src/runtime/native/table.rs) | 每 ISA 一张权威两级表；根 4 MiB，A64 叶 2 MiB、x64 叶 8 MiB；匿名按需提交 |
| [native/lookup.rs](../../shim/src/runtime/native/lookup.rs) | 每个执行线程每 ISA 16384 项，每项 {取反的完整 PC, 原生入口}，256 KiB；线程私有写回，撤销方清 tag |
| [backend/control/native.rs](../../shim/src/backend/control/native.rs) | 常数出口 2 条；寄存器动态出口 A64 7 条/x64 6 条；Frame/Home 另加 4 条 |
| [arena.rs](../../shim/src/runtime/arena.rs) | 双映射 memfd 代码区；64 字节对齐的产物；准入/撤销同步更新数据出口槽；回收前排空执行者 |
| [hosted/code.rs](../../shim/src/runtime/hosted/code.rs) | ARENA_BYTES=24 MiB，唯一权威准入目录与产物生命周期 |
| [state.rs](../../shim/src/state.rs)、[bridge.S](../../shim/src/runtime/asm/bridge.S) | x27=guest 窗口基址，x28=当前 Frame；A64 只有 x16/x17 可用于通用出口，bridge 共用现有查找缓存 |

历史证据（同一提交所含多项改动的结果不得拆成某一单项的加速比）：

- [0e3aae2](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/0e3aae259fc45e1bdb398a1a7e6d47776309d297)：哈希分派换为两级表，A64 LuaJIT binary-trees 9.2→6.35 s。
- [129ee59](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/129ee593e771f0cb035ee9ab2e3864512c990e64)：常数出口由 11 条缩到 4 条。[af99b75](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/af99b750f190aac0aa81ee5674c866ea8a741810) 后为 2 条。
- [9508623](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/9508623e4b3a6ce1670efd08c06d473f82d94d4d)：A64 L1 dTLB refill 曾是原生的 13 倍，约 30% 落在查表序列，故引入每线程紧凑 L1。该提交 x64 speedtest1 −2.8%、A64 −0.8%；扩大分散访问集合可能逆转这项收益。
- [381cfcb](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/381cfcb4ae4738633708b019faf06f70d7efaaf9)：YAL-AL10 最大连续洞实测 347.5 GiB。为 Node/V8 wasm 的地址预留保留 336 GiB（最坏 ASLR 条件需至少约 328.1 GiB）。余下地址空间不是允许挤占 guest 的预算。
- [f8d7f66](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/f8d7f66fe4c8a71e9651ec372bfb29541dbd5559)：38 位表漏掉高地址 ld.so/libc；改 39 位后 dash 20000 次算术循环 4.93→1.72 s。新方案不能让高地址变成固定慢路径。
- [d51f260](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/d51f26020459f0e026e37287c94db15986aca627)：现行 x64 入口单指令折叠 PLT 与 bridge 读取。[coherence.md](../shim/coherence.md#折叠的-guest-数据) 已有写保护、Reads 和失效契约；不是待重新发明的机制。
- [f63e1b9](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/f63e1b97c23e30a3c604b00d9de1b5524bbc4f4d)：旧 a64shim 的 BL/RET 配对、线程目标表、延迟直连组合使 call_chain 11.44×→2.85×，ibranch_mono 3.77×→2.90×，callret 2.94×→3.01×（均为相对原生耗时）。只能说明调用和分支预测值得分离归因，不能把组合收益归给返回预测或跳转表。
- [3d2b05a](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/3d2b05a0e1e8e54512d774900d12fe0ae454e6c0)：现行 shim 已做区域内部直接调用/已知返回点比较，跨产物才查表。不得把区域内部 1 条 B 的收益算入本课题。

[现有性能结果](../results/shim.md#归因) 中旧产物 speedtest1 A64 的跨产物出口约占退休指令 18%，含 PLT、VDBE 与返回；这不是当前 main 的 cycles 占比。测量先重建归因。不要以为整个 18% 都是可消除的查表。

## 3. 数学边界：为什么不能无条件胜过 main

### 3.1 容量下界

令 G 为 guest PC、H 为宿主翻译入口、C=336 GiB。A64 候选入口数 C/4，x64 候选入口数 C。预留虚拟空间并不需要等量物理内存，但虚拟地址范围仍然必须容纳可直接寻址的槽位。

| 每入口固定槽宽 | A64 全域 | x64 全域 |
| --- | ---: | ---: |
| 8 B 原生指针 | 672 GiB | 2688 GiB |
| 4 B 压缩地址 | 336 GiB | 1344 GiB |
| 2 B 索引 | 168 GiB | 672 GiB |
| 1 B 索引 | 84 GiB | 336 GiB |

24 MiB 原生代码区若以 4 B 为基本可寻址单位，需要 23 位编码；即便约束所有准入入口均为 64 B 对齐，也需要 19 位编码（24 MiB/64=393216，另有空值）。因此一个字节或两个字节不是任意原生入口的通用编码。对这种固定宽度、独立、可直接读取的槽布局，100 多 GiB 不足以同时实现双 ISA 全域覆盖、无冲突、直接寻址和任意入口表示。此下界不否定动态完美哈希或分层结构，但那些结构需要查找/校验、更新或布局成本，不能假定为零。

只索引实际准入入口可行，但必须保证任意 64 位动态目标（包括无效地址、未对齐 A64、x64 非规范地址以及跨 ISA）不能命中别的入口。不能用“代码实际上很少”免掉 tag。

### 3.2 现行命中路径（不含 guest CALL 写 LR、RET 弹栈、规范现场提交等共有工作）

A64 寄存器目标：

```asm
ubfx x16, xG, #2, #14
ldr  x17, [x28, #lookup_a64]
add  x17, x17, x16, lsl #4
ldp  x16, x17, [x17]
eon  x16, x16, xG
cbnz x16, miss
br   x17
```

x64 把前三条换成 LDR + BFI，故 6 条。Frame/Home 在此基础上多读一次目标、保存入口、重读目标、重载入口，共多 4 条。常数目标是 LDR literal + BR。

main 的 L1 是软件直接映射缓存，而不是每次遍历权威表。单一稳定目标重复执行时，预热后 main 每次都命中；更大的表不会产生额外命中。相反，交替执行低位索引相同的两个不同目标会反复触发 main 的两级查表和带 DMB 的缓存写回，此时扩大索引能获益。这两个合法工作负载足以否定“巨大表对所有输入都更快”的结论。

### 3.3 不采用的捷径

- 只按低位寻址，不核对完整 PC：同槽 alias 可以跳到错误的 guest 代码。仅校验低 39 位也不够。
- 共享表使用 LDP 读取两个由不同线程更新的字：main 的线程私有协议不能直接搬过去。Arm 的 [A64 指令集指南 §19](https://documentation-service.arm.com/static/68cd1a81cccf2a5517018d62#page=39) 规定普通 LDP/STP 为两个访问，整体单拷贝原子性依赖 FEAT_LSE2 等条件；API 26 不要求该特性。
- RX 跳板：A64 仅为每个候选入口放一条 4 B 指令便需要 336 GiB，x64 更大；B 的范围约 ±128 MiB。并且会改变当前“只修改出口数据、不修改已发布指令”的跨核失效与恢复设计。否决。
- 以 SIGSEGV 代替正常 tag 判定或未准入慢路径：不能把错跳到宿主可执行映射当作 miss，也不能假定取指异常能找回原出口的恢复点。保留正常冷出口。
- 强制低 4 GiB RX Arena、额外占用 A64 常驻寄存器、移动 app_process64、削减 guest 容量、改变 Sentry mmap 地址策略：均无必要，且引入与本优化不成比例的约束。否决。

## 4. 空间换时间的唯一保留实验：A64 PackedSparseJumpTable

### 4.1 布局与数学证明

一个 executor 一张表，只有 A64。2^32 个 8 字节原子槽，总 VA 32 GiB；普通匿名私有 RW/NORESERVE mmap，不需要 32 GiB 对齐，也不需要修改 guest/stub 的映射。低 32 位原始 PC 直接作索引（故 A64 合法入口只使用每四个槽中的一个；有意用 VA 省一条归一化指令）。重复周期 4 GiB，不是 guest 地址上限。

设 A 为当前 Arena RX 基址，D=H−A，0≤D<24 MiB；M=2^33−1。

```rust
const MASK33: u64 = (1 << 33) - 1;
fn index(g: u64) -> usize { g as u32 as usize }
fn encode(g: u64, d: u64) -> u64 {
    // 仅准入已验证的 A64 对齐入口及 Arena 内真实原生入口。
    (d << 33) | (!(g >> 32) & MASK33)
}
fn matches(g: u64, word: u64) -> bool {
    (word ^ !(g >> 32)) & MASK33 == 0
}
fn offset(word: u64) -> u64 { word >> 33 }
```

槽地址 T+8×index(G)。低 33 位是完整高 32 位 PC 的反码加一个有效位；高 31 位是原生字节偏移。D 无需缩短 Arena，24 MiB 远小于 2^31。

证明：

1. 同槽意味着两地址低 32 位相同。若 matches 成立，完整高 32 位也相同，因此 G 完全相同。合法 A64 入口只准入 G%4=0 的槽，未对齐 G 不可能命中另一个对齐入口。
2. G 为任意 u64 时，G>>32 的 bit32 恒为零，故匹配 tag 的 bit32 恒为一。匿名全零槽必不匹配，即便 G=0xffffffffffffffff。发布的 word 永不为零。只使用 32 位反码 tag 会在高 32 位为全一的目标与空槽之间发生假命中，明确不用。
3. 匹配时 word>>33 恰为 D，H=A+D；槽是自然 8 字节对齐的 AtomicU64。生成码一次 LDR 读到整个旧值或新值，不可能拼出另一个 PC 的入口。
4. 所有有效入口只来自 Code 准入；匹配即获得某个已发布且受执行许可保护的产物入口。tag 不承担源码校验，沿用 main 的事件驱动一致性。
5. 大表索引比 main A64 的 14 位指令索引严格细化：对齐 PC 若在新表冲突，则它们相差 4 GiB 的整数倍，也必在旧表低 64 KiB 周期内冲突。但共享表跨线程竞争且发布序列与私有 L1 不同，不能把这个集合包含关系误称为运行时命中率的普遍支配。

本次以独立 BigInt 模型做了 100450 组边界和确定性伪随机同槽比较：覆盖 256 GiB 上下、39 位边界、u64 高位全一、零偏移、24 MiB 末端、空槽、同槽不同高位。全部满足无假命中和偏移往返；这不是 Rust/设备测试，也不是并发硬件验证。上述全域证明不依赖随机样本。

### 4.2 精确发射与边界

在 A64 的 ExitTarget::Frame/Home 上，保持原目标位于 Frame，使用 x16/x17，不改变 NZCV：

```asm
ldr  x16, [x28, #target]         // 原始 64 位目标
ldr  x17, [x28, #sparse_base]
ldr  x17, [x17, w16, uxtw #3]   // 单字原子槽
eon  x16, x17, x16, lsr #32
and  x16, x16, #0x1ffffffff
cbnz x16, old_lookup
ldr  x16, [x28, #arena_rx]
add  x17, x16, x17, lsr #33
br   x17
```

这里不能省去 AND 的第 33 位检验，不能将 CBNZ X16 改成 W16，也不能把原生 Arena 基址假定为 x27。原来的 guest PC 仍在 Frame/Home 原位，cold label 和每个 state point 用现有 Target/TargetHome 恢复。miss 回到原 L1 发射，不直接回 Rust；高地址碰撞仍可由 main 命中。对未对齐 A64 的冷查表必须先拒绝，走既有 guest PC alignment fault/冷取码语义，不能让原 radix 的 leaf_index(pc>>2) 截断低位产生对齐入口。当前 table_exit 与 JumpTables::lookup 只显式检查高位，需用真实 BR/RET 未对齐探针确认并补齐这一契约，不能把未对齐输入当成已由调用方验证。

| 路径 | main | 稀疏候选（全量替换时） | 实验实际启用 |
| --- | ---: | ---: | --- |
| 常数出口 | 2 | 2 | 不改 |
| A64 寄存器 | 7 | 8 | 不改（否决替换） |
| x64 寄存器 | 6 | 8 | 不改（否决替换） |
| A64 Frame/Home | 11 | 9 | 9，减少 2 条及 scratch 的 store/reload |
| x64 Frame | 10 | 9 | 不改；不为少 1 条引入另一张 32 GiB 表 |
| 区域内部直接边 | 1 | 1 | 不改 |

在 main 对应目标全部 L1 命中的保守对照中，sparse hit=9 条，sparse miss=6 条前缀+main 11=17 条。令 h 为动态次数加权的稀疏命中率，则平均 17−8h；只有 h>0.75 才少于 main 的 11 条。这个阈值只是退休指令数的必要筛选（假定原路径均命中），不是 cycles 通过线。真实 main miss 成本必须一并计数。主机基址读取、表页 dTLB 和分支预测都有独立成本。

不改成 RX Arena 贴 B 的方案。将偏移改为相对 x27 的有符号 31 位字节差在几何满足时可省一次 LDR，但必须把 RX Arena 约束在 B±1 GiB，处理额外映射和持久缓存发射条件。现有 336 GiB 布局是优先约束，为一条指令改窗口分配不合算。

### 4.3 发布、撤销、资源与生命周期

- 权威仍为 JumpTables，稀疏表只是可丢弃的准入投影，不拥有 Artifact；不改变 Admissions::get、Code.entries、SMC 协议或常数出口槽。挂在现有 Code/Arena 生命周期，不增加 Sentry IPC，不增加跨语言布局。
- 创建：先满足 guest/stub 预留和现有 Arena，后申请 32 GiB。以实际 mmap 和 /proc/self/maps 验证拥有范围，不能把历史中 40 KiB app_process64 的位置、100 多 GiB 的洞或两洞顺序写死。API26 不依赖 MAP_FIXED_NOREPLACE，不用 MAP_FIXED 抢占任何已有宿主映射。若申请失败，仅关闭这项实验，原 336 GiB 和原路径完全不变。关闭时必须发射原路径，不得对空 sparse_base 做访存；实验发射条件计入编译条件/持久缓存分组。
- 发布：在现有 Code 锁内，完成当前机器码发布及准入后，按 G 算槽，以 Release store 写完整 word。若撞槽，覆盖投影中的另一个目标不会撤销其权威准入。生成码只读，不在 miss 后写共享表。没有额外 cache generation 和新写回屏障。
- 撤销：在同一个 Code 锁内，在撤下准入的事务中按旧 G/H 编码 compare_exchange 到零；撞槽后不清别的目标。与原表一致，已读取旧入口的执行线程由现有执行许可和 retired 产物保护到静止点。映射编辑、x64 写保护、A64 IC/DSB、折叠 guest 数据失效、重入、exec、复用与回收均走现有撤销契约；只有 A64 入口投影受影响。若一次操作不再允许进入旧代码，投影必须同时撤下；不增加新的同步放宽。
- 清空：全部执行者排空后，清零投影/MADV_DONTNEED；与 Arena::rewind 的清表、出口槽复位同一阶段。回收时不得复用仍被读取的入口。撤销时不 munmap 单页，不把普通查询变成故障路径。没有每页 VMA。
- 信号：每条新生成码在原 Artifact 范围内；保持当前恢复点、pending/exit 信息和 x16/x17 scratch 契约；不能把宿主 table fault 当作 guest fault。bridge.S 不动。
- PSS：32 GiB 只代表 VA。4 KiB 页可容纳 512 个物理槽、128 个对齐 A64 候选入口；N 个写入分散在 N 页时为 4 KiB×N。末级页表每个触及的 2 MiB 区间需 4 KiB PTE 页，全域触达约 64 MiB 末级页表（另有上级表）。读零页也可能建立 PTE。单纯限制写入页数不能约束所有页表成本。24 MiB Arena 的最小 64 B 产物对齐最多约 393216 个驻留产物，若每个落在不同表页，理论私有数据页可达约 1.5 GiB。必须测量，不以 MAP_NORESERVE 宣称没有物理代价。
- 首轮实验限制最多 2048 个已写入表页（8 MiB 私有表数据），在 Code 锁内用已触达页集合记录；预算满的页不投影，保留 main。此为手机实验预算，不是已有产品阈值；仍要记录 VmPTE 与读取未提交页造成的 fault。不得为降低统计值把物理开销转给另一个进程。
- 安全边界：现有 DBT 访存只做 B+G，窗口外没有逐次检查。新增宿主 RW VA 会扩大越界命中宿主映射的范围。不能改变项目声明的安全模型，也不能声称新表是隔离保护。优先使用不与常规正向 guest 越界相邻的空洞；验证负地址/溢出/边界故障及所有 host 保留区。不能通过放宽语义来换性能。

实验范围之所以不包含寄存器 RET/BR：8 条已经长于 main 的 7/6，且共享表打散 dTLB 工作集。在真实 A64 Home/Frame hit 有可测收益前，不扩大到其它出口，不实施一次全局替换。

## 5. 高频函数目标：确定更短的方向

用户目标不是占满闲置 VA，而是压低频繁函数调用成本。已知稳定目标的特化是比全局稀疏一级表更有价值的方向。

对单态动态出口，编译/重编阶段固定完整 expected PC，运行时只修改已有 Arena 所有权的 8 B 入口数据槽：

```asm
ldr  x16, expected_pc_literal
eor  x16, x16, xG
cbnz x16, generic_lookup
ldr  x17, native_entry_slot
br   x17
```

expected_pc_literal 在产物存活期间不可变，native_entry_slot 按现有数据槽机制发布、撤销到本地离场桩。因此无共享双字撕裂；无需 LSE2、无需补写机器指令、无需新 A64 常驻寄存器。Frame/Home 先读目标再读 expected，使用两 scratch 比较，总计 6 条；miss 从原目标恢复。x64 RET 的 pending pop 仍只在合法目标命中并提交转移后发生；若槽指向离场桩，必须按已有 PendingTransfer 的精确恢复契约处理，不能重复弹栈或把非规范目标当作已提交。这条专项优先在 A64 实施，x64 只有独立证明和收益后再进入，不能照搬 A64 的常数离场语义。

| 出口 | main hit | 特化 hit | miss 额外前缀 | 假定 main 都命中，指令数盈亏点 |
| --- | ---: | ---: | ---: | ---: |
| A64 寄存器 | 7 | 5 | 3 | h>60% |
| x64 寄存器 | 6 | 5 | 3 | h>75% |
| A64 Frame/Home | 11 | 6 | 4 | h>4/9 |
| x64 Frame | 10 | 6 | 4 | h>50% |

这些是相同出口的严格算术比较，不是整程序收益。用实测单态比例筛选，不为多态/随机返回加一层固定开销。不增加通用逐出口计数热路径；利用诊断产物/隔离实验收集 guest 目标分布。先选择稳定 PLT、间接调用、重复单调用点返回。以 cold rebuild 为特化入口，按已有 source/revision/执行许可发布和退役；不复活旧 a64shim 的多版本热升级机制。运行时特化的 expected PC 不能污染不绑定该 PC 的持久缓存；复用现有重定位/不持久化有运行时数据的契约。

对于 A64 PLT，优先核对 docs/shim/codegen.md 的四指令融合路径与 x64 已存在的 Reads 折叠：原 guest x16/x17 的可见值、GOT 首次读的故障点、信号恢复、 lazy binding、GOT 更新/共享别名写、非只读页、访问权限和现有 64 次写故障预算必须全部对齐。如果可折叠，在完整 guest 语义提交以后用 main 已有的 2 条常数出口，不引入单态 guard。若不能对齐则用以上 5/6 条特化或保持 main。没有必要为了这个目标预留 32 GiB。

原生 BL/RET 预测值得另做归因，但它不是本任务中共享稀疏表正确性的前提；不把调用点特化扩展为新的 shadow return stack 或直接指令热补丁。

## 6. 验证顺序与唯一合并门槛

先固定 main 与相同输入，按 [性能研究标准](../testing/performance.md#优化分析的必需证据) 做真机 release A/B。当前文档没有声称已完成该步骤。

1. 测 main。分别统计 A64/x64、寄存器/Frame/Home、直接/间接/RET、bridge、L1 hit、L1 miss/两级 hit、两级 miss、CPU cycles、退休指令、分支误预测、L1 dTLB refill。只在诊断产物计数，性能产物不留新增计数指令。采集准入和真实动态目标分布，离线重放相同 trace/失效事件得到 32 GiB 投影命中率、已写页数和冲突，不拿静态 PC 唯一数代替动态频率。重点核对高 256 GiB 以上的热点。
2. 首先构建调用点特化隔离候选；仅对动态高频、稳定的目标做受控实验。核对 emission 中实际指令数、恢复点和热/冷分支。若目标不稳定，不特化。
3. 仅当 main 存在显著的 A64 Frame/Home 热点，且离线重放预示超过 75% 的保守命中门槛并满足页预算，构建第 4 节单一稀疏候选，分别与未改 main、特化候选交替测，不叠加两种改动来混淆归因。
4. 正确性最小差分：同槽 G 与 G+4 GiB、低/高 256 GiB、336 GiB 边界、u64 全一/空槽、A64 未对齐 BR/RET、x64 非 canonical 与 pending pop、同址跨 ISA、同址替换、撤销碰撞方、并发发布/撤销/回收、SMC/IC/DSB、映射编辑、复用 executor；逐发射 PC 的真实通知和故障恢复覆盖 hit/miss。稀疏表实验在低 VA 失败时保留原路径。测试要检查真实执行结果，不能只断言字串或机器码条数。
5. 性能：原样 a64bench 的 call_chain、call_tree、callret、ibranch_mono 及多态/冲突、冷启动、递归、修改 LR/返回栈；cpubench 的 SQLite speedtest1、CoreMark、SciMark2、7-Zip；LuaJIT 仅作为 JIT 诊断；x64 bridge 与完整 Box64 验收；完整容器 fork/exec/复用与 Node wasm 大预留。不同核型分别记录，至少按仓库要求交替反转顺序、普通程序 3 轮；A/B 差异接近波动时增加轮次。不能使用旧 a64shim 的数据或模拟器结果宣称真机收益。
6. 资源：smaps 的 RSS/PSS、status 的 VmPTE、page fault、VSZ、VMA 数、地址洞/attach 成功率、退役和 rewind 的时间、线程数和 fork 多 executor 总成本。保持 336 GiB guest 容量，实际小洞余量留给正常宿主分配；禁止以降低 guest 容量换通过。
7. 合并线：数学/恢复/并发正确性与既有完整 ARM64 baseline、x64 Box64 官方测试零回退；对应隔离热点 cycles 有稳定收益，普通程序/完整容器无可重复的实质回退，真机内存和启动回收成本可接受。必须提供实际 emission、原始样本、源码/安装产物指纹和资源数据。若稀疏表只减少静态指令却提高 dTLB refill 或整体耗时，删除它；不保留实验性配置开关作为永久兼容。通过才讨论生产合并。

**最终定案：不能把“还有 100 GiB VA”当成“已有数学和工程上全面胜过 main 的跳转表”。全局替换已被反例及工程约束否决。已给出精确可执行的 9 条 Frame/Home 稀疏候选、5/6 条调用点特化，以及与 main 的严格比较和可淘汰的实施门槛。优先特化；大表仅保留一次针对性、可撤回实验。**

本次完成静态源码和 Git 历史审查、全域代数证明与 100450 组独立模型校验；未运行 Android/NDK 机器码编译、真机性能、Gradle qualityCheck 或完整 baseline。实际候选的性能结论仍为未测量。
