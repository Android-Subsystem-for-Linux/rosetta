# shim 的 Hosted 执行

[shim 概览](overview.md) · [代码生成](codegen.md) · [systrap 副本](../gvisor/systrap.md)

Hosted 是 shim 在 executor 进程中承接 gVisor systrap 的方式：经既定引导、共享消息页与控制连接，让未修改的 Go Sentry 把 A64 Context 交给 Rust 执行线程；执行线程取码、编译或复用产物、跨产物原生衔接，再把 syscall、故障和中断交回 Sentry。本页说明对象所有权、暂停与映射编辑、取码复用、原生分派和源码一致性。

## 所有权与生命周期

```mermaid
flowchart TB
    E[Executor：对外生命周期] --> J[线程句柄与 Start 闸]
    E --> C[控制 socket 取消端与 kill 接收端]
    E --> S[Arc State]
    J --> S
    S --> A[AddressSpace 与文件资源表]
    S --> M[双页 syscall Message 与 Queue]
    S --> R[RunControl：本地命令与执行许可]
    S --> B[Code：产物目录与 Arena]
    B --> X[entries：Executable 强所有权]
    B --> N[JumpTables：每种 ISA 的非拥有入口表]
```

`Executor` 持有原生线程的 join、一次性 Start sender、Wake 强引用和两个服务线程；线程只持 `Arc<State>`，不反向持有 Executor。UniFFI 导出 Executor 与四个方法，close 与 Drop 共用停止/join。

| 对象 | 发布、活期与失败 |
|---|---|
| Attach 的三个 FD | memoryFile、控制 socket、kill pipe（[执行端信号](../ipc/executor-signals.md)）；负值、重复或配置失败都释放已接管的副本。一个进程只允许一次成功 Attach |
| Bootstrap | 结构只来自 `proto/`；冷构造按生成的 Go ABI 核对 queue、ThreadContext、spinning 区、syscall 双页与线程槽 |
| 地址空间 | 初次承诺为零时申请 256 GiB 连续 VA，已有承诺则精确申请；两端保护页。失败返回实际错误，不降档。要求 4 KiB 宿主页 |
| syscall 服务 | 固定 R 请求页 / RW 回复页后启动，报告真实 PID/TID 与容量；协议沿用上游序号与 futex 握手 |
| 控制服务 | Ready 前同步核对 socket 与 UID，异步完成 P2P 认证与首次压力报告；构造不等待认证 |
| 执行线程 | Create 从未过滤的调用线程创建 pthread；线程内设置信号 mask、登记、控制 pipe、Wake、优先级与 [seccomp](../architecture/security.md)，成功后才返回 TID。Start 在 Go 完成 Msg.Init 后才打开，线程核对并固定 Queue/Msg 后领取 Context |
| 基础设施失败 | executor 角色的服务意外结束会真实终止进程，使 Sentry 获得死亡确认，不保留假活的 TID |

## 原生控制通知

Sentry 的中断 pipe 由执行线程自行绑定（[执行端信号](../ipc/executor-signals.md)）；Hosted 另建内部 socketpair（`Wake`）用于暂停与停止。两种通知都置一个**粘滞的待处理标记**，保留到 Rust 确认为止。生成码之间没有共享的分派例程：线程处在原生代码中时，PC 总在某个产物内，信号处理按代码区登记表找回该产物，按其恢复点精确离场；PC 在 Rust 或离场汇编中时只留下标记，由下一次入场门检查。返回 Rust 后再确认通知、检查 RunControl 与 ThreadContext.Interrupt。

## 暂停、入场与关闭

`RunControl` 是一个本地原子命令字（停止 / 暂停）加执行许可。执行许可覆盖取码、编译和整条原生链；AS 锁只用于映射或快照。

映射编辑先在 AS 锁下判断是否改变已有代码：范围内已有 guest EXEC，或范围越出 guest 投影时，按下图暂停全部执行线程。产物只取自 guest EXEC 页，宿主页从不带 EXEC，所以只授予 EXEC 或只改数据页的编辑不改变任何已准入产物的来源：与上游 stub 一样在执行线程运行时直接提交，不暂停；并发访存由内核在新旧映射之间原子切换，故障照常交给 Sentry。fork 后的地址空间重建几乎全是数据编辑，这条路径避免每次编辑都排空执行线程。

