# a64 后续工作板(2026-09-30,supervisor 树形架构上线后)

状态:新架构端到端已通(arm64 busybox/x64 box64 均可跑,fork 周期 ~140-250ms,生命周期干净)。本文是后续工作的唯一索引,逐项带证据与入口。

## P0 rapid-fork 挂起/错亡家族(头号正确性待办)

**表象**:a64bench fork_loop(5 连 fork)在 ~第 3 个 fork 处高概率(4/4)挂起,父进程 wait4 永不返回。x86_64 基线时代的"fork 子进程挂起类"(docs/x64-baseline.md)与 box64 gtest abort 路径同族不同因,不要混淆。

**已有证据**(2026-09-30 真机):
- executor 在 first-pickup 后 24ms 内 `exited cleanly (125)`(rust fatal → FATAL_EXIT_CODE)。疑似 `worker.rs` 入口翻译处 `guest_memory::logical_address(cpu.pc)` 对新 fork 空间的入口 pc 返回 None(pc 未映射)——fatal 直接杀进程,父进程 wait4 因此永远等不到。
- 后续(数分钟后)sentry 侧出现 `Go fatal error: fault`(Go 内存错),疑似 close 后仍有 goroutine 读已 unmap 的共享页。
- 第 3 个 fork 恰好是首个**槽位复用**(fork#1 用过 slot3 死后,fork#3 又分到 slot3)——槽位复用是否为诱因未证(共享页按理每空间新建,但时间相关性显眼)。

**排查入口**:
- `a64shim/src/worker.rs` enter/can_fetch_first_instruction 与 logical_address 的 fatal 路径(把 fatal 换成带上下文的错误上报再观察)。
- gVisor systrap fork 的 COW 映射复制路径(第三个空间的入口页是否复制)。
- 复现:tests/bench/a64bench(musl 静态,fork_loop 5 连),`runsc run --bundle .../bench bench`,4/4 挂。

## P1 16MB 足迹访存 ~900x 病理(性能)

**P1 结案(2026-09-30)**:复测 `rmw_16m`(16MB×2 passes RMW,同一 musl 二进制)——原生 12.6~19.7ms,沙箱 106/111/124ms(三次),比率 6~9x,落在小足迹 RMW 的同一区间(5~12x),病理消失。**根因与 P0 同源**:RMW 每页首写是写故障,被误判为读(WnR=0)→ 页映射为只读 → 写再故障,每页多付数次故障往返(~1.3µs/页 × 页数 = 随足迹线性,16MB 时 ≈900x);write 标志修复后一页一次故障。并非 pma 重映射机制——验证先行,不改 mm。benchmark 侧新增 `rmw_16m` 维度与 `rmw16` 子命令常驻。

稳态 RMW 每访存 ~1.3µs 且随页数线性(4KB=12x、16MB=900x),读≈写。疑似每次客体访存命中某个随页数增长的结构(页填充/exceptor/窗口管理之一)。memiso 系列探针在 $CLAUDE_JOB_DIR/tmp(memiso.S/memiso2.S)。机制未定位。

## P2 x64 非确定性(沿用基线分类)

新架构下 box64 hello 多数通过,偶发 EXIT=139(与 docs/x64-baseline.md 的 fork-child 信号挂起类、box64 自杀信号仿真不致死同族)。复工入口与排障片段见该文档"复工入口"节。

## P3 遗留小项

- ~~`runsc kill`(不带 --all)信号语义~~ 已修:IContainer/ISentry.signal(signo, all) 全链路透传(2026-09-30 审查修复)。
- ContainerState 中 created→running 迁移偶见 state 查询仍回 created(不影响执行,属台账对齐)。
- 探针 JNI 随迁:tests/gum_fgs_probe 的 stageGumProbeNative 与 README 要改到 a64shim-probes crate 的 cdylib(探针剥离完成后)。
- core/pkg/sentry/platform/systrap/worker_probe.go(rosetta_probe tag)已删,阶段 5 探针治理时在 probes crate 里重建。

## P0 结案(2026-09-30):fork_loop 挂起根因与修复

**复现**:`/bin/a64bench fork_loop`(先跑完各维度再 fork ×5)。现象:x64 直通(busybox id)正常;fork_loop 卡死(父进程 clone 后不前进,或首个 println 卡死)。

**已排除/已修复(审查批次附带)**:
- 我引入的 B3b 误杀(linkToDeath 不区分正常 detach 与崩溃,fork 子进程正常退出 → 误停容器)——已修(detached 门 + oneway detach),非 P0 本体。
- runsc 桥客户端消失不收割容器(超时杀 runsc 后容器泄漏)——已修(peerGone→delete)。

**现场证据**(全链路打点:rust diag.take/complete/fault + sentry mapFileFD/FAULT 接收 + SIGUSR2 goroutine 转储):
1. fork 的子进程侧完整正常:executor 拉起→first-pickup→子任务 _exit→AS 释放→自终结,槽位复用轮转正常(worker3/4 交替)。
2. 父进程侧:clone 返回后首个 println 永久卡住。executor 8 线程轮转重复 take 同一 ctx(~131/s),guest pc 冻结在 println/machinery 段(0x266468 stur、0x267a9c ldr q0 等),全部以 SIGSEGV data-abort(WnR=1)complete 回 sentry。
3. **映射不覆盖故障**:sentry 反复 mapFileFD [0x289000,0x28b000) RO(prot=0x1),而故障页(该轮 0x28a330/另一轮 0x28d000)在其外;executor /proc/maps 实证故障页保持 PROT_NONE 底板。
4. **指令意图与运行时不符**:故障指令 `adrp x8,0x201000; ldr q0,[x8,#0x330]`(a64bench 0x267a98 块,编译器 builtins f128)意图访问 0x201330(已映射 rodata 页);运行时实际访问 logical 0x28a330 —— x8 运行时值为 0x28a000,比正确值高 **0x89000**。
5. **隔离探针翻译正确**:transform_dump_probe 对同四指令块的产物逐条核对无误(adrp 字面量、边界检查、base 相加、写回全套正确)。生产环境才偏 → 嫌疑集中在 run 摊销跨块状态 / 代码失效重译路径(sync_code_range)的基址串扰,而非单条发射。
6. 单侧对话验证:executor 报 host=base+0x28a330,sentry 收到 addr=0x28a330 —— 两侧一致;问题在"翻译产物的访存地址 ≠ 客体意图"。
7. 既有线索复核:sentry goroutine 栈显示父任务在 switchToApp→waitWorkerState 永等(旧一轮曾见);waitWorkerState 的 5s 超时探活因 Attachment.Check 是 no-op 而永远空转(上游语义是探活杀进程)。

**临时诊断桩(待回收)**:a64shim diag_take/diag_complete/diag.fault/diag.mmap/munmap;systrap waitWorkerState 超时台账日志 + subprocess FAULT 接收日志 + mapFileFD 落点日志;sentry SIGUSR2 goroutine 转储钩子(server_android_arm64.go dumpStacksOnSIGUSR2);bench 的 fork_loop eprintln 打点与 forkonly 子命令。

**主嫌疑修正(2026-09-30 深夜迭代)**:故障块的"指令意图≠运行时地址"并非翻译错误——`adrp x8,0x201000; ldr q0,[x8,#0x330]` 的运行时 x8=0x28a000(早期某刻的合法堆址),即 **phantom 是一份带着陈旧寄存器的上下文,从 ldr 处恢复而没有重跑 adrp**。每轮:fault → sentry 映射幻影页(0x289000-0x28b000,覆盖了 0x28a330!)→ 恢复 → 仍卡同一 pc。映射已覆盖故障址(executor maps 实证 RO 在册)仍循环 → resume 从未真正前进。指向 safepoint/中断与 syscall 完成竞态:子进程 _exit 的 SIGCHLD 到达时父进程 clone 的 ctx 正在完成/重入窗口,停车与完成的写序冲突产出陈旧现场。对照旧 P0 的"executor fatal(125) after first-pickup(入口 pc 未映射)":同一族——入口/恢复现场与队列写序竞态。

**下一步**(按嫌疑排序):
- a) 在 safepoint dispatch(rt/safepoint.rs)与 enter() 的 current/pending 交接处打点:phantom ctx 的 pc 与 ptregs 来源(是否中断停车后被错误重入);
- b) 查 clone 完成(父)与 SIGCHLD 中断投递的同窗口写序:queue.complete 与 interrupt flag 的顺序;
- c) waitWorkerState 的 Check 接真实探活(executor 死亡即 errDeadSubprocess),把永等变成可诊断失败;
- d) 结案后回收全部 diag.* 打点与 SIGUSR2 钩子。

