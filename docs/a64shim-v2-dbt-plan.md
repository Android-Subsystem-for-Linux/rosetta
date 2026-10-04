# a64shim v2 重构计划:自研 DBT + systrap 环境复刻

状态:已批准,实施中。参考原型只作为机制来源,生产实现须逐项核对语义。
执行约定更新（2026-10-02）：用户明确允许重构期间运行针对性探针试验，暂不运行完整 baseline。本条覆盖下文“完成前只要求编译通过”的历史执行限制；最终统一验收门槛不变。
依据:a64dbt main(cc87f0d)与未合并的 v5j-gaddendum / v5j-gsafepoint 两支;
core/pkg/sentry/platform/systrap 相对 third_party/gvisor 上游的逐文件 diff。

## 1. 目标与硬约束

- 纯 Rust 自研 DBT 替换 Frida Gum,同时整体重构 a64shim;Gum devkit 与 CMake/C 构建依赖全部移除。
- 正确性:baseline ≥229/255,相对现状零回退(逐项比对,不只看总数)。
- 性能:以 native 为分母逼近架构地板(§6)。
- 不做运行时边界检查(对标 box64)。窗口两侧保护带只用于把客体越界访存正确上报为 SIGSEGV。
- systrap:sentry 跑上游代码,a64shim 复刻 stub 进程环境;core 里只保留 §4.3 列出的结构性接缝。
- 红线不变:不做 worker 进程池/预加载;进程模型不改;不推送第三方分支。

## 2. 宏观架构判断

1. **Gum 每线程代码缓存与解绑调度冲突**。systrap 下任意线程取任意 context 续跑,每线程缓存意味着换线程就重译或走慢路径。v2 用进程级共享竞技场:块内只有进程常量,零线程/上下文特异状态,每线程状态经 EngineTlb(tpidr 槽)访问。a64dbt 实测 context 迁移约 20ns。
2. **现 worker 模式在 sentry 侧写了平行实现**(workerAddressSpace、waitWorkerState 看门狗与饥饿抢占、30s 超时、release 拆除次序补丁)。这些本质是在 Go 侧补 a64shim 没复刻到位的 stub 行为,v2 收回(§4)。
3. **地址模型保留偏移窗口**(逻辑地址 g ↔ 宿主 B+g),不做恒等映射:executor 是 ART 进程,低 4GB 有 ART 堆,而客体存在固定低地址映射(非 PIE、MAP_FIXED 用例)。偏移成本由钉住寄存器吸收进硬件寻址(§3.3)。
4. **fork = 新 executor 进程 = 冷翻译**。磁盘缓存是 fork 路径的主收益项。
5. **syscall 往返比翻译税更大**(getpid ≈206µs)。当前 `neverEnableFastPath` + 每次 `disableSentryFastPath` 关掉了上游自旋快路径。复刻 stub 侧自旋协议后,交回上游 fastpath 控制器按实测启停。

## 3. DBT 引擎设计

**3.1 执行模型**:共享竞技场 + 二级 radix 跳转表(链接的唯一形态)+ EngineTlb。块状态机、失效编排、zombie/orphan 沿用 a64dbt DESIGN §3-4。"块内零线程特异字面量"作为发射物扫描断言。

**3.2 TPIDR 虚拟化**:宿主 tpidr_el0 始终是 bionic TLS,引擎和信号处理器可直接使用。客体 TPIDR_EL0 存 EngineTlb.guest_tpidr,客体 `mrs/msr tpidr_el0` 译成单条 ldr/str;context 取用/归还时与 ThreadContext 的 TLS 字段同步。热路径零 msr。

**3.3 地址偏移透明化**:客体可见值(GPR、SP、x30、PC、故障地址)一律是逻辑地址。访存时钉 x16=B+Xn,`[Xn,Xm,ext,shift]` → `[x16,Xm,ext,shift]` 单条。覆盖面直接移植 v5j2-absorb:整数/SIMD 全寻址形、LSE 原子/CAS/CASP/独占、pair(无写回单条,写回 2 条封顶)、imm9、prfm、dc zva;加基址单条化三件套(区域字面量池、ADRP 引擎数据页、SP 钉住)。gabsorb/guardband 的 64 位内联检查及配套 CSE 全部不移植。故障现场由 fault_sites 还原逻辑地址和客体寄存器,fault_sites 与钉住分配同步生成。

