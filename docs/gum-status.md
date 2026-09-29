# Gum 专项当前结论

**2026-09-29，Gum(Stalker)路线已成为主线 rosetta 后端。** 完整上游基线 **229/255**(对比 main 的 seccomp 路线 224):我们失败而 main 通过的 = 0(零回退);main 失败而我们通过 = clock_nanosleep、concurrency、membarrier、pidfd、mmap_eternal。其余 26 个失败均为两路线一致的环境/权限类(外网、cgroup、dev、setns、uidgid)。基线窗口零新增 tombstone。原 seccomp 路线的完整工作保存在 `codex/systrap-backup-20260927/29`。

## 块内访存 run 摊销(O4)

socket 中位子项 21ms → 13ms(main=11ms);原 6 个限速超时测试全部转 PASS(itimer、pipe、socket_inet_loopback、socket_ip_tcp_generic_loopback、socket_ipv4_udp_unbound_loopback_nogotsan、socket_unix_dgram_local);fork 子项与 main 的差距从 ~+63% 压到 ~+36%。机制:块内相邻访存把 x16/x17 钉住为宿主/客体基址,成员访存单条指令,区间记账免重复边界检查,写回成员随写回同步;verbatim 白名单纯指令字解码,任何全量翻译/callout/块尾前强制 flush。`ROSETTA_DISABLE_RUN=1` 可整体回退全量路径。

## fork 路径实测分解(bootlog/rzvLog 打点)

fork 子进程 start→首上下文 218ms(Stalker 初始化 39ms、线程拉起 6ms、首发上下文队列拾取 ~31ms、sentry 侧 ~10ms);fork 系统调用→子进程 start ≈ 605ms(AMS/zygote/ART 进程引导,模型硬约束)。冷翻译在执行段,不在引导段。sentry 会合不是瓶颈。

## x64(box64)状态

x64 机制已落地 main:官方 Debian box64 0.4.3 成品 + glibc 2.44 闭包经 go:embed 嵌入(LFS),引导时写入客体 tmpfs(`/usr/libexec/x64loader`、`/usr/lib/x64loader`、`/var/cache/x64loader` 宿主后端缓存),x86_64 ELF 经内核 binfmt 后备规则(魔数取自 box64 官方配置)直接转发执行并注入打包 glibc 的 `LD_LIBRARY_PATH`。启动崩溃根因已修复(frida-gum arm64-linux 缺 PAC 探测,见 docs/x64-investigation.md);设备验证:`/bin/hello_x64` 直接输出 hello exit=42、`box64 --version` 正常、arm64 冒烟无回退。已知待办:box64 dynarec 缓存目录已接线但未经动态链接 x64 负载压测。**HWCAP 暴露已完成**:gVisor cpuid 的 auxv/cpuinfo 初始化已移植到 android(`1e17139`),sentry 恢复 `cpuid.Initialize`(`4ca9368`),客体 Features 呈现 fp/asimd/atomics/crc32 等位(白名单见上游 AllowedHWCap1/2,HWCAP2 恒 0),socket_abstract 全量通过、TCP 单项墙钟不变、fork/unshare 链路正常。曾记的"HWCAP 20x 回退"与"fork 挂起"均已证伪(前者系设备降级误归因,后者系探针自身 clone 参数缺陷与环境状态叠加)。

以下为该结论形成过程(2026-09-27 的探针阶段记录):

## 已经在设备上证实