## P0b(附带新发现):误杀与泄漏已在审查批次修复,见上 1/2。

### P0 根因(结案)

**`atomic_plan` 把 `casa` 等 LSE 原子指令的 MemoryPlan.write 算成 false**(`write: lse || (word & (1<<22)) == 0` 的位 22 约定只对 ldxr/stxr 族成立,casa 位 22 恰为 1)。运行时 casa 故障的 ESR 由处理端按站点静态标志合成,WnR=0 → sentry 当读故障处理 → 页映射为只读且不 COW → casa 永远再故障 → fork 后首个写共享页的 COW 路径永循环(musl malloc/println 的自旋锁)→ 容器级挂起。forkraw(单 clone+wait4)100% 复现;修复按 capstone 指令 ID 判定(仅 load-exclusive 族为读)。验证:fork_loop ×5 稳定 3/3,x64 box64 hello 恢复(此前 x64 非确定性 139 同根因——box64 大量使用原子指令)。

**同批修复(预防性)**:systrap 唤醒计数漏收——sentry 的 kick(wakeups++)若无人在 futex 睡眠则无人收账,泄漏后 canKick 算术(active+toWakeup+1>activeContexts)永假,全体睡眠后的下一次发布永久唤不醒(上游靠"踢不动就新建 stub 线程"收账,我们的固定线程池没有这条退路)。修复:wait_next 取走成功时顺带收账(drain_wakeup_if_pending)。