| 编辑 | 处理 |
|---|---|
| 改变已有代码 | 暂停、编辑、撤下范围内产物的原生准入、释放已撤销产物、恢复 |
| 只授予 EXEC | 持 AS 锁直接编辑，撤下范围内的原生准入，使新可读的缺边重验 |
| 只改数据页 | 持 AS 锁直接编辑 |
| 任一方式变为不可用 | 先置不可撤销的停止并通知；不暂停的路径下执行线程在收到通知前可能仍在运行 |

每次编辑后，仍可写可执行的 x64 监视页重新去掉宿主写权限，见[x64 自修改代码](#x64-自修改代码)。

改变已有代码的编辑保留暂停，不改用下文的产物撤销：内核在 mprotect/munmap 返回前完成 TLB 失效，此后任何线程都不能再执行旧页；只撤销时，仍在旧产物内循环的线程会继续执行已解除或已替换的代码，直到下一个产物出口。暂停只发生在这类编辑上。

改变已有代码的编辑顺序：

```mermaid
sequenceDiagram
    participant S as syscall 服务
    participant R as RunControl
    participant T as 执行线程
    participant A as AddressSpace / Code
    S->>R: 发布 PAUSE
    S->>T: 通知 Wake
    T->>T: 精确恢复 Frame / PC
    T->>R: 归还执行许可
    S->>R: 取得写许可
    S->>A: 编辑映射（含已提交的失败前缀）
    S->>A: 撤下范围内的原生准入，释放已撤销产物
    S->>R: 清 PAUSE，唤醒等待者
    T->>R: 重新取得许可，按恢复 PC 继续
```

暂停等待使用命令字上的 futex，没有周期超时。改变代码或授予 EXEC 的编辑无论结果（包括部分失败）都撤下范围内的原生准入；产物保留，下次从 Rust 入场时按实际字节与权限重验，未改变的直接重新准入。

每次从 Rust 入场的顺序是：确认旧通知 → 检查暂停/停止 → 读取并清除 ThreadContext.Interrupt → 原生入口。原生调用另持有[进程内原子排他](codegen.md#x64-原子访存)的会话许可；它覆盖普通访存，外层 RunControl 继续负责取码与映射稳定性，两者不修改共享 ThreadContext 协议。晚于检查到达的通知由待处理标记接住；内部的 Interrupted 保留 Context token，已形成的 syscall/故障照常回交。

关闭先置停止、取消未消费的 Start、shutdown 控制端点，再重复条件唤醒和内部通知，直到所有线程真实退出后逐一 join。无法兑现停止且仍有活读者时真实终止角色，不释放活线程正在使用的映射。

## 取码与产物复用

冷取码先核对逻辑 EXEC，再用同 PID `process_vm_readv` 读取当前 guest 投影的有界字节，保留私有 COW 与 EOF 尾页。首个字真实不可读时，用同一执行线程执行一条本引擎编译的 `LDR W0,[X0]`，以真实 SIGSEGV/SIGBUS 作为取指故障证据；无映射或无 EXEC 产生软件取指异常（虚拟 IABT）。

| 策略 | 内容 |
|---|---|
| 区域来源 | 冷入口读取入口所在的完整页，入口之前的同页循环也能纳入；独占区域按可达 PC 扩取所需的页。跨度上限见[代码区域](codegen.md#控制流与代码区域)；发布的 Source 只含实际译码的指令段 |
| 复用键 | `Code.entries` 以 `(入口 PC, ISA)` 为键，入口可位于来源中部；同一 PC 的 A64/x64 产物分别有 owner |
| 准入 | 从 Rust 入场时逐段核对 READ/EXEC 与精确字节，然后写入原生索引 |
| 缺边 | 独占活动路径可发布已知子图并记录缺边；缺边变为可读时撤销并重建。普通区域不登记缺边 |
| Arena | 每实例 64 MiB 双映射代码区，追加发布。满额时取得写许可、排空执行者，清空索引、entries 与已撤销产物，把分配点退回常驻取码探针之后，再按需重新编译（与 QEMU 的 tb_flush 相同）；这是唯一需要全进程暂停的回收。单个产物超过整个代码区才报错 |

持久缓存不改变上述 owner 与准入规则：命中只免编译，仍须在本进程 Arena 重新发布，并逐段核对实际来源。缓存路径由 Rust 从 Executor 的 dataDir 拼成 `databases/cache.db`，不按容器分区，也不经过 Sentry、Binder/D-Bus 或 Room。

| 持久层契约 | 当前实现 |
|---|---|
| 兼容身份 | 编译器指纹与完整 Target 决定 group；Source 按首段基址归一化，连同相对入口和 deferred 形成包键。候选先核对相对身份：同址直接复用，跨页平移 Source、入口、deferred、恢复 PC、原子续点和原子完成 PC；控制出口、LR 与 `Value::GuestPc` 的指令相对数据另有 `{代码偏移, 原值, 编码}` 记录，用于修补 MOVZ/MOVK 和 `Location::GuestPc`；常数出口的跳转表槽偏移按同一记录换算，固定两条指令，任何平移都放得下。普通绝对内存地址仍要求精确 PC，不盲目换基址 |
| 包内容 | 不可变 Artifact 的机器码、来源、Target、恢复点、原子续点与衔接偏移；磁盘负载带 XXH3-128 校验，解码后核对 Target、规范 Source、代码范围和恢复索引。校验或结构失败的包在加载后删除 |
| 线程与等待 | 后台线程打开 SQLite 并异步装载本组；执行线程只用 `try_lock` 查询有界内存索引，不访问或等待 SQLite。编码、写事务、touch 与淘汰都在后台线程；存储不可用时保留内存复用，不阻止本地编译 |
| 动态代码 | 曾因来源失效撤销过产物的页（JIT 一类运行时改写的代码）不查询也不写入持久缓存：内容不会在下次运行中重现，写入只增加后台 I/O。对应 Box64 DynaCache 只序列化文件映射。标记在进程内保留，代码区回收不清除 |
| 发布与预算 | 至少 8 条 guest 指令的产物经有界非阻塞队列发送；完整包在单个短事务插入或替换。内存索引上限 4096 项 / 32 MiB，数据库预算 256 MiB / 16384 包，单包上限 1 MiB；按 touched/id 淘汰最旧包并同时更新共享用量 |
| 验证与缺口 | 两个独立 Hosted 进程已共享同一 dataDir：test01 第二次运行记录 509 次实际命中，16 MiB SHA-256 记录 327 次，退出与输出保持正确；SQLITE_FULL 回滚新包并保持旧包与 usage 一致，事务 started/written/committed 三点 SIGKILL 后重开只见完整包。API36.1 Worker 测试确认容器删除与平台 `codeCacheDir` 清理不移除数据库。无普通绝对数据地址依赖 Artifact 已在新页实际执行，绝对 JMP/CALL、LR、本地 RET 续点、ADR/ADRP 和 LDR literal 均按新基址得到正确结果；同一 A64 gtest 列表的冷/暖两轮也通过。普通绝对内存地址的重定位和多块 bundle 仍未实现 |

热比较与取指探针是汇编叶函数（`runtime/asm/source.S`），只有它们的五个来源 load 点允许把 SEGV/BUS 修正为“不可读”返回；其他宿主访问的故障沿原处置链。

## 原生分派与发布同步

```mermaid
flowchart TD
    E[产物出口：恢复规范 bank，目标在寄存器或为常数] --> T{Frame.table 根与叶都存在}
    T -->|否| R[写 Frame.pc 与出口类型，完整离场，Rust 冷取码]
    T -->|是| H{叶中该 PC 的入口非 0}
    H -->|否| R
    H -->|是| A[BR 到目标产物入口]
```

每种 ISA 一张两级**跳转表**（对应 Box64 的 jump table）：根以 guest PC 的 bit 20–37 索引叶；A64 叶以 bit 2–19 索引（2 MiB），x64 叶以 bit 0–19 索引（8 MiB）。表项是目标产物入口的宿主地址，0 表示未准入。根和叶都是匿名私有映射，只有写入过的页占用内存。表只保存地址，`Code.entries` 仍是唯一强所有者。

| 环节 | 做法与成本 |
|---|---|
| 出口查表 | 每个可衔接出口（Jump、Call、Return、Fallthrough）内联查表，各出口有独立的间接分支预测项。目标不先写入 Frame.pc：编译期已知的目标以根槽、叶槽偏移常数查表（读表根、两次查表、BR，11 条指令）；动态目标留在原生寄存器（A64 的 guest GPR，x64 的 x23 或 guest GPR），先查高位再按 PC 计算两级偏移（12 条指令）。查表期间的信号恢复直接从该寄存器或常数取目标。不改写 NZCV 与向量寄存器，只用 x16/x17 |
| 命中 | 直接跳到目标产物入口，与 Rust 入场看到同一规范现场；入口不检查待处理标记，也不记录当前产物 |
| 未命中 | 写 Frame.pc 与出口类型并经 `Frame.entry` 离场；Rust 按 `(PC, ISA)` 查目录，命中则准入后重入，否则冷取码编译 |
| 准入 | 只在 Code 锁内写表；新叶先清零再经 Release 发布到根槽。表项仍指向某产物时，Rust 入场直接使用它，不再核对字节 |
| 撤销 | CAS 把仍指向该产物的表项写回 0，产物放入已撤销列表；仍在旧机器码中的线程在下一个出口查表未命中后回 Rust |
| 回收 | 已撤销产物和只执行一次的产物只在写许可排空全部执行者时释放（代码区回收或改变已有代码的映射编辑）。代码区回收同时用 `MADV_DONTNEED` 清空全部叶 |
| 信号恢复 | 代码区登记表按起点升序记录每个已发布产物；信号处理按宿主 PC 二分找回所在产物（对应 Box64 的 FindDynablockFromNativeAddress）。登记表只追加，代码区回收时截断 |
| 原子续点 | x64 原子排他出口记录出口所在的宿主地址，Rust 据此找回续点所属的产物，跳转表衔接到的产物同样适用 |

每次发布机器码先对 Arena 写别名做 DC CVAU、对执行别名做 IC IVAU 与 DSB。新代码只追加到从未执行过的地址，消费线程不会预取到旧内容；代码区回收复用地址前已排空全部执行者，它们重新入场时 `shim_enter` 执行 ISB。两种 ISA 共用这一套查表、撤销、回收与恢复；`Code.revision` 仍用于冷入口：取得来源快照前记录，发布前重验，防止维护前的快照在维护后发布。

## 源码一致性

源码一致性由**失效事件**驱动，执行路径上不再核对来源字节：产物准入后一直有效，直到下表的事件撤销它或撤下其准入。被撤下准入的产物下次从 Rust 入场时按实际字节与权限重验，未改变的直接重新准入。

| 事件 | 处理 |
|---|---|
| guest `IC IVAU`（同 AS 任意线程） | 执行真实指令，把行地址记入 Frame 的 16 项暂存后继续执行；暂存已满时返回 Rust 交付，再重试这条 IC |
| guest `DSB` | 执行真实指令；有暂存的 IC 行时随后返回 Rust。按 A64 规则，IC 在其后的 DSB 完成时才保证生效，所以连续 IC 在这里合并为一次交付 |
| 交付暂存的 IC 行 | 任何返回 Rust 的出口都先交付：合并相邻行，按行地址与映射的 dev/ino/偏移查找本 AS 的执行别名，只检查跨度预算内的候选；推进 revision，撤销字节确已改变的产物，不暂停其他执行线程。它们若仍在旧产物中，按 A64 语义须自行 ISB 才保证看到新指令 |
| guest `ISB` | 原样执行，不离场 |
| guest 读 `CTR_EL0` | 返回宿主值并清除 DIC：宿主 DIC=1 时 guest 也必须执行 IC，代码修改只在 IC 处发现 |
| 入场发现同 PC 的旧产物已变 | 撤销后重新编译，不暂停 |
| x64 写入受监视的来源页 | 见[x64 自修改代码](#x64-自修改代码) |
| 改变已有 guest 代码的 mmap/mprotect/munmap | 按[映射编辑顺序](#暂停入场与关闭)暂停并排空执行线程，编辑后撤下范围内的原生准入，下次准入重新核对权限与字节；只授予 EXEC 或只改数据页的编辑不暂停 |
| Sentry 代写 guest 缓冲的 syscall（read、readv、pread64、preadv、preadv2、recvfrom、recvmsg、recvmmsg、process_vm_readv） | Sentry 经自己的映射写入，不经过执行端的写保护。Context 回到执行线程时撤下全部 x64 监视页上产物的准入。A64 程序按架构规则在执行写入的代码前执行 IC |
| 没有上述事件的写入 | 不保证看到：其他进程经共享映射或文件写入代码页、文件截断使已映射代码越过 EOF 时，已准入的产物继续执行旧翻译。这与 Box64 相同；A64 硬件上没有缓存维护时同样不保证取到新指令 |

对照：Box64 的 [DBGetBlock](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/dynarec/dynablock.c) 只对需要检测的块做 hash，clean 块直接走跳表；QEMU 用编译页写保护，并在 A64 `IC IVAU` 上为双映射 JIT 补失效。shim 对 A64 只用架构同步事件（IC），不做写保护，也不在执行路径上核对字节。

### x64 自修改代码

x64 没有 IC 契约：同一线程的 store 对随后的取指立即可见，跨线程修改由修改方与执行方之间的同步保证。代码修改的发现方式是两种 ISA 在运行时唯一的差别（`Isa::watches_code_writes`）；发现之后的撤销、重编与回收沿用上文的共用路径。

| 环节 | 处理 |
|---|---|
| 监视 | x64 产物来源所在、guest 可写可执行的页去掉宿主写权限。准入前先去写再核对字节：其后的写入必然故障，此前的写入由核对发现。映射编辑会按区间簿重设宿主权限，因此每次编辑后重新去写 |
| 写故障 | 执行线程的 ESR 为数据中止、WnR、权限故障（DFSC `0b0011xx`）且地址在监视页上时，由 shim 处理，不交给 Sentry：恢复该页写权限，撤下页上产物的原生准入，推进 revision 使并发编译按新字节重试，然后在原 store 处重试。首次触页的转换故障仍由 Sentry 建立映射 |
| 重试 store | 入口在被写页上，或目录中的入口产物依赖该页时，按当前字节只译这一条执行，不进目录也不写持久缓存；下一条经查表未命中回 Rust、按写入后的字节译码，同一产物内改写后续指令因此立即可见。其余情况走普通入口 |
| 其他写入 | Sentry 代写（如 read(2)）按上表撤下监视页上产物的准入；另一可写别名映射的写入不经过写保护，不能发现（Box64 同样不能） |
| 其他线程 | 不暂停；仍在旧产物中的线程在下一个出口查表未命中后回 Rust |

对照 Box64：`protectDB` 对已有块的页去写，写故障时 `unprotectDB` 把页上块标脏，下次查表时重新核对 hash；写入落在当前块内时离开该块。Box64 还把发生写故障的页记为 hotpage，在 64 次查块内由解释器执行、不建块也不重新保护。shim 没有解释器，每次写故障后按需重编：频繁写入同时执行的页每轮付出一次写故障、两次 mprotect 和一次编译。

## x64rt 与 ISA 切换

x64rt 由 Box64 兼容层和 `src/gate.c` 组成。Box64 的 `mainobj` 保留 ELF、wrapping、ABI、回调、信号和线程职责；`Run` 只在 gate 中实现，Box64 的解释器/dynarec 不参与构建。它动态链接 A64 glibc，wrapped A64 库由 shim 的 A64 前端执行。

| 阶段 | 当前实现 |
|---|---|
| 进入 x64 | A64 `HLT #0x724` 是切换出口，`x0` 是 guest `x64emu_t*`；按 bindgen 布局读取状态，Frame 保存当前 A64 gate 的 PC、SP、TLS、PSTATE 后切换 ISA |
| x64 syscall | 以 `X64rtEvent::Syscall` 写回 `x64emu_t`，恢复 A64 gate，C 调用 Box64 的 `EmuX64Syscall`；不经过 shim 的 Rust syscall 表 |
| INT3/bridge | 已登记的简单 wrapper 由 shim 直接调用 A64 目标，见下文 [bridge 直接调用](#bridge-直接调用)；其余以 `Breakpoint` 返回，C 调用 Box64 `EmuInt3`。wrapped A64 函数和回调都在同一 executor 内经 A64 前端执行 |
| 软件异常 | `#GP/#DE/FP` 和未实现指令作为事件返回给 Box64 的 `EmitSignal`/`UnimpOpcode`；当前 Context 不完成，保留 token 继续执行 A64。运行期数据地址不检查，见[代码生成](codegen.md#x64-部分寄存器与整数)，因此没有 `#SS` 事件 |
| 真实故障 | 原生取指/访存故障先 `Context.complete(Stop::Fault)` 交 Sentry，随后以 `Retry` 返回 gate；合法映射重试与 Box64 原生信号 handler 分开处理 |
| 返回 | 写回 `x64emu_t` 的架构状态，恢复 A64 gate 现场，以 `x0/x1` 返回事件；A64 的被调用方保存寄存器由 gate 的汇编 prologue/epilogue 保存 |

`x64emu_t` 的布局和 gate 类型分别由 bindgen/cbindgen 生成。`Frame` 只保存当前 gate 的 A64 恢复点，不建立第二个 x64 控制块；`Code.entries` 仍以 `(入口 PC, ISA)` 区分两种产物。

### 原生调用内的切换

A64 `HLT #0x724`、x64 SYSCALL 与 x64 INT3 这三类切换出口不回 Rust 运行循环。生成码把出口类型写入 Frame 后跳到 `Frame.gate`（`shim_gate_leave`），它与普通离场一样把全部寄存器存入 Frame，再在宿主栈上调用 `Gate::native`：

```mermaid
sequenceDiagram
    participant G as 生成码（旧 ISA）
    participant L as shim_gate_leave
    participant N as Gate::native
    participant T as 生成码（新 ISA）
    G->>L: 写 Frame.exit，br Frame.gate
    L->>L: 保存全部寄存器，恢复宿主 SP/x18/FPCR
    L->>N: (Frame, PSTATE, DIT 掩码)
    N->>N: 读写 x64emu_t，切换 Frame 的 ISA 与现场
    N-->>L: 新 ISA 跳转表中的目标入口
    L->>T: 按新 Frame 原路入场（含待处理检查）
```

| 条件 | 处理 |
|---|---|
| 切换成功且目标已在新 ISA 的跳转表中 | 在同一原生调用内入场目标，`Frame.tables` 按 ISA 保存两张表的根 |
| 切换成功但目标未准入 | Frame 已是新 ISA，出口改为 Fallthrough 回 Rust，按普通入场编译 |
| 有暂存 IC 行、`x64emu_t` 越出窗口或读写故障、出口不是切换类型 | 不切换，与普通离场相同；Hosted 在 Rust 中以同一 `Gate::enter/leave` 完成或报告错误 |
| 本段执行中到达控制通知 | 信号处理只置 pending，重新入场的待处理检查离场 |

`x64emu_t` 只在 `[0, 窗口大小)` 内经窗口直接复制，读用源码读取叶、写用 guest 写叶，真实 SEGV/BUS 由信号修正返回失败，不经过系统调用，也不取 AS 锁。入场方式只由 A64 目标的 DIT 决定：x64 入场时 DIT 取 RFLAGS 第 24 位（恒为 0），切回 A64 时按 Frame.flags 恢复 guest DIT，离场后的 PSTATE 按最终 ISA 合并。

对照 Box64：dynarec 在 SYSCALL 与 bridge 处把寄存器存入 `x64emu_t` 后直接 `call` 宿主函数，函数返回后重新装载，不离开生成码。shim 的 bridge 目标是 guest A64 代码，必须换成 A64 现场再经 A64 前端执行；通用 gate 每次往返两次整块转换 `x64emu_t` 并经过 x64rt 的 `x64rt_dispatch → EmuInt3 → x64Int3 → wrapper`，简单 wrapper 因此改走下面的直接调用。

### bridge 直接调用

Box64 ARM64 dynarec 对 `isSimpleWrapper(w) == 1` 的 bridge 不调用 wrapper，而是按 AAPCS64 直接调用目标函数（`call_n`）。shim 在 x64 INT3 出口做同样的事，目标是 guest A64 函数，所以调用期间切到 A64：

```mermaid
sequenceDiagram
    participant X as x64 生成码
    participant C as shim_bridge（调用）
    participant F as A64 目标（生成码）
    participant R as shim_bridge（返回）
    X->>C: CALL bridge，INT3 出口经 Frame.bridge
    C->>C: 核对签名与 wrapper 登记，x64 现场存入 A64 栈上的记录
    C->>F: x0..x5 = RDI..R9，LR = 返回点，查 A64 跳转表
    F->>R: RET 到 HLT #0x725，经 Frame.bridge
    R->>R: 从记录恢复 x64，RAX/RDX = x0/x1
    R->>X: 从 bridge 的 RET（C3）继续
```

| 环节 | 做法 |
|---|---|
| 分类 | x64rt 每次走 INT3 慢路径时按 Box64 ARM64 的 `isSimpleWrapper` 清单分类该 wrapper 并写入 `X64rtBridges`（gate 进入时由 x1 交给 shim），可直接调用的以原值登记、其余低位置 1，每种 wrapper 只分类一次。x64rt 不构建 dynarec，Box64 CMake 不定义 `ARM64`，其 `isSimpleWrapper` 恒为 0，清单因此由 `x64rt-bindings wrappers` 按 wrapper.c 的实际编译命令加 `-DARM64` 预处理得到。调用日志打开时不直接调用，与 Box64 相同 |
| 调用 | 运行时读取 bridge 字节（`CC 'S' 'C' w f C3`）与登记表；记录（368 字节，`X64BridgeRecord`）放在 A64 gate SP 之下，保存 SysV 被调用方保存的 GPR（RBX、RSP、RBP、R12–R15）、RFLAGS、FPCR/FPSR 与 FS/GS。SysV 的 XMM/YMM 全部由调用方保存，记录不保存向量寄存器（Box64 的 `call_n` 因寄存器缓存顺带保留了它们，正确的 x64 调用方不依赖这一点）。与 `call_n` 相同把 RSP/RBP 写回 `x64emu_t`，回调经 `RunFunctionWithEmu` 使用它们 |
| A64 期间 | A64 x19–x22 按 AAPCS64 由被调用方保持，正是 x64 的延迟标志记录。Frame 的 x64 会话状态（`x64emu_t` 地址、gate 恢复点、x87/MMX、MXCSR，256 字节）留在 Frame，A64 Frame 的 `x64rt` 非零即表示它仍在；只有它即将丢失时才存入记录：Context 交回 Sentry（Sentry 只保留 A64 架构现场）之前，或嵌套回调的 gate 进入之前（`Gate::park`） |
| 返回 | 返回点在 x64rt 中执行 `HLT #0x725`；从记录恢复 x64，RAX/RDX 取 x0/x1，RCX、RSI、RDI、R8–R11 与 `call_n` 相同保持 A64 返回时的值，向量寄存器同样保持；会话已离开 Frame 时才从记录搬回。从 bridge 的 RET 继续，由它按 x64 语义弹出返回地址 |
| 回退 | 提交前任何条件不满足（未登记、签名不符、DIT 入场）或 guarded 段内的 SEGV/BUS，都按原 INT3 出口交给 gate；返回点有暂存 IC 行或记录不可读时回 Rust，由 `Gate::bridge_return` 以同一记录完成 |
| 控制通知 | 提交到跳入目标之间只置 pending；跳转前的检查窗口内到达时以 Fallthrough 离场，现场已在新 ISA 的寄存器中 |

longjmp 越过直接调用时，记录随 A64 栈帧一起被丢弃；guest 改写自己栈上的记录只影响自身。

成本（真机 951bc1ce0622、c0、release，LuaJIT x64 binary-trees 16）：通用 gate 下切换路径约占 35%（`x64emu_t` 整块读 7.7%、写 3.6%、转换与入退场其余部分），29M 次 bridge 中 memset 一项占 99.99%。直接调用后同一程序 30.5 s → 16.9 s，两段 bridge 汇编合计约 9%（约 55 ns/次），其余为生成码。

## 验证覆盖

库测试 `runtime::tests::hosted` 通过公开 Executor 与独立的 Sentry 侧映射驱动，覆盖真实服务、线程出生与关闭、跨 Source 全现场、真实故障与窗口尾页、RW 别名写码后 DC/IC/DSB/ISB 接续、调用区域内的 IC 撤销与映射编辑后的重验。`runtime::tests::native` 覆盖跨产物衔接、按宿主 PC 找回产物的故障恢复、未准入目标的真实出口、跨核晚发布，以及出口查表与目标入口逐 PC 的真实 pipe 通知。普通程序端到端由 [hosted-tests](../../shim/tools/hosted-tests/README.md) 验证；命令见 [shim/tools](../../shim/tools/README.md)。