**3.4 syscall**:svc 译成跳 syscall trampoline(global_asm!):直写 ThreadContext 的 ptregs/fpstate/tls,按上游次序记账和唤醒;同 context 续跑走 can_resume_same。客体 syscall 全部交 sentry,executor 从不在宿主执行客体 svc。

**3.5 信号**:引擎自装 sigaction 替换 gum_exceptor。SIGSEGV/SIGBUS/SIGILL/SIGTRAP 为客体故障,同步就地处理,经 fault_sites 还原现场后交 sentry;SIGCHLD 为中断(§4.2)。处理器入口是 asm 桩,先恢复宿主 x18 和栈再进 Rust(客体 x18 跑在硬件 x18 上)。与 ART 信号链的共存方式以 Gum 现行做法为基线,M0 实测确认。

**3.6 内联优先**:安全点、IC 探测、callret 直落、TPIDR、NZCV 保存全部内联发射;Rust 只承担翻译缺失、故障、失效等慢路径。trampoline 用 global_asm!,不经 Rust 调用约定。

**3.7 控制流**:默认启用 a64dbt 已验证、此前默认关闭的机制:
- 发布期直落缝合(v5j2-backedge)。缝合图按发布时序无环,保证每圈至少一次轮询,中断承诺不受影响。
- regoffset 钉、自环展开 ×2(rmw 族 1.09-1.10x)、mini-IC(K≤4)、callret 直落。
- callret 槽与 IC 状态以 guest context 为键存放:挂线程会被解绑调度打散,挂全局会让 context 互相覆写。context 槽复用时清空。

**3.8 安全点**:TpidrDirect(mrs+ldr+cbz)为默认,它是多线程下唯一正确的形态(cpu_int 有约 +0.1ns 代价,已知)。0.1-1.5ms 中断承诺用真实 systrap 中断用例验收。

**3.9 缓存**:内存缓存即共享竞技场 + 跳转表,进程内所有线程和 context 共用。磁盘缓存用 a64dbt §7 格式:块自包含 PIC、六类 reloc、键 = 代码内容哈希 + 翻译器哈希 + 配置位(不含装载基址),装载后逐块懒校验。压缩换纯 Rust 的 lz4_flex。目录放 app 私有数据目录。

**3.10 ISA 覆盖**:四分类(Amortized / WhiteListed / Verbatim / Reject)。ldp/stp 进 M2 第一批:真实二进制中占 7.69%(函数序言/尾声),现 Gum 路线已支持,新引擎不能晚于它;a64dbt 的 pair 吸收在 v5j2-absorb 已落地。SVE/SME 在编码空间级拒译,与客体 HWCAP 一致。差分测试:yaxpeax ↔ 自有编码器 ↔ clang oracle。

## 4. systrap 环境复刻

原则:sentry 用上游 subprocess / sharedContext / dispatcher 原样运行,stub 进程该有的行为全部由 a64shim 实现。出了问题,可以确定在 a64shim 这边。

### 4.1 现有改动的处置(core 副本 vs third_party/gvisor 上游)