**探针沉淀**:transform_dump_probe 增 f128 复现块(adrp+ldr q0 跨 run 边界);a64bench 增 forkonly/forkraw 常驻子命令。诊断打点(diag.*/SIGUSR2 钩子/sentry 侧台账日志)已全部回收。

**遗留观察项**:waitWorkerState 的 5s 超时探活因 Attachment.Check 是 no-op 而空转(不致命,因为真实死亡经 linkToDeath 传导);若要彻底,补 worker 探活或删超时分支。

## 对账表(2026-09-30,同一 musl 二进制,沙箱/原生)

| 维度 | 原生 | 沙箱 | 比率 | 较 29/30 基准 |
|---|---|---|---|---|
| cpu_int | 0.636-0.645s | 1.02-1.04s | ~1.6x | 持平 |
| cpu_simd | 0.216-0.237ms | 0.95-0.99ms | ~4.2x | 7.3-8.8x → 4.2x(run 摊销扩到 ld1/st1) |
| mem_seq | 0.86-0.94ms | 5.5-6.0ms | ~6.4x | 持平 |
| rmw 64K/256K/1M | 1.1/1.3/2.0ms | 15.2/14.8/16.6ms | 8-14x | 持平(5-12x 带内) |
| rmw_16m | 9.5ms | 66ms | ~6.9x | **~900x → 6.9x**(P1 结案) |
| getpid | 0.127µs | ~150µs | ~1180x | 206µs → ~150µs(signo 清零+自旋窗) |
| fork+wait | 0.62ms | ~640ms(热机) | ~1030x | 770ms → 640ms;冷机另测 |
| page_touch | 0.68µs/页 | ~15.8µs/页 | ~23x | 17.2µs → 15.8µs/页(缺页整 pma 映射实测已生效:428 次映射覆盖全行程) |

**任务 4 备忘**:块入口安全点压到 2 条的 x18 方案结论为不做——x18 目前是客体寄存器,改成宿主 TLS 锚需要把客体 x18 访问整体虚拟化(新翻译面),代价与收益失衡;trust_threshold 上游默认即 1,回填机制实测正常,4(c) 无需动作。run 覆盖扩到寄存器偏移(4b)未做:bench 全二进制仅 91 条寄存器偏移访存(1083 条立即数),收益面窄;要做须先补探针。

**任务 6 备忘**:fork 地板分解——AMS 进程创建主导(~350-450ms),Gum follow+首译 ~160ms(start→followed 60-70ms,pickup→first-context ~106ms);线程池 16×256KB 预拉约 ~1ms、槽位 SQLite 约 0.05% 占比、VMA 重放 ~5ms——在 AMS 地板下均属噪声级,不投。31ms 首发拾取异常(旧 gum-status 记录)在新架构的形态已变,当前无此特征。

## 基线对账(2026-09-30,feature/supervisor-rework 全修复后)

