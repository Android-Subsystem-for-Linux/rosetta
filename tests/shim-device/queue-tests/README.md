# 原 Go 队列与 Rust 执行端互通

测试直接调用当前 `runtime/core/sentry/pkg/sentry/platform/systrap` 的生产者与等待原语，不复制共享结构、取票协议或 futex 等待实现。Bazel 测试目标只在显式构建时向 systrap 包加入测试驱动源码，不修改 `runtime/core` 文件或产品构建链。

```sh
bazel run --config=local //tools/device -- queue -serial SERIAL -reuse released
bazel run --config=local //tools/device -- queue -serial SERIAL -reuse state
bazel run --config=local //tools/device -- queue -serial SERIAL -rounds 64 -event read
bazel run --config=local //tools/device -- queue -serial SERIAL -rounds 64 -event write
bazel run --config=local //tools/device -- queue -serial SERIAL -rounds 64 -event interrupt
```

工具以产品的 CGO=1、`rosetta_mobile_assets` 构建 Android ARM64 驱动（`overlay/` 经 Go build overlay 加入 systrap 包），与 Rust `queue_peer` 一同推到设备运行；报告保存两者的 SHA-256、设备日志与发射物。默认 16390 轮、`released` 与 `syscall`。`-event` 只接受 `syscall/read/write/interrupt`，其它值直接报错；不传给 Rust peer，不增加共享协议字段。`-timeout=30s` 限制整个独立诊断会话，不改变 baseline 时限。16390 轮从原 `q.init` 的 near-wrap 起点自然跨 uint32 票号回绕；不人为改 start/end 来缩减工作量。

## 测试端契约

| 内容 | 契约 |
|---|---|
| 共享文件 | 继承的 FD 3 为唯一 memfd，Go 与 Rust 各自映射，VA 无需相同 |
| CLI | Go 传十进制 `--queue-offset`、`--queue-length`、`--context-offset`、`--context-length`、`--message-offset`、`--code-offset`、`--file-size` |
| 文件布局 | queue 起点为 0，长度为实际 sizeof(contextQueue) 向 4096 对齐；其后为 `AllocatedSizeofThreadContextStruct*(maxGuestContexts+1)` 的完整 context 区，再各一页 Msg 和代码 |
| stub 逻辑地址 | queue/context/Msg 为 `(1<<47)+文件偏移`，Rust 经独立地址空间的 stub 投影访问 |
| guest 代码 | 文件代码页映射到 guest `0x10000`，SP=`0x14000`，TLS=`0x18000+(round%16)*8`；代码不访问该栈 |
| 执行身份 | Msg.ThreadID=7，Self 为逻辑 Msg 地址，初始 State=Initializing |
| 启动/关闭 | 真正消费者可运行后 stdout 首行 `READY`；stdin EOF 请求停止，Rust join 全部共享读者后才退出和回收映射 |

各事件保留 16 字节代码、文件布局和七个 Rust CLI 参数。前三条均为 ADD X0,X0,X1、EOR X16,X16,X17、MRS X2,TPIDR_EL0；末条按事件选择：

| 事件 | 末条与输入 | 完成期望 |
|---|---|---|
| syscall | SVC0 | SyscallTrap、SIGSYS、PC=0x10010；用原 Go getters 核 CallAddr=完成PC、Syscall=低32位X8、Arch=AUDIT_ARCH_AARCH64，以及 Code=SYS_SECCOMP、Errno=0；每八轮一次令 X0 低 32 位为 -513，调用原 updateSyscallRegs 确认 PC 不再加 4 |
| read | LDR X1,[X1]，X1=0x1f000 | Fault、SIGSEGV、PC=0x1000c、地址=0x1f000；目的也是基址，错误后 X1 原值属于架构定义现场 |
| write | STR X0,[X1]，X1=0x1f000 | Fault、SIGSEGV、PC=0x1000c、地址=0x1f000 |
| interrupt | 代码仍以 SVC0 结束，入队前调用原 sc.setInterrupt | Fault、SIGCHLD、Code=Errno=0、Interrupt 清零；前三条也不得执行，PC/GPR 保留全部输入值；不将 SIGCHLD union 当 fault 地址读取 |

Rust peer 的 guest 容量为 0x20000，其中 0x1f000 未映射，保留 PROT_NONE。Rust 必须经真实 Compiler/Arena/ExecutionThread 执行共享来源，不能在测试 peer 手算寄存器冒充翻译；已排队中断应先经 take_interrupt 检查后回交。

每轮检查事件对应的全部 31 GPR、SP、PC、完整 PSTATE、TLS、32 Q、FPCR/FPSR、未使用 FPState 尾部、原源码整页、logical Msg.Context、LastThreadID、timestamps、完成 state/signo、FPStateChanged、Interrupt 和队列计数。

读写事件必须返回非零真实 syndrome，且调用当前 Go `sigErrorToAccessType` 严格得到 Read/Write。每轮记录实际 siginfo 的 errno/code/地址、ESR 和完整字段；本互通端没有同线程原生 oracle，因此不将观测到的 si_code 记作原生等价证明，也不使用 `1|2` 宽松断言伪装逐字相等。缺席的 syndrome 不作为 0 接受。syscall/排队中断则按该软件事件契约要求 SigError=0。

FPState 使用实际 `arch.FpsimdContext` 的序列化载荷，从 Fpsr 字段开始去掉 head；对应上游 ARM64 stub 从 `&fpsimd_context.fpsr` 复制 520 字节。它不是带 magic/header 的 Linux 信号记录。字段布局仍来自当前实际 Go 类型与 shim 生成 ABI。

## 发布、复用和死亡

实际调用 `contextQueue.init/add/isEmpty/queuedContexts`、`subprocess.kickSysmsgThread/getThreadContextFromID/incAwakeContexts/decAwakeContexts/wakeAllContexts`、`sharedContext.state/setState/resetLatencyMeasures/disableSentryFastPath/threadID/isAcked`、`ThreadContext.Init/SleepOnState`。fixture 登记已经存在的一个 Rust consumer，由原 canKick 判断是否发 token；不每轮额外强行唤醒来掩盖 active 计数或二次查队列问题。

- `released` 轮转所有合法 slot，完成 state 可见后再等 ThreadID 归还，建立保守的基础互通对照。
- `state` 固定复用 slot 0，只凭完成 state 立即读结果并重新发布，不等待 ThreadID invalid。再次发布只改 Sentry 拥有的 payload 与状态，绝不整结构清零或每轮 Init 来提前抹除旧 owner。

这两模式当前只有一个 consumer；单消费者同一线程会先完成旧 complete，再取新任务。`state` 通过不证明多消费者的旧尾写覆盖新 owner 竞态已消失；该竞态仍需不同 ThreadID 的并发消费者和可控暂停实验。

测试外层只负责整体 deadline 与死亡检查；等待调用真实 `ThreadContext.SleepOnState`。它不伪造 hosted attachment，不声称覆盖完整 `waitOnState`/dispatcher 的生命周期。Go 仅在实际 child `Wait` 返回后置 dead 并调用原 `wakeAllContexts`；stdio 关闭不代表死亡。异常或 deadline 会先取消、等待确认 child 退出，再释放共享映射。这是独立互通验证，不能代替普通程序、产品接入或性能验收。