| 问题 | 结果与范围 |
| --- | --- |
| 各 worker 的独立地址窗口 | 两个 `isForeground=true` 的 Service PID，各预留 256 GiB 空 memfd 底板，基址分别约 64 GiB、80 GiB。同一约 2 GiB 逻辑页可各自映射到 `Bᵢ＋G` 并原子恢复底板。 |
| 指令级偏移 | 在两个异基址 Service PID 执行同一低逻辑地址代码。Transformer 内联处理了本探针中的普通读写、逻辑 SP 的读写和预索引栈存储、`LDXR/STXR`、PC 相对取址及间接跳转。检查了逻辑寄存器、内存结果与逻辑 PC；无逐次访存 callout。**这是指定指令序列，不是完整 A64 覆盖。** |
| 栈边界 | 硬件 SP 仍指向原生安全栈；guest 逻辑 SP 在已映射页起点时，Gum 辅助代码不先踩 guest 保护页。guest 自身的预索引存储触发预期故障，故障地址可回译；修正为访存成功后才提交逻辑 SP。两个含 ART＋Go 的 FGS 均输出 `GUARD_PASS`。 |
| 稳定完整入口 | 使用公开 `gum_stalker_follow_me` 从受跟踪的入口块进入，Transformer 在目标块入口恢复 x0–x30、NZCV、FPSIMD、FPCR/FPSR；不直接跳入 Gum 内部缓存体。相同原生线程的缓存续跑及切到第二组 task 现场通过；两个含 ART＋Go 的 FGS 均输出 `PUBLIC_ENTRY_PASS`。逻辑 SP 作为独立 task 状态保存。 |
| guest TPIDR | 探针将 guest `MSR TPIDR_EL0` 改写为 bionic TLS 中的虚拟值写入，将 `MRS TPIDR_EL0` 改写为虚拟值读取。两个含 ART＋Go 的 FGS 中，guest 读回正确，硬件 TPIDR 保持宿主值。 |
| 零 syscall 中断 | 定向信号处理器只通过裸 `gettid` 查预登记原子线程槽并置标记；缓存块内联安全点在正常上下文接管现场。两个 guest 线程共用进程级 Stalker 的探针连续 11 次通过；两个含 ART＋Go 的 FGS 也通过。所测投递到安全点约 0.1–1.5 ms。**当时仅核对 q0/q31；扩展到全部向量寄存器后，原版分支路径失败，见下文。** |
| 缺页与代码失效 | 空 memfd 的首次代码取指、数据读取分别触发真实故障；公开 GumExceptor 探针映射后从原指令续跑。两个含 ART＋Go 的异基址 FGS 均输出 `FAULT_PASS`。另在安全点停稳后改写 JIT 源码，控制线程调用公开 `invalidate_for_thread`，两 FGS 续跑均看到新指令。 |
| 向量现场补丁 | fork 从 17.17.0 节点仅增加 Gum 最小序言/尾声对 q8–q31 的保存恢复。无地址改写的最小反例由失败变为通过；两个含 ART＋Go 的 FGS 完整 32 个 Q 检查均通过。用 fork 构建出的 APK 再次通过双 FGS 的入口、栈边界、故障、JIT 与地址偏移回归。详见[修复证据](gum-fpsimd-review.md)。 |
| 公开入口与共享队列 | 双 FGS 的普通原生调用入口及其低地址偏移组合通过。正式 Rust worker 使用普通调用与目标块全现场前缀；原版 systrap 队列探针已在 `Bᵢ＋G` 代码页通过同上下文 syscall 直返、逻辑地址间接跳转、跨 task、虚拟 TPIDR 和 FPSIMD，含 `SCM_RIGHTS` FD 模式。产品不读取 Gum 私有缓存体地址。 |
| worker 自有地址窗口 | Rust 不再固定占用宿主的 guest 地址；每个执行进程独立选择 `Bᵢ`，Go 只读取 `0..L` 的逻辑容量。`mmap/mprotect/munmap` 的共享页执行端按 `Bᵢ＋G` 操作并恢复空 memfd 底板。三次独立原生进程得到不同基址；两个含 ART＋Go 的 FGS 进程在产品预留模式下均得到 256 GiB 并通过低逻辑页映射。完整 Transformer 指令覆盖尚未完成。 |
| 容量协商与取消 | sentry 先经 Kratos 会合取得首个 executor 的实际逻辑容量，随后才交付共享页；新 executor 容量不足时拒绝加入。未认领的 worker 可通过控制 RPC 取消并结束等待。Android arm64 设备上的 Go 控制面测试已通过。 |
| 公开接口改写动态控制流 | 设备原生探针把逻辑目标先转为 `Bᵢ＋G`，Gum 再执行间接跳转、调用及返回；目标块恢复 guest 寄存器。`BR` 自环及 500 万次 `BLR`/`RET` 往返通过，后者只编译 3 次。**这证明公开 Transformer 路径可行，不代表正式实现已覆盖任意目标、并发或异步现场。** |
| Gum 内部代码地址映射 | 本地 fork 的独立提交 `af3bb81` 增加进程无关的可选连续窗口映射。设备原生探针通过 `BR`、`BLR/RET`、直接 `BL/RET`、x16/x17 目标寄存器、非零及反向偏移基址；三种越界目标均走确定故障出口并保留所测 guest 寄存器。双 FGS 在不同基址、ART＋Go 共存条件下通过 500 万次调用返回与越界故障，见[调用日志](../tests/gum_fgs_probe/results/2026-09-27-code-map-logcat.txt)和[故障日志](../tests/gum_fgs_probe/results/2026-09-27-code-map-fault-logcat.txt)。**正式访存转换、故障续跑及真实 guest 尚未验收。** |
| 代码页边界 | 本地 fork 独立提交 `bdf527b` 提供通用迭代器续行接口。正式 Rust Transformer 在每个客体代码页边界结束当前块，由 Gum 在真正续行时再进入下一页，避免解码器提前读取空 memfd 页。含 FD 模式与同址对照均通过。 |
| 正式数据访存接线 | Rust 的独立 `binding/memory.rs` 统一计算逻辑有效地址、检查 worker 窗口、借用并恢复通用寄存器；受控 systrap 队列 guest 已通过整数 8/32/64 位读取、64 位写入、x16 目标/基址、逻辑 SP、ADR、整数与 Q 向量成对访存、单访存前后写回，以及排他和 LSE 原子访存。其余已识别访存明确陷入，不会原样访问宿主地址。 |
| 数据缺页与拒绝路径 | 变换时记录生成访存指令与逻辑源 PC；信号侧用原子表查找，恢复借用寄存器，从原生信号帧读取 PSTATE 和 FPSIMD，向原版 systrap 队列报 `FAULT`。4 KiB Android 原生进程在普通及 FD 模式下完成缺页、补页、原指令重试；FD 模式逐项校验 x0–x30、逻辑 SP/PC、NZCV、32 个 Q、FPCR/FPSR、虚拟 TLS、siginfo 与 ESR。逻辑窗口越界上报 `SIGSEGV`，无法转换的访存编码上报 `SIGILL`，受控探针均通过。 |
| 取指缺页交接 | 完整现场入口用标准 `process_vm_readv` 预检首条指令；Gum 的可选冷路径校验器在已映射客体代码转往新代码块时检查目标，再让解码器读页。校验失败后走原有确定断点，Rust 取回完整现场并通过原版队列报 `FAULT`。4 KiB 设备的 FD 模式通过首次取指、间接跳转取指缺页、补页和重试，后者校验全部 x0–x30、逻辑 SP/PC、NZCV、FPSIMD 与虚拟 TLS。缓存命中不调用校验器；代码映射变化必须使缓存失效。 |
| 零 syscall 自旋中断 | 正式 Transformer 在客体基本块入口内联检查当前上下文的 `Interrupt` 原子字段；仅在置位时调用 Gum callout 保存现场，向原版 systrap 队列报 `FAULT` 和平台中断信号。4 KiB 设备的 FD 模式通过无限用户态循环的中断、x0–x30、逻辑 SP/PC、NZCV、FPSIMD、虚拟 TLS 检查，并切到另一客体上下文续跑。Go `Context.Interrupt()` 的 worker 接线仍待完成。 |