**222/255**(目标 229)。失效簇分解:
- ~24 个环境/权限类(外网/cgroup/dev/setns/uidgid)——与 229 时代共有集一致,非回退。
- exit/fork 等 rc=137 负载敏感簇:单跑即过;主嫌疑=槽位复用时误杀他容器在役 worker(pid 复用),已加"存活行持有"二层防护(d36efdd)。
- **信号投递时延族(真回退,待修)**:itimer_test 挂于 SIGPROF 多线程公平分发;DeliversSIGALRMToMainThread 过但耗时 22s(应 ~1s);sigstop_test 挂于 SIGCONTAbortsSIGSTOP。机制定位:safepoint 中断合成 SIGCHLD=上游 SignalInterrupt 约定(无误);疑点在投递链路的唤醒/恢复时延(块边界检查频率、中断后恢复路径)。
- proc_test:ns/user ENOENT 已修(gVisor fork 83dac9df 导出 SetUserNamespaceInode + boot 接线;Symlink 系列转绿);残余为子进程握手的非确定性挂起,与信号族同查。
- 第二轮(29/255)与第三轮(145/255)为**设备中途重启**废跑,不计入对账。

**benchmark 新增常驻子命令**:forkonly/forkraw/forkprint/forkloop 类(pipefork 管道握手复现、procexe 的 /proc 四件套+12 文件全读)——全部在沙箱内验证通过。

## 挂起族收口进展(2026-09-30 深夜)

**已修(实证)**:
1. worker 模式中断投递为零(NotifyInterrupt 走 tgkill 桩线程,执行端无宿主 tid)——改置 ctx.Interrupt+踢队列;sigstop 的 T 态/WIFSTOPPED 复现验证通过。
2. subprocess.kill() 抢先 munmap(共享区)→ teardown 撞上在飞的 waitWorkerState → sentry Go fatal: fault。改交 release() 引用归零时点。
3. DumpQueues+SIGUSR2 常驻通道;fork 并发(prepareMu 收敛)。

**残余(下一刀)**：挂起时队列台账 start==end/activeCtx=0/wake=0 但任务仍等——**恢复 ctx 凭空消失**:teardown 把在飞 ctx 的内存随 release 走了,waitWorkerState 的 ctx.state() 读已释放区 → 哨兵崩。差的那层是 platformContext 释放与任务 goroutine 退出之间的顺序(kernel teardown 不等 in-flight Switch)。修法方向:release 前先把任务 goroutine 从 Switch/waitWorkerState 里赶出来(dead+wake 已有),引用归零再动内存。

## 挂起族第四层:hog+饿死(2026-10-01,带活体现场)

**单跑五项的挂点收窄**(中断投递修复后):sigstop 挂第 4 子测(SIGCONTAbortsSIGSTOP)、itimer 挂第 3/4 子测(RoughlyFairlyActive/Idle——Active 变体本轮已过,130s,2412/2422 公平采样)、wait 挂最后一个(NonConsumingWait)、proc 挂僵尸握手(SubprocessZombie/Zombied)、socket_stress 第一个(Reset/0)。

**活体现场三重证据**:
1. sigstop 楔住时看门狗:`ctx=0 acked=false active=2 toWakeup=0 activeCtx=1 start=init end=init+1`——**ctx 在环内从未被取走**(acked=false),2 个执行线程"活跃"却不来取。
2. proc 楔住时执行端线程采样:`rosetta-guest-3 state=R 持续烧 CPU(2s 内 +77 tick),其余 7 线程 futex 深睡`;sentry 侧 goroutine 92 停在 waitWorkerState。
3. itimer-idle 楔住时 SIGUSR2 栈:init 阻塞 wait4(8);task8 阻塞客体 futex(PROF 本应周期打断);task10 的 ctx 已发布、goroutine 在 waitWorkerState 循环却**一行诊断不吐**。

