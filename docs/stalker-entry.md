# Stalker 执行入口与上下文交接

## 已验证的快路径

普通 `svc` 由 Gum callout 截获。worker 将原始寄存器写入 systrap 的 `ThreadContext`，PC 写为 `svc` 地址加 4，状态写为原版 `CONTEXT_STATE_SYSCALL_TRAP`。sentry 回答后，如果继续的是同一客体上下文，且只需写回 Gum callout 能正确恢复的寄存器，callout 直接返回，Gum 继续执行该块。正式构建不插入每块 `restore_x17`，也不在 syscall 后跳 `exit_trampoline`。

arm64 模拟器探针连续三次完成共享现场交接，结果为 `101,102,103`；第二次到第三次的 guest 块变换计数为 `1→1`，确认缓存命中仍走直返。另一个探针用同一个进程级 Stalker 同时跟踪两个线程，虚拟 TPIDR 值各自保存在 bionic TLS，真实 TPIDR 不变。

## 已验证的完整入口候选

对于首次进入，设备探针在当前线程建立 Gum 跟踪后，先调用公开的 `deactivate`，再调用 `prefetch` 编译目标块，最后调用 `activate`。transformer 记录目标块变换体的地址。Linux 信号帧一次恢复 x0–x30、SP、PSTATE、FPSIMD，并把 PC 指向该变换体；客体 TPIDR 值预先写入本线程的 bionic TLS。冷入口与已缓存块入口均通过了寄存器检查和跨到第二个 guest 块的执行检查。另一个探针把 guest `x18` 设为不同于宿主的值，也通过了两次 `svc`。直接在仍被跟踪的执行段调用 `prefetch` 会卡住，探针只在停用跟踪后调用它。

这条候选使用了 Gum transformer 可见的输出地址，但“从外部直接进入变换体”不是 Gum 文档承诺的上下文切换接口。固定版本设备探针现已覆盖单块、缓存命中、跨块、跨线程失效后的显式重编译，以及模拟器双 FGS Service 进程。正式采用前仍须验证真实代码内容变化后完整入口、同时运行的多线程切换、异常与信号，以及真实 Android 设备。`x18` 的一次设备通过不能覆盖所有启用 ShadowCallStack 的系统组件。

## 不同上下文的切换点

Gum callout 写入 `CpuContext.pc` 后，执行仍回到原块；设备探针得到原块结果 `1`，没有跳到目标块结果 `2`。Gum callout 对 x19 的写回也未生效。Gum 在调用用户回调前后维护 `pending_calls`，因此在回调尚未返回时用信号帧直接改入另一个上下文会跳过收尾。

A 已获确认：只在 sentry 决定切换上下文、或必须改写 callout 无法恢复的现场时，在 **SVC 块尾**加入条件控制转移。普通 syscall 直返不经过它。Gum 完成回调收尾后，控制进入本线程的原生调度代码，再按上述完整入口进入新上下文。这不是按每个基本块补救寄存器；只有发生上下文切换时才走冷路径。

Rust worker 执行端已经接入原版 `contextQueue` 和 `ThreadContext`。设备探针让同一上下文只更新 `x0` 后直返；随后把 PC、`x19` 与虚拟 TLS 改为另一现场，验证 SVC 块尾进入原生调度栈、完整信号帧恢复并在第二个 guest 块继续执行。等待 sentry 的 Rust 回调先换到独立原生栈，返回前恢复 guest SP。普通 syscall 增加一次内联切换判定，非 syscall 块没有恢复回调；切换增加一次控制转移、信号帧恢复，缓存未命中时还需编译。实际耗时仍须在真实 Service 上测量。