诊断 APK 位于 `tests/gum_fgs_probe`，其 Go `c-shared` 库只用于让 Go 运行时与 ART、Gum 同进程共处；正式构建目标仍是单 `libgojni`。测试服务在输出结果后主动结束进程，故其生命周期不是产品验收。

## 已测的热路径代价

- 500 万轮读改写循环：同一模拟器上，Gum 原样跟踪约 9–12 ms；每次访存独立计算偏移约 28–34 ms；同块相邻读写共用一次地址计算约 19–20 ms。ART＋Go FGS 中分别观察到约 12、33、19 ms。它表明偏移改写有明显成本，且块内优化有效。
- 500 万轮单指令自环：Gum 原样跟踪约 1.6–2.6 ms；每轮内联检查中断标记约 9–10.5 ms，约慢 4–6 倍。这是刻意构造的最短循环；Wine/DXVK 整体成本尚未测，不能由此宣称不可用。
- 为补偿原版 Gum 分支慢路径漏存的 q8–q31，用公开 Transformer 在每个分支前把这 24 个向量寄存器压到原生栈、在目标块恢复。全 32 个向量寄存器检查通过，但相同约 50 ms 自旋期间，循环次数从块内直接分支的约 2,700 万降至约 470 万，**该诊断修法约慢 5–6 倍**。它不是对真实 Wine/DXVK 的性能预测。
- 500 万次间接调用与返回的原生探针：原样跟踪重复测量约 20–33 ms；公开接口偏移重写约 54–64 ms。此序列几乎全是间接控制流，约慢 2–3 倍；不能外推为应用整体开销。当前探针为单线程，借用宿主栈及进程内原子槽位，正式接线须按 guest 线程隔离状态并验证栈保护页与中断现场。
- 同一密集调用返回探针改由 Gum 内部转换后，缓存命中重复测量约 20–22 ms，接近原样 Gum 的稳定测量；两个 FGS 分别约 24 ms、23 ms。它只衡量控制流转换，**不包含数据访存偏移的成本**。
- 以上均是缓存命中测量；原生对照受模拟器调度影响较大，主要比较同类 Gum 热路径。