**机制定性(两层)**:
- **根病:翻译发散循环**——正常 gtest 代码不可能分钟级无 syscall 归还;唯一解释是某个翻译特性把客体用户态循环变成了不终止的本地循环(sp 变换缺陷同族)。guest-3 烧的就是它。
- **放大器:固定线程池无抢占**——上游踢不动时会**新生 stub 线程**(上限 GOMAXPROCS);我们的池启动即焊死,canKick 拒踢(active+toWakeup+1>activeContexts,把"正在跑的"当"会回来取的")后没有任何逃生口,发散者饿死所有等待者。
- **诊断盲区(已补)**:waitWorkerState 的超时诊断只认 ETIMEDOUT;EINTR/EAGAIN 连续命中时 5 秒窗口永远走不满(futex 无 SA_RESTART,Go 运行时 SIGURG 等信号流量下窗口常被打破),挂起完全静默——第 2、3 轮 sigstop/wait 无日志即此。

**已落的修复**(待验证):
1. worker release() 拆序:置 dead+wakeAllContexts 驱赶在飞 Switch(numSwitching 记账,switchToApp 先记账再验死),有界排空后才 closeResources(munmap)。上节"残余"的次序洞就此关上。
2. 饥饿看门狗:waitWorkerState 超时扫描全部 ctx 槽,State=None 且 AckedTime 距今>2s 的即"长跑不归还"→ 置其 Interrupt(上游 interruptStub 同根),执行端下个块入口安全点捕获活体寄存器、SIGCHLD 归还,线程回环拾取饿死者——**楔住自愈**,且捕获的 ptregs.pc 就是发散块的定位现场(日志报出)。
3. 台账盲区补全:环空∧activeCtx=0(幽灵)/环空∧activeCtx>0(被取走未归还)两个形态都说话;EINTR/EAGAIN 连击 1000 次视同超时进诊断。

**下一刀**:抢占日志吐出的活体 pc → 反汇编客体二进制定位发散循环所属翻译特性 → transform_dump_probe 造用例 → 修 decode.rs。

## 挂起族终审:fork 吞吐地板(2026-10-01 凌晨,定性收口)

**上游源码揭底**(test/syscalls/linux/sigstop.cc):`SIGCONTAbortsSIGSTOP` = **100 线程 × 10 次 fork**(**共 1000 次**),每个子进程 `while(true) pause()` 后被 STOP/CONT/TERM 三连击。itimer/wait/proc/socket_stress 同族(gtest 框架+多进程用例,fork 数百到上千)。

**fork 速率实测**(logcat worker.start 计数 = 每次 fork 一个执行端进程):
- itimer 窗口:369 次/分钟 ≈ **6.2 fork/s**(低并发);
- sigstop 窗口(100 并发线程):234 次/300s ≈ **0.8 fork/s**——**并发争用使吞吐塌 8 倍**(数百进程挤兑宿主 CPU+binder/AMS/slot 争用;执行线程拿了 ctx 也排不到 CPU,连块入口安全点都跑不到——这正是"interrupt 置位不被消费、state 恒 None"的成因,与翻译发散无关)。
- 算术:1000 fork ÷ (0.8~6.2)/s = **2.7~21 分钟**,测试超时 300~600s 必然爆。229 时代 ptrace fork 是进程内毫秒级,同一测试秒过——**这是 supervisor 化(每地址空间一进程,经 AMS)的架构地板,不是挂起**。

**结论**:五个失败项(sigstop/itimer/wait/socket_stress/proc)定性为 **fork 吞吐族**。当日三轮修复(拆除次序/诊断盲区/饥饿自愈)修掉的是该族暴露出的真实次生缺陷(teardown UAF、静默挂起、无抢占饥饿),系统在"楔住"期间实际活着且在推进(300s 完成 234 fork)。

**可行方向(需拍板)**:
1. **压 contended fork 路径**(延迟 perf 任务 6 的杠杆):低并发 6.2/s 证明管线本身有吞吐,塌方在并发争用——AMS ~400ms 不可动,但 supervisor 侧(槽位分配/SQLite 写/binder 往返/recover 扫描)有 1.5-2x 空间;即便达成,1000 fork 仍需 ~3 分钟量级,单测超时仍紧张。
2. **重测超时策略**:对已知重 fork 用例按目标放超时(runner 支持 TEST_TIMEOUT,可加 per-target 覆盖表)。
3. **接受为架构成本**:按"非回退、架构地板"记账,基线口径注明。
- 预热/池化方向是禁区,不列入。

## 补充:fork 路径 panic 韧性 + 执行端楔住的最终根因(2026-10-01 续)

