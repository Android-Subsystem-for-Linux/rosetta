# Android Worker 内原版 systrap 的可行性验证

## 当前结论

2026-09-26，arm64、API 36、4 KiB 页模拟器的真实前台 Service 进程中，**固定 gVisor release 的原版 arm64 `sighandler` blob 已运行 guest 代码**。同一进程先加载 ART 和 Go `c-shared`，Rust 创建原生 guest 线程；线程安装只作用于自身的 seccomp 后，不再返回普通 Rust/Go/ART 路径。客体始终在 AMS 管理的 Service PID 内。

探针使用的 blob 与 `third_party/gvisor` 内文件逐字节一致，SHA-256 为 `1fb69ffb9dab5a151fabe68147f2844e83fff431c4e8c0361824a0d8785fbf9d`。gVisor 固定起点为 `501da953ee3803d88004cba68c7cc85098c75dfb`，原版 C 源码来自同一 release 的 [sighandler_arm64.c](https://github.com/google/gvisor/blob/release-20260921.0/pkg/sentry/platform/systrap/sysmsg/sighandler_arm64.c) 与 [sysmsg_lib.c](https://github.com/google/gvisor/blob/release-20260921.0/pkg/sentry/platform/systrap/sysmsg/sysmsg_lib.c)。

这证明核心执行机制在该 4 KiB 环境可行；**尚未跑完整 gVisor baseline，也未证明 API 26 实机与所有厂商系统适用**。

## 已完成的设备探针

最初的过滤器探针在 FGS 中完成 `PR_SET_NO_NEW_PRIVS`、`seccomp(SECCOMP_SET_MODE_FILTER, flags=0)`、`SECCOMP_RET_TRAP`、独立 altstack 和保护页栈续跑。其他原生线程没有继承新过滤器。SIGSYS 的 `si_code`、架构、过滤器标记和 syscall 编号均正确；内核没有执行被截获的 syscall。该设备的 arm64 信号帧 PC 和 `si_call_addr` 均位于 `svc` 后，不能无条件再加 4。[Linux seccomp 规则](https://man7.org/linux/man-pages/man2/seccomp.2.html)

进一步的原版 blob 探针把 guest 指令映射在 `0x400000`，使用原版 `contextQueue`、`ThreadContext` 和信号处理程序，连续收到四个事件：

| 上下文 | 触发条件 | 交回状态 | 核对的现场 |
| --- | --- | --- | --- |
| 7 | `getpid` 的 `svc` | `SIGSYS`，PC `0x400008` | x18、x19、PSTATE、FPSIMD、TLS `0x555500001234` |
| 8 | 读取零地址 | `SIGSEGV`，PC `0x400014` | 第二套寄存器、FPSIMD、TLS `0x555500005678` |
| 9 | 无 syscall 的指令循环，控制线程定向发送 `SIGCHLD` | fault，PC `0x400020` | 第三套寄存器、FPSIMD、TLS `0x555500009abc` |
| 10 | 读取未扩容 memfd 的映射 | `SIGBUS`，PC `0x400030` | 第四套寄存器、FPSIMD、TLS `0x55550000def0` |

四项均为 `valid=true`。原版 blob 在不同客体上下文之间保存和恢复硬件 TPIDR_EL0；Rust 只装配原生线程、映射和初始信号。探针过滤器仅允许从 blob 页发出的 `futex`、`rt_sigreturn`、`sched_yield`，其余 syscall 返回 `TRAP`。控制线程在过滤器装好后发送初始信号；被过滤线程没有回到普通 Rust 循环。此探针验证允许集和指令地址边界，正式构建仍应复用 gVisor 的过滤器生成逻辑。

arm64 的原版 `syshandler` 快路径在此 release 中尚未实现；本次验证走原版 `sighandler` 的 SIGSYS 路径。[syshandler_arm64.S](https://github.com/google/gvisor/blob/release-20260921.0/pkg/sentry/platform/systrap/sysmsg/syshandler_arm64.S)

## ART 与 Go 信号处理链

普通 `sigaction(SIGSYS, …)` 在该 FGS 中返回成功，却只修改 ART 信号链的后续处理器：内核查询到的入口仍在 `libsigchain.so`。当 guest 占用硬件 TPIDR_EL0 时，这条入口在进入我们的处理器前崩溃。AOSP [libsigchain 源码](https://android.googlesource.com/platform/art/+/master/sigchainlib/sigchain.cc)显示入口会使用 `pthread_getspecific`。

临时探针通过 Linux `rt_sigaction` 安装第一层 TLS 无关的分流入口，同时保存原内核处理器。guest 的信号按专用 altstack 地址交给原版 blob；宿主线程信号跳转至保存的 ART/Go 处理链。设备结果如下：

- 简化桥接探针累计四次 SIGSYS，其中一次在 guest TPIDR_EL0 下触发；真实 SIGSEGV 也成功交接。该桥接探针返回普通 Rust 前恢复 bionic TPIDR_EL0；原版 blob 探针则不从 guest 返回 Rust。
- 未过滤宿主原生线程发出 SIGSYS，原处理链收到一次。
- 同 PID 的 Go `c-shared` goroutine 发生同步空指针故障后，Go 成功 `recover`；另一 goroutine 的文件心跳运行到第 100 次。

`rt_sigaction` 是定义明确的内核接口，但信号处置仍是进程级资源。正式实现必须保存并向宿主转发旧处理器，按线程/altstack 判别，防止 ART 后续重新占据第一层；不能把一次探针成功当作所有 Android 版本的保证。[Go 信号共存要求](https://pkg.go.dev/os/signal)、[sigaction 语义](https://man7.org/linux/man-pages/man2/sigaction.2.html)

## 4 KiB 迁移前仍需验证

1. 把探针的首层信号分流器收敛进 Rust `a64shim`，覆盖原版使用的全部信号，并验证多 guest 原生线程同时运行、嵌套故障和宿主信号转发；信号路径不得分配、加锁或调用 Go/ART。
2. 复用 gVisor 的正式过滤器生成结果，核对 Android 继承过滤器的动作优先级、可信 blob 指令地址和 `rt_sigreturn` 的 restorer 地址。当前探针过滤器只覆盖核心允许集。
3. 预留并管理完整 guest 地址窗，证明映射、解除映射、低地址 ELF 与 ART/Go 地址空间长期共存；本次只证明 `0x400000` 的一个页面可执行。
4. 接通现有的有序 `SCM_RIGHTS` 映射 FD 通道、Kratos 控制 RPC、Worker Service 生命周期和原版 sentry `Switch`，随后运行 arm64 baseline。
5. 在 API 26 及更多真实 4 KiB 设备上重复验证。当前可用设备为 API 36／4 KiB 模拟器，结果不能自动外推。

本轮按用户决定先跑通 **4 KiB 内核设备**。固定 release 的 arm64 gVisor 只有 4 KiB 与 64 KiB 的编译布局；16 KiB 支持另行设计，不纳入本轮验收。

探针源码位于忽略的 `.tools/seccompprobe`、`.tools/systrapstubprobe`、`.tools/gosigprobe` 和 `.tools/fgsprobe`。产品代码尚未切换到 seccomp。
