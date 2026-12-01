# Shim 性能优化后续：消除重复回收、地址计算与现场搬运

## 1. 定案及执行顺序

本次以 main 的 [2cbb956b](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/2cbb956bdc66313f35f9361aa621ff9e1f0f7696) 为基线，复核了实际源码及涉及文件的提交历史。该提交已经按真机 A/B 淘汰 32 GiB XOR 稀疏跳转表：A78 上 callret 慢 4.80%，cold_blocks 慢 19.36%，公开程序没有可靠净收益；其 dTLB、依赖链和缺页成本抵消了静态收益。**不恢复稀疏表，不修改现有 LookupCache 的热分派路径。**

以下是五项经过收敛的独立待办。优先实施前四项（各自提交），第五项在重入归因确有收益时做单独实验。不要把它们混在一个性能对照里。

| 顺序 | 决策 | 相对 main 已确定的优势 | 适用范围 |
| --- | --- | --- | --- |
| 1 | 修复：合并同代 Arena 满额回收请求 | 同代 N 个请求最多一次真实全局暂停和回收；正常原生执行不增加任何操作 | 并发编译、JIT、代码区满额 |
| 2 | 修复：整窗释放清掉旧跳转表叶与改写页历史 | 释放全部历史叶的 VA；旧地址空间不再污染新地址空间的 L2 缓存资格 | executor 归还、复用 |
| 3 | 实施：A64 连续标量访存复用 X16 映射基址 | 对 N 次符合条件的连续访问，2N 条变为 N+1 条；无新增常驻寄存器、访存、分支 | A64 原生计算 |
| 4 | 实施：内部 Frame 的 GPR 成对搬运 | A64 一次完整入退场减少 22 条、x64 减少 16 条 GPR 搬运指令 | 原生入退场、gate |
| 5 | 单独验收：Owners 页级 rank 目录 | 全局二分查找变为固定次数定位；24 MiB Arena 仅增加 96 KiB 目录 | 已准入入口重入、信号恢复 |

1、2 是确定的生命周期问题，直接修；3、4 的局部机器码工作量严格减少，实际性能按仓库标准验收。5 的算法优势成立，但发布和内存开销不是零，先确认 owner 查找在当前重入基线的占比，不将它作为计算热循环优化。本文不承诺未经测量的整程序提速百分比。

## 2. Arena 满额请求合并

### 现状与反例

[State::entry](../../shim/src/runtime/hosted/state/source.rs) 的普通发布和写故障单步发布都有 Arena 满额路径；在 Code 锁内返回 Entry::Full，后续 [State::run](../../shim/src/runtime/hosted/state/run.rs) 先检查中断、释放执行许可，然后调用 [flush_code](../../shim/src/runtime/hosted/state/synchronization.rs)。

[RunControl::suspend](../../shim/src/runtime/run_control/suspension.rs) 持 edit Mutex 发布 PAUSE、通知执行者并等待写许可。该锁保证两次回收不并行，却不合并已经过期的请求。

合法时序：A、B 持有读许可，分别在 Code 锁内发现同一代 Arena 已满，两者均通过 poll_interrupt（此时 PAUSE 尚未发布），归还许可后依次取得 edit。A 完成全局清空并恢复，B 随后无条件再次暂停并清空。若 A 或其他线程在两次暂停间发布了新代码，B 连刚发布的产物也会清掉。

这不是推测锁争用：源码允许上述时序。对于同一代 N 个已经产生的请求，最坏有 N 次暂停、N 次 Code::flush、N 次 unwatch_all 和 N 轮回收通知。

历史：[1c4e269](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/1c4e2696790917cccd96c3183fd255faeceafa5d) 引入整体回收，解决满额终止；[fff3e03](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/fff3e03483a6c8ba638a2afe31cbface60c73c36) 补充打洞及线程堆回吐。逐文件检查 run、synchronization、code 与 Arena 的后续历史，现有实现均未合并满额请求。

### 实现