**fork panic 韧性**:实测一次 attach 失败(transact false→AIDL null→Kotlin 空安全 NPE)流到 kernel.ExtractErrno 直接 panic,掀翻整个容器(余下子测全灭)。已修:systrap.NewAddressSpace worker 分支把任何未识别错误包成 ContextError(EAGAIN)——clone 的自然失败语义,单次 fork 失败、容器存活;Kotlin attachAddressSpace 对 transact false 显式抛异常(NPE 噪声归零)。

**执行端"长跑不归还"的最终根因(ptrace 活体取证)**:
- 8KB 小工具 ptrace_dump(NDK 编译,run-as 同 uid 对 debuggable 应用可用)取执行线程活体寄存器;
- 楔住现场:holder thread-0 的 PC 落在 **liba64shim r-x 段**(符号化 = `gum_exec_ctx_recompile_block`,gumstalker-arm64.c:2677 的 clear_scratch_callouts/gum_exec_block_new 区段),thread-3 落在 bionic libc(分配器);其余 6 线程规范停在 queue+0x100 唤醒字(协议正确)。
- **定性:holder 不是在跑客体代码,而是卡死在 Gum 的 invalidate→recompile 运行时内部**——不经过翻译块(安全点前缀不执行→interrupt 永不消费→ctx 永不 complete→"长跑"假象)。触发背景=fork 风暴中代码区间反复 unmap→invalidate_for_thread 风暴→recompile 竞争。第二受害者停在 malloc(疑似 {Gum 块空闲等待}×{堆锁} 的 ABBA,或 callout 链表损坏死走)。
- 该根因统一解释了此前所有"active=2 持续不减/acked 不变/interrupt 不被消费/同 pc 假象(ptregs.pc 是最后完成点,陈旧值)"的观察。

**下一刀(明确)**:① ptrace_dump 加 x29 FP 链回溯,拿卡死线程完整原生栈(区分 spinlock 自旋/callout 链死走/分配等待);② 按栈修:嫌疑集中在我们 transformer 的 callout 记账(entry_labels 的 Box 生命周期、clear_scratch_callouts 遍历的链表)或 invalidate_for_thread 的风暴收敛;③ 修后重跑五项+全量基线。

## 挂起族修复收官(2026-10-01 清晨,五项终态)

**FP 链回溯+队列直读把最后两个真缺陷钉死并修复:**

1. **Gum 自身域未排除**(121b37e):thread-0 卡在 `gum_exec_ctx_recompile_block`,FP 链为 write_prolog↔vdso↔enumerate_modules↔interceptor_attach 四帧无限递归——follow 的线程在 Gum 内部调用里再次进入 stalker 记账。修:`Stalker::new` 以 dl_iterate_phdr 取本模块全跨度 `gum_stalker_exclude`。**实证:itimer_test 全套转绿(此前 RoughlyFairlyActive 挂)。**
2. **丢唤醒/丢令牌无自愈**(9287a58):ptrace 直读队列控制字——ctx 在环内、全员停泊、toWakeup=1 令牌挂着,且有 expected=0 停泊者;上游无限期等待的前提是"踢不动可新生 stub 线程",固定池没有。修:令牌循环 50ms 有界轮询,该族上限 50ms 自愈。**实证:socket_stress Reset/0 由永久楔死转 406s 通过。**
3. fork 路径韧性(7eab067):attach 失败不再 panic 掀翻容器(EAGAIN);syscall 线程应答 30s 有界。

**五项终态**:
| 测试 | 修复前 | 修复后 | 剩余定性 |
|---|---|---|---|
| itimer | 挂 2/4 | **全绿 PASS** | 无 |
| socket_stress | 第一子测楔死 | 子测逐个通过(406s/个) | 吞吐:12 子测×~400s≈80min>超时;单 socket 操作延迟是下一性能战场 |
| sigstop | 挂 | 挂 | 1000 fork×~1s,测试设计 vs AMS 地板 |
| wait | 挂 9/10 | 挂 9/10 | 最后子测 1024 fork+clone,同上 |
| proc | 挂 | 推进至 46/133 | 133 子测×fork,吞吐 |

**教训(已入记忆)**:①"楔住"必须先证死再谈机制——四轮里三轮是慢速推进被当成死锁;②ptrace 活体寄存器+共享字直读是终局手段,日志/台账看到的都是二手状态;③上游每个"无限期等待"都隐含其逃生口(新生线程/进程死亡可见性),移植时必须逐一核对我方有没有对等逃生口,没有就加有界。