FD 装配入口现在直接接收队列、现场、syscall 请求页和有序 FD 通道。Rust 在 worker Service PID 内建立共享映射，FD 本身仍归调用方。设备探针从 memfd 映射两个原版共享结构，经 `SCM_RIGHTS` 送入一张可执行映射，再按原版 syscallThread 请求序号执行 `mmap`、`munmap`；三个客体 `svc` 依次验证同上下文续跑和跨上下文完整入口。第二次请求可在第一次回复后立即发布；执行端先推进预期序号再唤醒 sentry，避免该竞争被误报为请求跳跃。

双 FGS Service 探针现已在 ART 宿主下重复这组三次 `svc`：sentry 与 executor 分属两个被 AMS 标记为 `isForeground=true` 的进程，客体线程只在 executor PID。首个 `svc` 核对 x16–x19、SP、PSTATE、FPSR、FPCR、FPSIMD 与虚拟 TPIDR；第二次只修改 x0 后沿同一上下文直返；第三次由 sentry 改写 PC、x19、x0 与虚拟 TPIDR，再经完整入口进入另一客体块。测试结果通过，并在清空前次结果文件后重装运行复核。它证明这条入口与交接路径在模拟器 FGS 中可用；真实设备上的信号冲突、异常和中断仍须另验。

候选方案 B 是每个客体上下文长期占用一个原生线程，使其始终在原 callout 内等待自身被恢复。这增加线程和栈的数量，也偏离 systrap 的线程池与共享上下文队列方式；首次进入、信号和 `exec` 仍需完整现场入口。Gum 公开 API 的核查见下文；修改 Frida Gum 已被排除。正式构建没有每块 `restore_x17`，也不使用旧的 `exit_trampoline` 或 `br x17` 入口。

