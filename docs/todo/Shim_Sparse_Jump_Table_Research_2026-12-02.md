# Shim XOR 稀疏跳转表：利用闲置宿主虚拟地址空间加速 A64 分派

## 1. 定案

使用 executor 闲置 VA 中的 **32 GiB** 建立 A64 XOR 编码稀疏跳转表（SparseJumpTable）。它以 guest PC 的低 32 位直接索引一个 AtomicU64，一次读表即可还原完整宿主代码入口；其余地址位用于精确核对目标。表基址在代码发布时修补到一条 MOVZ 指令中，消除当前 Frame 中表基址的依赖载入。不改变 336 GiB guest 地址窗口、Sentry、现有 Artifact 组织或 Arena 预算。

相比 main，A64 寄存器目标命中仍为 7 条指令，但由两次串行数据载入变为一次；Frame/Home 目标由 11 条变为 8 条，同时去掉 scratch 的 store/reload。32 GiB 使直接映射索引的重复周期从 64 KiB 扩至 4 GiB。x64 寄存器目标原来只有 6 条，本方案不替换 x64。常数出口仍为两条指令；区域内部直接边不动。暂不改 bridge.S。

这就是本课题保留的唯一大 VA 候选，替代前一版需要单独解码 Arena 偏移的方案。数学正确性与发射指令数已经验证；是否值得作为产品默认，必须通过真机 A/B。若无收益则删除实验，不保留永久第三套分派路径。

## 2. 当前代码依据

对照 main [874f881](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/874f8814978550bad0c82f1e67bbe3b49ed9f5f5)。

| 位置 | 现行契约 |
| --- | --- |
| [attach.rs](../../shim/src/runtime/hosted/attach.rs)、[reservation.rs](../../shim/src/runtime/memory/reservation.rs) | 先预留 336 GiB guest 和 stub；匿名 MAP_NORESERVE；实际地址依设备而变 |
| [state/control.rs](../../shim/src/state/control.rs) | guest PC 范围为 39 位；A64 按 4 B 指令粒度；每线程 L1 为 2^14 个槽 |
| [backend/control/native.rs](../../shim/src/backend/control/native.rs) | A64 寄存器命中 7 条，Frame/Home 11 条；x64 寄存器 6 条；只使用 x16/x17，保持 NZCV |
| [arena.rs](../../shim/src/runtime/arena.rs)、[native/executable.rs](../../shim/src/runtime/native/executable.rs) | 产物起点 64 B 对齐；native_entry = RX 基址 + 产物偏移 + chain_offset |
| [backend/compile.rs](../../shim/src/backend/compile.rs) | chain label 在空 assembler 上、enter_aliases 之前登记，当前正常可衔接产物的 chain_offset 为 0 |
| [hosted/code.rs](../../shim/src/runtime/hosted/code.rs) | Arena 24 MiB；Code 持有已准入及退役产物，既有执行许可保护其生命周期 |
| [native/table.rs](../../shim/src/runtime/native/table.rs)、[native/lookup.rs](../../shim/src/runtime/native/lookup.rs) | 权威两级表、私有 L1、准入/撤销/回收机制 |

两个必须遵守的历史结论：

- [9508623](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/9508623e4b3a6ce1670efd08c06d473f82d94d4d)：引入线程私有 L1 前，A64 L1 dTLB refill 是原生的 13 倍，其中约 30% 在查表序列。大表不能以静态指令数替代 dTLB 和 cycles 测量。
- [381cfcb](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/381cfcb4ae4738633708b019faf06f70d7efaaf9) 与 [f8d7f66](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/f8d7f66fe4c8a71e9651ec372bfb29541dbd5559)：336 GiB 是 V8/wasm 连续 VA 需求；旧 38 位跳转表漏掉高地址 libc/ld.so 曾造成严重回退。不得缩窗口或截断高位目标。

## 3. 表布局及精确编码

- 每个 executor 一张 A64 表，2^32 个 8 B 原子槽，共 32 GiB VA（有效对齐 A64 槽 2^30 个）。
- 表基址 T 按 4 GiB 对齐，T 非零且整个映射有效；在 39 位宿主 VA 中可用一条 MOVZ X17, #(T>>32), LSL #32 生成。先完成现有 guest/stub 和 Arena 预留，再申请 36 GiB 匿名私有 RW/NORESERVE 映射并裁掉两端余量，复用 Region::aligned 的做法。只保留 32 GiB，不覆盖其他映射、不硬编码 app_process64 位置。36 GiB 临时连续空洞并非所有设备已有保证，申请失败则使用 main 的发射路径。
- G 是完整 64 位 guest PC；H 是已准入的 A64 native_entry。投影的构造条件为 G<2^39、G%4=0、H 非零且 H<2^39、H%64=0。Arena 起点/末端范围与产物 chain_offset 在构造及发布时保证，不在热路径重复检查。若宿主是更宽 VA 且 RX Arena 位于 512 GiB 以上，不启用此编码。不能凭产物起点对齐假定任意内部入口也对齐。