| 现有改动 | 根因 | v2 处置 |
|---|---|---|
| interruptStub / NotifyInterrupt 的 worker 分支 | ThreadID 填本地序号;sysmsgThreads 从未登记;executor 没有 SIGCHLD 处理器 | 删除,按 §4.2 复刻 |
| waitOnState → waitWorkerState(看门狗、饥饿抢占、Check) | 中断与存活性没复刻,只能在 Go 侧兜底 | 删除。上游 sleepOnState 自带"已被取走且队列非空则发中断"的抢占 |
| kickSysmsgThread → kickWorker | sysmsg 线程创建没复刻 | 删除,走接缝 S2 |
| syscall 等待 30s 超时判死 | 没有死亡可见性 | 删除,走接缝 S3 + S6 |
| alive() 恒为 true | executor 不是 sentry 子进程,waitid 不可用 | 接缝 S3 |
| release 拆除次序、numSwitching | 共享区用独立 memfd,release 时 munmap,与在飞 Switch 竞争 | 删除。共享区改回上游 mapSharedRegions 从 memoryFile 分配,生命周期随上游 |
| switchToApp 里 Signo=0、disableSentryFastPath | executor 的 Signo 语义和快路径没按上游实现 | 删除,a64shim 按上游语义实现 |
| workerAddressSpace 类型及 Switch/PullFullState/NewContext 的 c.worker | 地址空间不是上游 *subprocess | 删除,地址空间就是上游 subprocess |
| 自写 MapFile/Unmap(courier) | 上游 stub 与 sentry 以 CLONE_FILES 共享 fd 表,跨应用进程做不到 | 接缝 S4 |
| MaxUserAddress / ConcurrencyCount 的 worker 分支 | 平台参数 | 改为初始化时设置上游包变量(maxSysmsgThreads 等本来就是变量) |
| NewAddressSpace 的 worker 分支 | 创建方式不同 | 接缝 S1;EAGAIN 包装保留在接缝内 |
| sysmsg 导入路径 | core 是上游整包副本 | 保持 |

### 4.2 a64shim 复刻的 stub 行为

- **stub 地址布局**:syscall 服务按上游地址语义解释请求。`[0, 窗口上限)` 映射到 B+g;上游 stub 区(context queue、context region、sysmsg stack、spinning queue)映射到 executor 私有区。上游 mapSharedRegions / mapPrivateRegions / syscallThread.init 发来的 mmap 请求因此可以原样执行。
- **syscall 线程**:消息页 + futex 协议,现有实现保留。
- **sysmsg 线程**:按上游 kick 协议按需创建,上限 maxSysmsgThreads。ThreadID 保持上游 sysmsgStackID 句柄;创建时把真实 tid 回报 S2,登记到同一句柄对应的 thread.tid。tgkill 使用真实 tid,dispatcher 与共享协议使用句柄。context 队列协议按上游全字段实现:numSpinningThreads 与自旋、AckedTime / StateChangedTime、SentryFastPath 置位时不 futex_wake。
- **中断**:executor 为 platform.SignalInterrupt(SIGCHLD)装处理器。处理器只做两件事:让线程尽快到达下一个安全点(Interrupt 标志已由 sentry 置位),以及唤醒阻塞在队列等待里的线程。sentry 的 tgkill 路径原样工作,ESRCH 恢复"线程已不存在"的原义。
- **现场字段**:Signo / State / ptregs / FPState 的写入内容和次序与上游 sighandler 一致,不依赖 sentry 清零。
- **存活**:executor 持有一个死亡哨兵 fd(courier socket 对端即可),进程退出时由内核关闭,sentry 侧以 HUP 感知。

### 4.3 保留的结构性接缝

全部实现集中在一个新文件(暂名 stubhost_arm64.go),上游文件里只留调用点。

| 接缝 | 替换的上游步骤 | 不可复刻的原因 |
|---|---|---|
| S1 stub 引导 | newSubprocess 中 create() + initSyscallThread 的 ptrace 引导,换成 binder attach;之后的 mapSharedRegions / mapPrivateRegions / createSysmsgThread 走上游 | executor 由 AMS 创建,不是 sentry 子进程 |
| S2 sysmsg 线程创建 | createSysmsgThreadLocked 中 ptrace clone 一段,换成"请求 executor 起线程并取回 tid";之后的栈分配与 sysmsgThreads 登记走上游 | 同上 |
| S3 存活判定 | alive() 的 waitid 换成死亡哨兵 poll;release 里的 Wait4 对非子进程是空操作,保留 | 同上 |
| S4 fd 投递 | MapFile 发 mmap 前经 courier 把 fd 交给 executor,syscall 服务把 sentry fd 号换成本地 fd。memoryFile 的 fd 在 attach 时交一次并常驻,匿名内存映射不额外付费 | 上游依赖 CLONE_FILES 共享 fd 表 |
| S5 不入池 | release 不进 globalPool | 用户红线:不复用 worker 进程 |
| S6 syscall 等待感知死亡 | futex 醒来后复查 dead,返回 errDeadSubprocess;死亡哨兵触发时由接缝层唤醒消息页 futex | 上游 futex 路径对 stub 死亡无感(上游主要走 seccomp notify),这是补全,失败语义与上游 notify 路径一致 |