完整入口的信号处理器须与 Go/ART 共存。设备上普通 `go test` 可执行文件已占用候选的 40–63 号实时信号，导致该探针拒绝启动；同设备上的 Go `c-shared` 库由 ART `app_process` 加载后，这 24 个信号均未被占用，Kratos/FD 装配和 Rust 入口启动成功。Go 的[信号文档](https://pkg.go.dev/os/signal)区分了普通可执行文件与 `c-shared` 的处理器安装规则。此结果仍未覆盖真正的 FGS Service 与厂商系统运行时，正式入口继续检查是否有空闲信号，绝不覆盖已有宿主处理器。

## 公开 API 核查进度

已按固定版本 [Stalker 头文件](https://github.com/frida/frida-gum/blob/17.17.0/gum/gumstalker.h)逐项归类公开方法。`follow_me` 从调用点的返回地址开始，`activate(target)` 的参数是结束强制跟踪的边界，`prefetch` 只把块编入本线程缓存；这三者都不接收完整客体现场。`run_on_thread` 的回调参数是 `const GumCpuContext*`，用于在目标线程运行回调，不能作为写入现场的契约。[ARM64 实现](https://github.com/frida/frida-gum/blob/17.17.0/gum/backend-arm64/gumstalker-arm64.c)还会在这条路径使用 `x17` 作长跳转暂存。`Observer.switch_callback` 能在块切换点修改生成代码的目标地址，但没有通用寄存器或浮点现场参数。缓存、探针、信任阈值和生命周期方法也没有完整现场入口。

`GumArm64CpuContext` 包含通用寄存器、SP、PC、NZCV 和向量寄存器，却没有 FPCR、FPSR 或虚拟 TPIDR 的字段；所以即使某个 API 允许写回该结构，单靠它仍达不到我们的完整现场要求。`gum_process_modify_thread` 在 Android/Linux 内部临时创建辅助进程、以 ptrace 修改**原 worker 线程**，最后 `waitpid` 回收辅助进程。用户允许这种短时控制操作；guest 指令必须始终在 AMS 管理的 worker Service PID 内执行。此路径需要在目标 release APK 中验证 SELinux 与辅助进程意外退出的收口。[Frida 17.17.0 Linux 实现](https://github.com/frida/frida-gum/blob/17.17.0/gum/backend-linux/gumprocess-linux.c)

在已跟踪线程内失效自身缓存的探针卡在失效调用；正式 Rust API 已拒绝这个调用位置。改为控制线程调用后，公开的 `gum_stalker_invalidate_for_thread` 按**精确基本块起点**失效成功；执行线程的 `prepare_entry` 用公开 `recompile` 重编译该块，再进入新变换体。设备探针把 JIT 源字节的 `mov x9,#1` 改为 `mov x9,#2`，两次 guest `svc` 都见到新值，排除了仅对原字节重编译的假阳性。代码变更必须从控制线程调用；失效 API 无返回值，release Service 的 SELinux 和失败收口还要单独验收。

这条 API 不能充当运行中线程的异步中断。设备上的单指令自环块持续运行时，控制线程对其块起点调用 `invalidate_for_thread` 一秒仍未返回；固定版本 Gum [实现](https://github.com/frida/frida-gum/blob/17.17.0/gum/backend-arm64/gumstalker-arm64.c)在目标 PC 落于块入口失效跳板范围内时反复重试。它适合在 syscall 交接处已停稳的线程上失效缓存；并发执行中的代码改写、`mprotect` 和 sentry 异步中断还需要独立的安全点或先停稳机制。不能把这一负面探针计为中断已实现。

另一项公开设置是 `trust_threshold=-1`，使 Stalker 每次到达缓存块都比较源字节；`0` 的含义恰好相反，是立即信任且不再检查。[固定版本说明](https://github.com/frida/frida-gum/blob/17.17.0/gum/gumstalker.c)也说明 `-1` 的逐次比较代价；ARM64 实现会减少静态回填机会，不能在未测量性能、guard SP 和热缓存命中前将它设为全局默认。它解决的是代码内容变化发现，不代替异步中断。

## 尚未消除的兼容差异

guest SP 在可写页起点、下方为保护页时，不经 Stalker 的原生 `svc` 设备探针退出码为 0；同一现场经过 Gum callout 时在 Rust handler 前 SIGSEGV，退出码 139。Gum 的回调序言要在 guest SP 下方保存现场；原版 systrap 的信号处理器使用独立 altstack。普通路径仍保留 callout，异常路径是待确认的架构接缝。还须在真实设备上的 FGS Service、信号/故障、并发客体线程以及启用 ShadowCallStack 的环境中验证。

继续验证后，冷入口和缓存入口的首次异常均定位到固定版本 Gum 的 `stp x19, lr, [sp, #-144]!`；原生信号帧中的 SP、x16、x17、x19、LR 仍等于客体原值。通过[公开的 GumExceptor 接口](https://github.com/frida/frida-gum/blob/17.17.0/gum/gumexceptor.h)注册的设备回调同时收到 Gum 现场与原生信号帧，避免另装 SIGSEGV 处理器覆盖 Go/ART。该探针仅记录异常并退出；尚未把异常交回 systrap 或验证处理后的续跑。因此异常回退仍是待确认设计，不能计为已修复。

后续的间接分支循环探针把 guest SP 放在可写页起点，**没有执行 syscall** 也会在 Gum 的 `stp x16, x17, [sp, #-144]!` 处触发 SIGSEGV；GumExceptor 收到的 x16/x17/x19 和 SP 仍是指令执行前的客体值。因此 guard SP 回退范围必须覆盖 Gum 的分支辅助代码，不能只修 `svc` callout。定位与现场捕获已验证，续跑仍未验证。

对正常栈上的同一间接分支循环进行 64 次异步信号采样，23 次落在 Gum 辅助代码，x16/x17 已不是 guest 值；旧工程仅凭 slab→源 PC 映射上报全帧会失真。设备探针只接受可证明为原样 guest 指令的输出区间，其他位置返回并重试：91 次投递收集到 64 个安全点，全数保留 x16/x17/x19。这个结果只覆盖一段由 128 条 `add` 和间接分支组成的循环；生产中还需对每类变换代码建立准确的安全点映射和超时收口。