- Code 持有一个 arena_epoch: u64，仅在 Code 锁内读写，代表代码区回收代际。两个 Entry::Full 构造点都在原持锁位置带出该代际，不能在释放许可后才取当前代际。
- 将已有 RunControl 暂停入口收敛为持 edit 后可先判断是否确需暂停的入口。flush_code(expected_epoch) 在取得 edit 后、设置 PAUSE 及 notify 之前，短暂取 Code 锁核对代际，随即释放 Code 锁。已变化就返回 Retry，不发送通知、不执行暂停、不调用 unwatch_all/collect。其余暂停调用保留原语义。
- 代际相同才按现有顺序暂停、排空、AS→Code 取锁并回收。每次成功的 Arena 重新开始（含整窗释放）在同一 edit/写许可内递增代际，先于 resume。保持原有错误处理；不能在清理尚未成功时将失败当作成功代际。
- Code 锁内不等待执行写许可，不持 AS/Code 锁进入 edit，维持现有锁序。现有 collect_epoch 是恢复后的线程堆收集通知，Code.revision 是源码编译条件，均不承担此代际职责。不得增加 per-entry 的代际判断或热分派操作。

证明：edit 使同代请求的核对与真实回收之间互斥；第一个成功回收把代际 e 变成 e+1，其余携带 e 的请求均在 PAUSE 之前被拒绝。因此每代至多一次真实成功回收；后来确实填满新一代的请求携带新代际，正常回收。对于已被整窗释放处理的旧请求，真实回收数为零。此改动只在原有 Full 冷路径新增一个代际值和核对。

验收：用现有一页 Arena 夹具造满额，两个线程以 barrier 在拿到同代 Full 并完成 poll_interrupt 后释放许可，确认真实 flush 数为 1；在第一个回收后插入新产物，旧请求不撤销它；覆盖普通发布与 transient 满额及整窗释放先行。独立模型已枚举 1–7 个旧请求的排列及整窗释放先行/不先行两种条件，共 11826 种，符合上述计数。实际并发 Rust/设备用例在实施时运行。

## 3. 整窗释放清掉跳转表叶和改写页历史

### 现状与成本

[JumpLayout](../../shim/src/state/control.rs) 的 ROOT_SHIFT=20、GUEST_BITS=39；两级表根各 4 MiB，每个叶覆盖 1 MiB guest 地址，A64 叶 2 MiB、x64 叶 8 MiB。