```rust
const MASK: u64 = 0xffff_ff80_0000_003f;

fn index(g: u64) -> usize {
    g as u32 as usize
}

fn encode(g: u64, h: u64) -> u64 {
    h ^ !(g << 7)
}

fn decode(g: u64, word: u64) -> Option<u64> {
    let h = word ^ !(g << 7);
    let high = ((g as i64) >> 57) as u64;
    ((h | high) & MASK == 0).then_some(h)
}
```

槽地址为 T + 8 × index(G)。decode 的前提是从该 G 对应的槽读取 word，并且所有非零表项均经上述准入契约发布。64 位移位按截断语义，MASK 检验 bit39–63 与 bit0–5。

### 3.1 正确性证明

设槽中原表项由 G₀、H₀ 发布，查询为 Q，读取后的候选 D = H₀ XOR ((G₀ XOR Q) << 7)。

1. 同槽必有 G₀[31:0] = Q[31:0]，因此 XOR 移位后的低 39 位恒为零。D[38:0] 就是原生入口 H₀[38:0]，无需 Arena 基址、偏移解码或第二张表。
2. H₀ 的 bit39–63 恒为零，故 D[63:39] 精确反映 G₀ 与 Q 的 bit32–56 差异；高位掩码为零当且仅当这些位完全相等。
3. Q 的 bit57–62 经 ASR #57 落入 bit0–5；若 bit63 非零，算术移位符号扩展使高位掩码必非零。因为 OR 不能消除非零位，校验通过必有 Q[63:57]=0。G₀<2^39，同一部分也为零。结合前两步，Q=G₀ 当且仅当已发布的槽校验通过，且通过时 D=H₀。
4. 空表项 word=0 时，D=NOT(Q<<7)，低 7 位全一，必被低 6 位掩码拒绝。已发布 word 的低 6 位同样全一，故 word 非零，不与空值混淆。
5. 未对齐 Q 与任一对齐 G₀ 的低 32 位不同，不可能访问该有效槽。全位宽非法地址、同槽高位冲突都不能误跳。同址不同 ISA 由独立 A64 表的准入条件保证不会互跳。

一次自然对齐的 64 位 LDR 读取完整旧值或新值；没有共享 {Tag, Pointer} 双字撕裂，也不要求 LSE2、PAC、MTE 或额外常驻寄存器。此证明不依赖实际地址分布。冲突会造成 miss，而非错误命中。

## 4. 机器码与收益

寄存器目标 G 位于 xG（不是两个 scratch）：

```asm
movz x17, #TABLE_BASE_HI, lsl #32
ldr  x17, [x17, wG, uxtw #3]
eon  x17, x17, xG, lsl #7
orr  x16, x17, xG, asr #57
and  x16, x16, #0xffffff800000003f
cbnz x16, miss
br   x17
```