## 尚未证实、继续阻挡全面迁移

1. **完整指令覆盖：**上述探针只覆盖若干具体编码。仍须覆盖其他普通和特殊访存、原子与排他序列的复杂组合、SVE/SME、权限与异常细节、间接跳转的所有目标和 PC 相对指令。公开控制流探针在目标块恢复 guest 寄存器，尚需验证任意目标、并发、异步中断及保护页，不能直接进入产品热路径。未知编码须拒绝，不能悄悄 `keep()`。
2. **其余 CPU 状态：**已修复并验证当前 q16–q18 缺口；FPCR/FPSR、PSTATE 除 NZCV 外的可见状态以及其他 Gum 内部路径仍须逐项审计。当前补丁的长期维护和升级成本也需计入。
3. **故障现场：**正式 Rust 队列的数据与取指缺页、窗口越界、暂不支持的访存编码及共享标记中断已通过受控 guest；Go 中断接线、其他隐式访存和并发代码改写仍需验收。Gum 的 Linux ARM64 `GumCpuContext.nzcv` 在信号解析中被置零，因此故障现场以原生信号帧为准。
4. **并发与生命周期：**已证实“停稳、改写、失效、续跑”；尚未覆盖 Box64 多线程并发写同一代码页、跨线程缓存版本、线程退出后的 TID 复用和任务/地址空间回收。内联目标块寄存器恢复检查的成本也要计入真实负载。
5. **正式接线：**受控 guest 已接入原版 systrap 共享队列及有序 FD；尚未接入 gVisor sentry 的 `MapFile`、VMA、真实 `libgojni`、Kotlin spawn 与 Kratos 注册发现，也没有跑 224/255 arm64 baseline 或 Wine/DXVK。完成这些前不会迁入 systrap 业务成果。

**现阶段判断：固定 fork 的向量修复、独立代码地址映射、正式数据访存、缺页续跑和零 syscall 循环中断均通过相应设备探针；完整指令覆盖、Go 控制面接线、任务生命周期和 arm64 baseline 仍是全面迁移前的验收门槛。syscall 保留现有 Gum callout。**

真实 guest 路径跑通后再做每个 worker 独立基址的数据访存偏移性能专项：先完整阅读 `entry_public_probe.rs` 的现有读写及成对复用实现，按指令类别拆分动态成本，以相同负载比较原样、逐次、成对和候选方案；此专项不改变 syscall、安全点或线程调度。