[JumpTables::clear](../../shim/src/runtime/native/table.rs#L193-L206) 对所有叶 MADV_DONTNEED 后清私有缓存。根槽与 leaves 的映射所有权仍在。普通满额回收保留这些叶有意义，同一地址空间会继续使用；但 [sync_code_after_edit](../../shim/src/runtime/hosted/state/mapping.rs) 在成功整窗 munmap 后也走相同 flush，甚至 Arena 已空时完全不走 flush。executor 空闲及后续复用继续持有旧叶映射。

若历史分配 A64 叶 L_A 个、x64 叶 L_X 个，仍预留的 VA 恰为 (2L_A+8L_X) MiB（根另计），与叶内有没有物理页无关。例：4096 个 x64 叶就是 32 GiB VA；不把这个例子当作设备实测叶数。重复地址空间/ASLR 可使历史叶数增长，39 位宿主 VA 是有限资源。

[Code::rewritten](../../shim/src/runtime/hosted/code.rs) 按逻辑页记录曾失效改写的代码。普通 flush 有意保留它，阻止同一 guest 的动态代码污染 L2；整窗解除映射后没有清它，另一个 guest 的同址普通 ELF 也会被误分类成动态代码、失去 L2 查询和写入资格。AddressSpace::unmap 已在 [projection.rs](../../shim/src/runtime/memory/address_space/projection.rs) 清除相交的 faults 计数；不重复建立这套清理。

历史依据：

- [0e3aae2](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/0e3aae259fc45e1bdb398a1a7e6d47776309d297) 建立两级跳转表。
- [129ee59](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/129ee593e771f0cb035ee9ab2e3864512c990e64) 的旧常数槽引用叶地址；[3108555](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/31085559200d6ef7b6b1a027e6471f37bacb3544) 已改为入口指针，解除此依赖。现在常数槽只存入口或本地离场桩，私有 L1 只存 PC/入口，冷查表暂存叶地址只在活原生调用内有效。
- [a55d9e0](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/a55d9e09f9a7ced9b035dbe25e9ef66d0a90bb9b) 的 rewritten 目的是同一 guest JIT 不进入持久缓存；jitbench 过去缓存线程占采样约 37%。不得因此在普通 Arena 回收中删 rewritten。
- fff3e03 已实现整窗清空 L1、回吐代码 memfd 和堆页，但没有释放历史叶 VA，也没有清 rewritten。

### 实现与所有权

只在成功 full_guest_unmap（现有逻辑：从 0 开始覆盖实际 guest 容量）并已持 edit、写许可、AS→Code 锁时执行地址空间释放；失败或部分编辑继续现有处理。明确区分同一 guest 的 Arena 回收与地址空间释放，不改变容量和热查表布局。

普通回收继续使用现有 clear；地址空间释放使用同一 reset/rewind 实现的释放分支：清私有 L1 与根槽后释放全部叶 Region，跳过针对这些即将解除映射的叶重复 MADV_DONTNEED。根映射基址与 JumpTables id 保持不变。必须先确认全部根槽已清零，再解除对应叶的映射；失败遵循现有错误/所有权契约，实际未释放的 VA 不计为收益。所有执行者排空、退出缓存已清和根清零是安全依据，不在运行中释放叶，不需要 RCU。

清除 Code.rewritten，并沿用现有 entries、retired、readers、admitted 和出口槽的清理。**即便 Code::is_empty() 为真，也必须执行根/叶释放和 rewritten 清除**；不能只在现有 if !code.is_empty() 分支追加。若已有非空 Arena，整窗释放与第 2 节共用同一次代际更新；只有元数据残留时仍完成地址空间重置，无需额外一次 Arena 打洞。保留共享 L2、取码探针和 executor 进程。普通满额回收保留同一地址空间的叶与 rewritten。

验收：预热 A64/x64 多个不相邻的叶，普通 flush 后叶仍在且重新发布可用；整窗释放后根槽为零、叶 Region 数量为零、旧区间从 maps 消失，同址的新稳定代码重新具备持久缓存资格。另测 Arena 已为空但叶/rewritten 非空的分支。比较反复归还前后的 VA、maps、叶数、PSS 与重启耗时，不用 RSS 变化证明 VA 回收。

## 4. A64 连续标量访存复用宿主基址

### 现状及历史

[register_base / mapped_address](../../shim/src/backend/memory.rs) 为普通基址带非零可编码位移的访存发射 ADD X16,X27,Xn，再以 X16 访存。SP 已经是 B+guest SP；普通零位移 load/store 已有 [X27,Xn] 一条路径，不能把它们计入收益。

[compile_block](../../shim/src/backend/compile.rs) 只为 x64 建立 Shadows。历史 [4249cfc](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/4249cfc696eebd79f9df912deea59095227b2c6f) 的旧 a64shim 已做块内访存 run 摊销；[a4fb899](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/a4fb899a76931786c64f33da6c2d95933b00ad73) 优化的是单次访问和写回；[4e98dc0](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/4e98dc0e1c26edb80dae1763b9e8c232228cf9be) 的 x64 双常驻影子在 YAL-AL10 release 7-Zip 得到 +8.5% MIPS，speedtest1 用时 −1.6%，CoreMark −0.9%。不能将 x64 结果转记为 A64 收益。

[历史 A64 speedtest1 归因](../results/shim.md#归因) 中窗口 ADD 约占退休指令的 10%（旧源码 8b23052），当前产物的可合并比例还需计数。无需复活旧执行端的钉住寄存器机制。

### 唯一实施形态

在编译期仅记录当前直线访存 run 的基址寄存器。不是新的寄存器分配器，也不引入额外常驻 GPR。第一版只覆盖满足全部条件的 A64 单标量 Load/Store：

- 普通 GPR 基址，不是 SP、XZR、保留寄存器或别名载体；非零立即数位移可以直接编码为该宽度的现有 LDR/STR 或 LDUR/STUR 位移。无索引、段、截断、前后索引或写回，ordering=Plain。
- load 目的为普通非保留、非别名载体 GPR，且不等于基址；store 源为同类普通 GPR 或 XZR。由 [transfer.rs](../../shim/src/backend/memory/transfer.rs) 和 [fault.rs](../../shim/src/backend/memory/fault.rs) 可知，此形态不需要 scratch 借用、旧基址保存或额外提交指令。仅选现有发射确为 ADD + 单条访存的形态。
- 只连续复用同一 guest 基址；在块内标签（包含调用续点）、非顺序 PC、其他指令、不同基址和任一不符合条件的指令处中断 run。区域入口初始无缓存。独占区域不进入此优化；x64、PLT、pair、SIMD、原子、cache maintenance 和 SP 不改。

首条沿现有 register_base 发射 ADD X16,X27,Xn；后续同基址直接返回 Rn=16，保留既有单条访存发射和 checkpoint。编译期决定是否省 ADD，不在已发射机器码上删除字节或修改恢复表。分支距离、重定位、恢复记录照常由现有发射过程产生。

```asm
// main：六条
add x16, x27, x19
ldr x0, [x16, #8]
add x16, x27, x19
ldr x1, [x16, #16]
add x16, x27, x19
str x2, [x16, #24]

// 优化：四条
add x16, x27, x19
ldr x0, [x16, #8]
ldr x1, [x16, #16]
str x2, [x16, #24]
```

正确性：在 run 的第一条执行时，X16=B+Xn（按现有 64 位运算语义）。白名单访存既不写 X16，也不写 Xn/X27；归纳可知每条后续访存的 Rn 与 main 中重算的 Rn 完全一致。各条访存的实际地址、访问宽度、顺序和副作用不变，不涉及把两条 guest 指令合成一次内存访问。每个访存保留本条 guest PC 的 memory checkpoint；数据故障不需要重建被覆盖的基址或索引。任何可直接进入的标签切断 run，Rust 恢复到 guest PC 时从该入口重新建立基址；不假定跨产物或跨信号后的 scratch 有效。

成本：N≥1 时 main 2N，优化 N+1，动态每走一次长度 N 的完整 run 省 N−1 条，N=1 完全不变。2/4/8 次访问分别从 4/8/16 条变成 3/5/9 条。没有新访存、分支、常驻寄存器或额外运行时元数据。应直接实现这条局部变换，暂不扩展为跨控制流的 A64 全局影子。

验收：使用现有发射和逐原生 PC 中断恢复夹具，核对同基址 run 的实际机器码与执行结果、其中一条真实故障及恢复后续跑；基址被 load 改写和第二条成为独立跳转目标时不错误复用。用隔离输入统计减少的 ADD 数、cycles，再跑 cpubench 四个普通程序及 JIT 诊断。若不同核的完整负载出现可靠回退，依据真实指令布局和采样定位后再决定保留，不用数学指令数掩盖周期回退。

## 5. 内部 Frame 的 GPR 成对搬运

[entry.S](../../shim/src/runtime/asm/entry.S) 的 shim_load_guest 和 [macros.S](../../shim/src/runtime/asm/macros.S) 的 shim_save_guest 对 X0–15、A64 额外 X19–26/X29–30 逐个 LDR/STR；Q 寄存器、宿主保存区和 x64 延迟记录已使用成对搬运。[Frame](../../shim/src/state.rs) 是 repr(C,align(16))，gpr 是从 offset 0 开始的连续 u64[31]。检查两个汇编文件完整路径历史，现有 GPR 搬运没有改成以下形式。[79099d3](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/79099d3f8e3a32738f491e1d7344e178506d4bb7) 优化的是 gate 状态直接传输及 source.S 复制（切换探针 298→262 ns），不是这两组 Frame 汇编。

仅配对自然 16 字节对齐的现有相邻 GPR，不改变 Frame 布局或访问内容：

- 两 ISA 公共：X0/X1、X2/X3 … X14/X15，偏移 0、16 …112。
- A64 额外：X20/X21、X22/X23、X24/X25，偏移 160、176、192。
- X19、X26、X29、X30 保留单条（偏移 152、208、232、240），不跨 X16/17/18/27/28 保留位；不改 x64 延迟记录。

所有 LDP/STP 的 imm7 × 8 位移可编码。完整入退场中仅这部分 GPR 搬运：

| ISA | 原 load+store | 新 load+store | 减少 |
| --- | ---: | ---: | ---: |
| A64 | 26+26=52 | 15+15=30 | 22（42.3%） |
| x64 | 16+16=32 | 8+8=16 | 16（50.0%） |

字节数、寄存器值、NZCV、同步顺序不变。Frame 是执行线程独占的宿主正常内存，不是 guest 内存；无需两项整体原子。现有 native entry 可被通知打断的区间在 guest 指令执行前，从原 Frame 恢复宿主而不是导出半装入的现场；leave 的通知只留下 pending，完整保存后再交付。保留这些汇编标签、发布顺序与 signal/DIT 行为，不改 guest PUSH2 的独立故障规则。

本次通过脚本逐项核对实际 main 中这 26 个 LDR 和 26 个 STR 的寄存器与偏移，再计算配对集合，结果正好为上述 11 对加 4 单项。实施仅改两处汇编，不扩大到共享 TC 或协议结构。验收使用现有原生入退场、DIT、bridge 和真实通知测试，分别测同一固定工作量的 boundary/getpid。LDP/STP 在不同微架构上可能分解为多个内部操作；确定减少的是退休指令，不是搬运字节或固定比例的 cycles。

## 6. Owners 查询：4 KiB 代码页 rank 目录

### 现状

[Arena::Admissions::get](../../shim/src/runtime/arena.rs#L410-L421) 在两级表得到已准入的原生入口后，通过 Mapping::owner 查找 Executable；[Owners::find](../../shim/src/runtime/arena.rs#L490-L496) 在全部已发布的有序 Owner 记录上二分。信号处理和跨范围原子续点也调用 owner。

[0e3aae2](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/0e3aae259fc45e1bdb398a1a7e6d47776309d297) 引入有序 owner 登记表，目的是信号按宿主 PC 定位产物而非给每条分支增加当前产物指针；[350e8a2](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/350e8a289ccf59d8da25883346a4f40b067de01f) 将已准入 Rust 重入变为无锁，从此 owner 查询也是普通 syscall 返回路径的一部分。保留无锁重入设计。32,768 条记录的全表二分约需 15 次比较，实际周期占比应单独测。

直接按每 64 B 粒度存指针虽能 O(1) 查询，却要 3 MiB 索引并按整个代码长度写指针，不采用。fff3e03 曾针对严重的 L1 内存放大收紧预算，不能反向恢复这类成本。

### 精确的低开销布局

保留现有 Owners 连续追加数组及其 len Release/Acquire 发布协议，只加一个逻辑 4 KiB 代码页目录。Arena 的每个产物起点 64 B 对齐，按向上取整的 consumed 连续追加，没有可重用的中间空洞。

每页 16 B，repr(C) 的两个字段：before_plus_one: AtomicU32（该页之前的产物起点数+1；0 表示尚未使用）与 starts: AtomicU64（页内 64 个 64 B 槽哪些是产物起点）。保持两字段自然对齐，不要求 128 位原子操作。24 MiB / 4096 = 6144 页；目录 6144×16 = 96 KiB，即代码预算的 0.390625%。已有 Owner 数组不扩容，不增加 Executable 字段。按 Arena 实际预算构造目录；4 KiB 是索引几何，与测试宿主页大小无关。

设宿主 PC 相对 RX Arena 起点的偏移为 x（保留 Mapping::owner 的现有范围检查）：

```rust
let page = x >> 12;
let slot = (x >> 6) & 63;
let prefix = u64::MAX >> (63 - slot);
let before_plus_one = directory[page].before_plus_one.load(Relaxed);
let starts = directory[page].starts.load(Relaxed);
if before_plus_one == 0 { return None; }
let count = (before_plus_one as usize - 1)
          + (starts & prefix).count_ones() as usize;
let index = count.checked_sub(1)?;
let owner = *published_owners.get(index)?;
```

published_owners 已先按现有 len.load(Acquire) 取得。Mapping::owner 随后仍检查 x-owner.start < executable.code_len()，拒绝末尾 64 B 对齐填充，不将 padding 当作可执行代码。

数学证明：before 是严格早于页起点的所有产物起点数；start bit 与产物起点一一对应。prefix 选取本页中不大于 x 的所有对齐槽。两部分之和恰为起点 ≤ x 的产物总数，其减一正是原 partition_point 返回的前驱下标。跨越多页但中间没有新起点时，starts=0，仍以 before-1 定位跨页产物。slot=63 时使用全位掩码，不移位 64。此算法在固定字长和索引布局上是 O(1)，不随全 Arena 产物数量增长。

### 发布与回收

Arena 是唯一追加写者。发布第 i 个产物（从 0 计）时：

1. 首个被新产物使用的页若尚未初始化，before_plus_one=i+1；若从上一产物延续已经初始化，保持其值。设置起点所在页对应 start bit。
2. 对新产物继续覆盖且首次触及的每个后续页，before_plus_one=i+2、starts=0（该产物起点在页前）。覆盖范围按 consumed，包括对齐尾部。每个新页仅初始化一次；每个产物只更新一个 starts，单写者使用 relaxed load/store，无需额外 CAS/RMW。
3. 沿用发布 Owner 和 len.store(Release) 的现有顺序：目录相关字段和 Owner 均在 len 发布前完成。消费者 acquire 后读取；在同一页追加的未来起点严格大于现有有效 PC，不影响该 PC 的前缀 rank。即使读到以后追加的 bit，也只会影响未发布范围的查询；使用已发布长度和原 code_len 范围检查限制结果。只有现有执行许可保护的活产物或仍持有 Arc 的合法 PC 才可解引用 Owner 中的指针，不放宽旧的对象寿命契约。
4. rewind 保留已知产物边界之前的前缀；全体执行者已排空后清目录并由保留的 Owner.start、下一个 start 或 mark 重建。正常 Hosted 回收仅保留取码探针，重建量很小。保留原截断和内存回吐，不为目录再建独立回收协议。

发布新增每产物一次 start mask 更新，每代最多初始化 6144 个目录页记录。没有 guest 代码改动、热分派附加指令、额外全局锁或双字原子性要求。query 增加固定的目录字段读取与 popcount，仍要读 Owner；小 N 时不保证比二分快。优先用实际成品反汇编及 cycles 核对 count_ones 的展开，不把复杂度直接换算为耗时。

本次独立 JavaScript 模型以全表二分 + code_len 为参考，与上述目录在顺序发布、跨页、尾部 padding、bit63、旧 len 下的有效 PC、回收保留前缀后再次追加场景对照，共 205450 次查询一致，其中 42010 次检查了发布前缀、16 次模拟 rewind。模型验证索引等价性，不替代真实并发发布/信号恢复测试。

验收门槛：先测当前 Admissions/owner 成本以及活产物数量分布；若 owner 只占可忽略时间，不实施。若确有重入成本，再做这一版目录的隔离对照（不是 3 MiB 指针表），测 owner 查询、发布耗时、PSS、冷启动和完整 syscall 往返；保留现有 owner 信号恢复、跨线程晚发布和 rewind 测试，新增一个跨页/填充/回收的行为用例。只有对应真实重入负载有稳定净收益才保留。

## 7. 验收与范围

按照 [性能测量方法](../testing/performance.md#优化分析的必需证据) 在同一冻结源码、相同输入与真机 release 产物上做独立 A/B，保存指纹、样本、发射物及计数。普通程序至少三轮交替；对照波动、首轮及热态分开。重点记录各改动直接消除的工作量：同代 flush 数与暂停次数、叶 VA 与错误的 L2 禁用标记、A64 地址 ADD 的动态次数、原生入退场指令及 cycles、owner 查询与发布周期。整程序覆盖 CoreMark、SciMark2、7-Zip、SQLite speedtest1；JIT 和并发用作诊断，不能以单一微基准代表产品。源码改动完成后更新相关设计文档，按仓库要求通过 qualityCheck、设备差分、现有 ARM64 baseline 与 x64 官方验收零回退。

此前 [Syscall_Performance_Analysis_2026-11-28.md](Syscall_Performance_Analysis_2026-11-28.md) 已记录 Sentry 写监视页的完成顺序和 I/O 扫描问题；不在本文另造一套通知或 syscall 优化，也不重新提出已经完成的 AS/Code 无锁重入、x64 基址影子、普通访存去屏障、跨产物延迟标志写回和已淘汰的大稀疏表。

**研究证据状态：** 源码及 Git 历史复核完成，回收时序和 rank 目录独立模型通过，GPR 配对按实际汇编逐项核对。本文只新增 todo，未修改生产代码；未运行 Android 真机 A/B、Gradle qualityCheck 或完整 baseline。实际性能结果待实现后的上述对照验收；不重新引入已经淘汰的实验。