Frame/Home 目标先执行 LDR X16,[X28,#target_offset]，其后以 X16/W16 代替 xG/wG；ORR 在读取旧 X16 后才改写它，guest 目标仍保存在 Frame 原位。原恢复点覆盖整个出口；不改变 NZCV。AND 后不能用 W16 判零，否则会漏掉高位冲突；不能把 ASR 改成 LSR，否则会漏掉 Q[63]。

| 指标 | main | 本方案（命中） |
| --- | --- | --- |
| A64 寄存器目标 | UBFX/LDR/ADD/LDP/EON/CBNZ/BR，7 条 | 7 条 |
| A64 Frame/Home 目标 | 11 条，含 scratch store/reload | 8 条 |
| 寄存器目标的依赖载入 | Frame 基址 → LDP 表项 | 1 次 LDR 表项，基址为立即数 |
| 索引周期 | 64 KiB | 4 GiB |
| 常数出口、x64、区域内边 | 原有路径 | 不变 |

计数不含双方共有的 guest 状态提交。表项发布者直接写入投影，命中时不写私有 L1，不需要其 miss 回填的 DMB。

首次隔离实现：miss 转入完整现行 A64 LookupCache/两级表冷路径，不改变已有 miss 语义；仍保留其私有缓存及失效协议，不宣称已消除所有缓存写回。未对齐目标进入旧 radix 前必须拒绝并按真实 guest 对齐异常处理，避免现行 leaf_index 右移截断低两位。若主线每次均命中，寄存器型 sparse miss 多 6 条前缀，命中无静态指令数减少；Frame/Home 型 hit=8、miss=7+11=18，平均 18−10h，h>70% 才少于 main 的 11 条。必须分别测量动态命中率及实际 cycles。

## 5. 实施契约

1. **表所有权**：SparseJumpTable 与该 Code/JumpTables 同寿，复用 Region。权威两级表、Admissions::get、常数出口槽与 Code.entries 不变。首次实验只给 A64 动态生成码启用投影；x64、bridge 和无表独立执行保持原样。预留不可用、Arena 超出编码域时在构造时选择原发射模式，不在每个出口判断空基址。
2. **地址重定位**：发射 MOVZ X17,#0,LSL #32 占位并记录宿主表基址修补位置。发布到 Arena RW 别名时，核对指令模板并填入 T>>32 的 imm16，再执行现有 asm::publish 与入口准入；此后不修改机器指令。它不是 guest PC 重定位。持久缓存只存占位符和修补记录，缓存 Target/group 包含发射模式；不能把某个 executor 的 T 持久化或交给另一个 executor。修补后的机器码仍是普通 Artifact，信号按现有 Owner/RecoveryTable 找回。
3. **发布/撤销**：Arena::admit 在现有 Code 锁内完成权威准入及投影 Release store；只发布符合 G/H 约束的入口。同槽覆盖只替换投影，不撤销另一 PC 的权威条目。Arena::withdraw 在原撤销事务中以 CAS(encode(G,H),0) 撤下投影，保留同槽其他入口；同址替换、SMC、IC/DSB、映射编辑及 exec/复用遵循原有撤销规则。不得生成码自行写共享表，亦不得省去旧 L1 在冷路径仍需要的失效。
4. **回收**：现有执行许可保证已读旧入口的线程退出前原生代码仍存活。Arena::rewind 排空执行者后，随原表和出口槽同一阶段 MADV_DONTNEED 清空 32 GiB 投影；不逐页 munmap，不新增指令缓存维护、代际、IPC 或信号分派。普通 miss 不触发宿主信号。
5. **内存预算**：4 KiB 表页为 512 个原始槽，只含 128 个 A64 对齐入口，覆盖 512 B guest PC。它较 main 的 A64 权威叶分布稀疏四倍，可能增大 dTLB 工作集。首轮限制 2048 个已写页（8 MiB 数据页），页预算满时其余目标继续走原路径；清表后重置。末级 PTE 每触及 2 MiB 表区间约需 4 KiB，32 GiB 全触达上限约 64 MiB 末级 PTE（未计上级）。读匿名零页也可能产生 PTE，必须测 VmPTE、缺页、PSS。禁止把 32 GiB VA 误记为物理内存或称其没有物理代价。保持现有安全模型：新增 RW VA 增大越界 B+G 命中宿主映射的范围，优先在 guest 窗口以下可用洞预留（用普通 mmap 安全取得，不能抢占），验证边界故障与既有映射隔离契约。

## 6. 已验证证据与实施验收

本次重新执行独立 Python 全 64 位数学模型，固定随机种子 20261202，共 **500861 组**通过：正确命中、同槽随机高位、逐位翻转 bit32–63、任意 u64 空槽、256 GiB 上下及 336 GiB 边界，检查返回 H 与完整 PC 的等价性。测试使用 64 B 对齐且小于 2^39 的 H。上述代数证明覆盖任意地址，而非以随机测试代替证明。

实际运行 Clang `--target=aarch64-linux-android26 -march=armv8-a` 汇编与 llvm-objdump -d。以 T=0x3000000000（仅为编码示例）、x30 为寄存器目标，得到以下机器字：

```text
d2c00611  mov   x17, #0x3000000000
f87e5a31  ldr   x17, [x17, w30, uxtw #3]
ca3e1e31  eon   x17, x17, x30, lsl #7
aa9ee630  orr   x16, x17, x30, asr #57
92597a10  and   x16, x16, #0xffffff800000003f
b5000150  cbnz  x16, miss
d61f0220  br    x17
```

Frame 目标的 8 条序列也经同样汇编和反汇编核对。分支位移随实际产物布局改变。没有运行这些机器码、没有 Android 真机数据；不能宣称已证明端到端提速。

交给实现代理后的验收：

- 用原发射探针和真实 A64 执行逐 PC 恢复，测试相距 4 GiB 的冲突、上界、非法高位与未对齐、空槽、双 ISA、并发发布/同址替换/撤销、IC/DSB、回收及 executor 复用；低 VA 无法预留时原发射可用。核对发射物与冷路径、重定位及持久缓存复用，不以静态字串断言代替执行。
- 在同一真机 release、同一输入下交替测 main 和这一唯一候选，先分寄存器/Frame/Home 出口采集真实动态目标、L1 hit/miss、投影 hit/miss、cycles、instructions、branch miss、dTLB refill、PSS/VmPTE、attach 与回收。按 [性能研究标准](../testing/performance.md#优化分析的必需证据) 跑 call_chain、call_tree、callret、ibranch_mono、SQLite speedtest1、CoreMark、SciMark2、7-Zip；检查 fork/exec、Node wasm 大 VA 预留与完整 ARM64/x64 既有验收零回退。
- 对应热点必须有超出重复波动的 cycles 收益，完整程序无可重复的实质回退，内存和启动成本可接受。若 dTLB/缺页或 miss 成本抵消收益，淘汰。通过才讨论去除 A64 旧 L1；在此前不把隔离实验当正式产品优化。

**结论：32 GiB 闲置 VA 的 XOR 表具备精确正确性与明确的热路径结构收益；没有理由强行占满剩余空间，也没有证据批准 x64 版本。仅按上述 A64 候选实施并验收。**

本提交仅重写并重命名 todo 文档，未修改生产代码；未执行 Gradle qualityCheck、真机 A/B 或完整 baseline。