预期结果:sentry 侧从现在约 210 行补丁 + 约 600 行 worker_*.go,收敛到 S1-S6 的几处调用点加一个接缝文件。M0 需要在真机确认两件事:sentry → executor 的 tgkill 投递,以及死亡哨兵 HUP 的时延。

## 5. a64shim 分层(单 crate 模块化)

单 crate 内按模块分层;unsafe 只允许出现在标注的模块,其余模块 `#![deny(unsafe_code)]` 级别由模块属性约束:

| 模块 | 职责 | unsafe |
|---|---|---|
| isa | 解码(yaxpeax-arm 封装)、编码器、四分类 | 禁止 |
| translate | 块输入 → Emission:发射模板、钉住分配、fault_sites、reloc。纯函数 | 禁止 |
| arena | 可执行内存(双别名映射、icache 刷新)、跳转表、块生命周期、磁盘缓存 | 仅 arena::mem |
| abi | 上游 sysmsg / context queue / syscall 消息的类型化视图 + 布局断言 | 仅 abi::shm |
| runtime | EngineTlb、boundary trampoline、信号、stub 复刻(§4.2)、syscall 服务、courier | 仅 runtime::{asm,signal,sys} |
| lib.rs | uniffi 导出 attach/detach、Android 胶水 | 无 |

Gum 代码(binding/*、xlate/*)在新引擎接通前留作参考,接通后删除,连同 frida devkit 与 CMake 依赖。

## 6. 性能目标

host(Apple Silicon)口径,数字来自 a64dbt 地板表与 v5j 各支,真机复测为准。

| 核 | 当前最好 | 来源 | v2 目标 |
|---|---|---|---|
| cpu_int | 1.05x | v5j-gsafepoint(TpidrDirect) | ≤1.05x |
| rmw_run / rmw_adds | 1.10x / 1.09x | v5i-flow2 自环展开 | 保持,换 TpidrDirect 后复测 |
| rmw_regoffset / simd_regoffset | 1.70x / 1.43x | v5i-gabsorb 无检查口径 | 保持 |
| sp_dense | 1.13x | v5j-gaddendum SP 钉住 | 保持 |
| ibranch_mono / poly4 / callret | 2.53x / 2.32x / 2.37x | v5j2-backedge 缝合默认 | ≤2.4x,余量在 M4 |
| callret | 1.67x | 同上 | 保持 |

系统级指标在 M0 建基准:syscall 往返(现 getpid ≈206µs)、fork 周期(现 140-250ms,地板是 AMS 拉进程)、冷翻译吞吐(还没有任何数字)。

跨块钉存活、轮询锚寄存器、槽无 tag 走查直接纳入新跳转表协议,与失效、磁盘缓存、线程迁移一起设计。

## 7. 实施方式

一次做完,无中间态:全部完成前只要求编译通过,最后统一跑执行级测试与 baseline 对账。顺序(仅是工作顺序,不是交付阶段):

1. 模块骨架 + isa/translate/arena(移植 a64dbt main 与 v5j-gaddendum、v5j-gsafepoint 两支,去掉检查与 CSE)。
2. 跨块协议级三项(跨块钉存活、轮询锚寄存器、槽无 tag 走查)直接按新跳转表协议设计,不先做旧协议。
3. runtime:EngineTlb、trampoline、信号、syscall、stub 复刻。
4. core/systrap 回到上游 + S1-S6 接缝文件。
5. 删除 Gum 与 C 构建依赖;探针迁移。
6. 全量验证:host 执行级/差分测试、设备执行级探针、§6 全表、baseline 对账。

## 8. 验收门槛

- 执行级/差分测试全绿,safe 模块过 Miri。
- baseline ≥229/255 且逐项零回退;sentry 侧 diff 只剩 S1-S6 调用点和接缝文件。
- §6 目标达成,未达成项给出归因;Supervisor 作为唯一产品 FGS,持续工作负载 72h 零 tombstone。

## 9. 已拍板(2026-10-01)

1. 一口气做完,无中间态;完成前只要求编译通过。
2. 单 crate 内模块化。
3. 跨块协议级优化现在纳入范围。
4. Gum 代码留作参考,新引擎不再需要时删除。

## 10. 源码核对修正(2026-10-01)

- 上游 `subprocess.go:createSysmsgThreadLocked` 明确以 sysmsgStackID 为 ThreadID,不是宿主 tid。两者分别复刻,不改共享 ABI。
- S2 覆盖线程引导中的 ptrace 控制、过滤器安装与寄存器入口准备;共享栈分配、Msg 初始化、线程表登记仍复用上游步骤。不能只替换 clone 后继续执行 ptrace。
- a64dbt `exec.rs:body_offs` 明确说明 SMC rig 必须关闭直接缝合。生产直连边必须受失效协议管理,不能只替换跳转表槽而继续进入陈旧目标。
- 磁盘缓存按重定位语义标识引擎入口与数据,不按绝对值相等推断指针类型;进程地址不得作为持久常量。
- 已留存 `.tools/backups/a64shim-v2-20261001/baseline-manifest.json`:历史229逐项清单由224留存目录及五项新增通过记录重建,同时冻结当前结果与测试件哈希。没有重跑基线。

## 11. Go / Kotlin / Rust 的统一边界

用户已允许一起调整 AIDL。以下是目标接线,并不表示运行路径已经验收。

```mermaid
flowchart TB
    Client["UI / runsc"] -. Binder .-> Root
    subgraph Supervisor["Supervisor 进程 · 唯一 FGS"]
        Root["Kotlin：AMS、重要绑定、组件槽位、Binder 生命周期"]
        Ledger["Go：编排、容器与 worker 状态、持久化"]
        Root <-->|gomobile 同进程调用| Ledger
    end
    Root -. 重要绑定 .-> SentryShell
    Root -. 重要绑定 .-> ExecutorShell
    Root -. 重要绑定 .-> GoferShell
    subgraph Sentry["Sentry worker"]
        SentryShell["Kotlin：Binder 薄接口"]
        Kernel["Go：gVisor 内核、systrap 调度"]
        SentryShell <-->|gomobile| Kernel
    end
    subgraph Executor["Executor worker"]
        ExecutorShell["Kotlin：配置、FD 和生命周期"]
        Engine["Rust：线程调度、信号、syscall 交接、内存映射"]
        Translator["Rust DBT：翻译、代码缓存、链接"]
        Guest["guest A64 指令"]
        ExecutorShell <-->|UniFFI| Engine
        Engine --> Translator --> Guest
    end
    subgraph Gofer["Gofer worker"]
        GoferShell["Kotlin：Binder 薄接口"]
        Files["Go：文件服务"]
        GoferShell <-->|gomobile| Files
    end
    SentryShell -. 重要绑定 .-> ExecutorShell
    SentryShell -. 重要绑定 .-> GoferShell
    Kernel <-->|共享队列、现场、futex| Engine
    Kernel <-->|有序 SCM_RIGHTS| Engine
    Kernel <-->|LISAFS| Files
```

- Binder 传递远程接口引用和可编组数据;Go/Rust 对象留在创建它们的进程。gomobile/UniFFI 只负责所在进程内的语言边界。
- `IWorker` 是纯宿主壳:先查询身份/PID,再取得角色 Binder。查询身份不加载 Go/Rust,初始化卡住也能准确回收进程。
- Android Service 槽位仅在 Kotlin 分配。Go 只保存宿主返回的不透明绑定标识,不解析组件、槽号或 Android 类名。
- 容量承诺按容器保存;同一容器的新 executor 不得小于其已有承诺。worker 基址不传给 sentry,不同容器可使用不同逻辑容量。
- 创建和恢复的业务状态判断放在 Go;Kotlin 执行 bind/unbind、身份查询、Binder 死亡订阅和 FGS 操作。恢复先保留全部在役组件,再逐个认养,不创建替代进程冒充已有内核。
- Supervisor 通过 `BIND_AUTO_CREATE | BIND_IMPORTANT` 持有 worker 的 ServiceConnection。重要绑定传递前台优先级;Binder 引用本身不等于 AMS 绑定。进程死亡仍由 Binder 通知和原生死亡哨兵收敛。
- sentry 同时持有到 executor/gofer 的真实重要绑定,它们独立于可更替的 Supervisor 会话。`WorkerLease` 只向 JVM 交付组件、身份及 Binder 引用;Go/Rust 不解析它。仅保留远端对象引用不能阻止最后一条 AMS 绑定解除后 Service 被销毁。
- Binder 承担启动、管理、对象引用及 FD 交付;guest syscall、调度和代码执行不进入 Kotlin/Binder。

## 12. 不可变直连代码与失效

原型的无条件直连不能仅靠替换跳转表槽失效。正式协议同时管理直连的入边:

1. 发布前可将满足寄存器契约且在 A64 分支距离内的出口缝合到已发布块;发布后不修改代码。
2. 直连按发布时间构成有向无环图,并限制不经轮询的链长度。循环必须经过轮询入口。
3. 执行端持有进程级执行闸的读侧,持有期覆盖翻译准备及 guest 执行,边界返回后释放。它不进入逐块热路径。
4. 失效先请求原生线程暂停,再取得闸的写侧;同时撤销目标块及其全部直连前驱。暂停后的线程按逻辑 PC 重新定位入口,不能续跑陈旧 native PC。
5. 闸的写侧保证没有 guest 正执行旧代码;故障索引另有无锁读侧保护,避免信号现场借用了旧元数据时提前释放。
6. 动态跳转和距离不合适的直连仍使用原始入口指针槽,保持 acquire/release 发布顺序。

本节的正确性协议先于性能结论。最终统一验证须覆盖并发改写、暂停、前驱撤销、线程迁移和缓存命中成本。

## 13. 实际客体 CPU 契约的核对

- 以固定 gVisor 节点 `cpuid_arm64.go:AllowedHWCap1/2` 为依据。当前不暴露 PAuth、SVE、SME、MTE 或 BTI;HWCAP2 为零。
- PAuth 的 HINT 指令按未启用扩展的架构语义执行为 NOP;显式 PAuth 指令属于未暴露扩展。不能默认让它们使用 worker 的宿主密钥:Linux 在 exec 时生成进程密钥,任意 Service/宿主创建方式不能保证 guest fork 后具有同一套密钥。[Linux 文档](https://www.kernel.org/doc/html/latest/arch/arm64/pointer-authentication.html)
- DIT 已在允许列表里,必须与 NZCV 一起保存和恢复,同时恢复宿主 DIT。LRCPC2 的 LDAPUR/STLUR、DCPOP 的 DC CVAP 也需要地址重写,不能因旧原型未覆盖而最终拒译。
- 已用 NDK Clang 编译上述指令并读取编码,证据保存在 `.tools/backups/a64shim-v2-20261001/a64-isa-oracle.S` 和对应对象文件。这是编译期核对,尚未进行执行差分验收。

## 14. 接线与编译状态(2026-10-02)

- 新 `Executor` 是 UniFFI 本地对象,生命周期、线程创建与停止由 Rust 管理。启动只移交常驻 memoryFile 和有序 FD 通道;共享协议区由上游 mmap 请求建立。
- S2 冷路径先创建并返回真实 TID,上游完成共享栈、Msg 与线程表初始化后再开执行闸。ThreadContext.ThreadID 仍是上游 sysmsg 句柄。执行线程不绑定固定 task。
- 已恢复上游 Context、dispatcher、中断、等待与状态交接,删除 worker 平行地址空间及其等待看门狗。S1–S6 宿主接线集中在 `stubhost_arm64.go`;共享分配在收到执行端死亡 HUP 后才回收。
- syscall 汇编直接写 ThreadContext 的 GPR、逻辑 SP/PC、PSTATE、FPSIMD 与虚拟 TLS;Rust 队列视图随后按上游次序发布状态。
- 硬件 SP 保持 B+G,原生 SP 访存保留对齐与写回语义。guest 显式读取 SP 时取得 G;64 位非置标志 SP→SP 加减直接原样执行。异常和边界回译统一返回逻辑 SP。
- 独占区间合并条件分支,成功路径不在块尾落槽。区域内部回边设置安全点,寄存器回译来自同一份分配。跨页、复杂控制流及寄存器压力的完整覆盖仍待补齐,不能把它当作全部独占语义已经验收。
- 容器逻辑容量由 supervisor 事务确定;并发首启窗口大小不必相同,成功回执统一返回持久承诺。源码中的“同设备物理容量必然相同”假设已删除。
- UniFFI Kotlin 生成件通过 AGP 的生成源码接口接线,按构建类型输出到 build 目录。采用[官方生成源码 API](https://developer.android.com/reference/tools/gradle-api/9.2/com/android/build/api/variant/SourceDirectories),避免编译发现源码时生成任务还未完成。
- Rust、Go、AIDL、Kotlin 的联合编译已通过;未执行单元测试、设备探针或 baseline。Gum 源码和全部构建件已整体移到本地备份,产品构建不再依赖 Gum;产品执行路径仍未完成运行验收。

仍需完成:全部目标 ISA 覆盖与差分矩阵;完整独占与寄存器分配;代码别名、跨 worker 及 sentry 写入的缓存一致性;ART/Go 信号共存;探针迁移及 Gum 构建清理;最终统一执行、性能、229逐项零回退与72小时验证。

## 15. 实现偏离的撤回记录(2026-10-02；不扩展 §4.3 授权)

- 助手此前添加的 MM/Kernel 通知和 core/Go/Binder 代码写入协调超出了原始 S1–S6 边界，未经用户确认；这些实现记录不构成需求授权。现按用户明确指示直接 reset gVisor 到 `83dac9df`，撤掉 `bd0d181b`、`f09dc629` 及后来两个 revert。撤回前源码和 Git 历史已保存在 progress-014。
- `ICodeWriteCoordinator`、Go backing 映射索引/写入租约、Binder/UniFFI 回调和 Rust 控制线程已删除；不以重命名或“树外”标签恢复该协议。代码缓存管理由 a64shim 自己处理。任何新的内核或 systrap 功能接缝必须事先取得用户明确允许。
- IC 指令在 B+G 地址执行原生维护以保留故障语义，随后只由执行端处理本进程 DBT 缓存。跨进程与调试写入仍须在原始边界内完成正确性核对；未完成的执行端工作不能成为修改 sentry 协议的理由。
- 发射物保存原始源码快照，缓存格式改为 3。交接和 syscall 重取后同步精确校验所有已发布块，包含不可变直连后继；观察线程在持续运行期间扫描，发现变化后使用暂停闸撤销别名和前驱。扫描之间等待 1ms，不能当成严格同步或时延保证。执行端写保护、不能保护 backing、跨进程/调试写入的完整语义及观察成本仍须补齐验证，不自行恢复已撤回的内核通知。
- 四路入口提示和单项返回提示属于 task 的原生附属状态,不改 ThreadContext。队列重新交付时清空提示;代码块和 radix 槽仍按进程共享。返回提示保存稳定槽地址,失效直接清槽。
- 无独占操作的简单自环展开两次,每次条件判断仍保留,每两次迭代检查中断。发布预算按展开后的指令数计算。
- 高 GPR 压力区域可借四个该区域未触碰的 Q 寄存器:区域内部只有 INS/UMOV,原 Q 在区域首尾保存恢复,故障元数据覆盖其原值。没有四个可用 Q、复杂跨区及动态独占控制流仍须进一步完成;不能据此宣布全部 LDXR/STXR 语义通过。
- 注册表回收用独立的 retiring 状态,避免旧控制读者退出前被新线程复用。已有宿主信号处理器通过公开 libc sigaction 交接,先恢复 x18 再链回;oldact 以不可变快照原子发布。参考[AOSP sigaction](https://android.googlesource.com/platform/bionic/+/master/libc/bionic/sigaction.cpp)。
- sentry 会话、子 worker 与容量承诺按 sentry 唯一身份绑定。旧会话不能向同名新容器报告退出或 spawn。Go 决定死亡回收名单,Kotlin 执行组件/进程操作;Rust 以 FD HUP 观察 sentry 消失。
- 以上新增路径只经过编译。整体实现、执行差分、设备、性能和229逐项零回退验收仍未完成。
