# shim：新一代执行端

[文档目录](../README.md) · [代码生成](codegen.md) · [Hosted 执行](hosted.md) · [分层成本](../results/shim.md)

`shim/` 是用 Rust 独立实现的执行端：解码 guest 指令，经同一个 A64 后端生成满足地址窗口、虚拟 TLS 和 syscall 虚拟化契约的机器码，在 executor 的原生线程上执行，并按上游 systrap 协议把 syscall、故障和中断交回 Sentry。它将替换旧执行端 a64shim，切换状态只在[总体架构](../architecture/overview.md#执行端)维护。

| 问题 | 现状 |
|---|---|
| 能运行什么 | 原始 A64 程序经Go Sentry/appfs 运行：BusyBox shell、文件操作、子程序 exec、16 MiB sha256sum。验证在独立 Android 原生进程中完成（[hosted-tests](../../shim/tools/hosted-tests/README.md)），尚未进入 APK |
| 多快 | [分层成本](../results/shim.md)记录 A64 独立执行器的测量，结论只对应其中注明的源码与构建；x64 普通程序性能尚未测量 |
| x86_64 | 由 shim 自带的 x64 前端直接译码并生成 A64，不依赖 Box64；独立 x64rt 不加载 x64 动态链接器或 x64 运行库，没有 A64 Linux 库 wrapping，引用外部符号的动态程序明确报错 |

```mermaid
flowchart LR
    A[A64 原始字节] --> AF[A64 前端]
    X[x64 原始字节] --> XF[x64 前端]
    AF --> B[Block：按ISA译码的可达区域]
    XF --> B
    B --> C[A64 后端 Compiler]
    C --> P[不可变 Artifact]
    P --> E[Executable：Arena 中的执行视图]
    E --> T[ExecutionThread 执行]
    T -->|跨产物| D[固定原生分派器]
    D -->|命中| E
    T --> R[边界 / 同步故障 / 控制通知]
```

Artifact 是一次编译的产物：进程地址无关的机器码、逐原生 PC 的恢复记录和衔接偏移。Executable 是它在本进程代码区（Arena）中发布后的可执行视图。

## 模块

| 模块 | 职责 |
|---|---|
| `source` | 唯一的原始来源：ISA 与按地址排序的真实字节段。逐段字节相等才算同源 |
| `target` | 编译条件：guest 承诺的 A64 特性与原生代码要求的特性（DIT、LSE），显式构造，不探测编译主机 |
| `frontend` | A64 轻路径保留可直接执行的原编码，只展开需要虚拟化的效果；x64 用 yaxpeax-x86 译码。共享扫描器收集可达指令，支持 x64 变长与重叠入口，详见[代码区域](codegen.md#控制流与代码区域) |
| `ir` | 共享操作：逻辑寄存器、有效地址、TLS、访存次序、运算与标志、控制转移。A64 不强制展开成 SSA |
| `backend` | `Compiler::compile_block(block, target)` 消费已译码区域，生成机器码、恢复记录与衔接偏移，产出 `Artifact`；`compile` 接收显式线性 Source |
| `recovery` | 纯 Rust 的位置解释：从原生信号现场与入口 Frame 重建 guest 架构状态，不读宿主内存、不分配 |
| `state` | guest `Frame`（GPR、SP、PC、PSTATE/RFLAGS、Q、TLS，以及 x64 的 x87/MXCSR 状态）与一次原生调用的 `NativeControl` |
| `bootstrap` | 由 `proto/` 生成的引导与就绪消息 |
| `runtime` | 唯一允许 `unsafe` 的层：Arena、执行线程登记、信号、原生分派、地址空间、systrap 协议视图、Hosted Executor；`runtime::abi` 是从 Go systrap 声明生成的共享布局常量（`shim/tools/abi`） |

## x86_64 前端

```mermaid
flowchart LR
    X["x86_64 原始字节"] --> F["yaxpeax-x86 译码"]
    F --> I["共享 IR：寄存器、标志、访存与控制流"]
    I --> B["A64 后端"]
    B --> S["shim 执行与精确恢复"]
    S --> R["Frame 与执行边界：Stop"]
```

x64 前端与 A64 前端共用后端和运行时，但不调用 Box64。当前覆盖整数、控制流、字符串、原子、x87/MMX、SSE/SSE2/SSSE3/SSE4 数据操作、VEX 128 位形式、已映射 lane-wise 256 位 YMM 操作、movemask/VPTEST 合并、widening、标量与 128 位广播、VPERM2F/I128、VINSERTF/I128、VEXTRACTF/I128、VPERMQ/VPERMPD、VPERMD/VPERMPS、变量 VPERMILPS/VPERMILPD、VBLENDPS/VBLENDPD、VPBLENDD、VPSLLVD/VPSLLVQ、VPSRLVD/VPSRLVQ、VPSRAVD、CVTSS2SD/CVTSD2SS、CVTDQ2PS/CVTPS2PD/CVTDQ2PD/CVTPD2PS/CVTPD2DQ/CVTTPD2DQ、MOVDDUP/MOVSHDUP/MOVSLDUP、MOVNTPS/MOVNTPD/MOVNTDQ/MOVNTDQA、VMASKMOVPS/VMASKMOVPD、VPMASKMOVD/VPMASKMOVQ、VTESTPS/VTESTPD、VZEROUPPER/VZEROALL、FXSAVE/FXRSTOR、XSAVE（x87|SSE|YMM）和 syscall 边界。操作数范围见[部分寄存器与整数](codegen.md#x64-部分寄存器与整数)及[SIMD数据路径](codegen.md#x64-simd-数据路径)。CALL/RET 使用真实 guest 栈；Jcc 可以读取任意入口或控制流合流的 RFLAGS，见[控制流与标志](codegen.md#x64-控制流与标志)。完整 AVX/AVX2、更多 XSAVE 扩展、自修改代码检测和完整 Linux Hosted ABI 尚未实现；官方测试结果只对应[验收结果](../results/acceptance.md#新-shim-的-hosted-验证)列出的输入，不能推广为普通程序全集。[原子访存](codegen.md#x64-原子访存)的跨 16 字节慢路径排空同进程执行会话；外部进程与未登记原生访问者的并发语义仍未解决。

原版Box64作为普通A64输入运行的官方测试只证明A64覆盖，不能记为新shim直接执行x64的结果。

现行 a64shim 产品的 Box64 路径见 [Box64](../x64/box64.md)。

## x64rt 与 ISA 切换

`shim/x64rt` 是独立的 A64 Linux guest 组件，负责 x64 ELF 元数据、用户态栈和 Linux/x64 ABI；shim 仍负责全部指令翻译、执行现场和缓存。两者不是两个 DBT，也不经过 Binder 或 Sentry RPC 切换 ISA。最终 guest 入口名为 `/sys/kernel/x64rt/rosetta`，但当前产品资源里的该文件仍是 Box64，独立 x64rt 只在验证 rootfs 中使用，尚未替换产品入口。

当前 `ENTER/RESUME` gate 是**暂定的可替换方案**，不是最终冻结的 ISA 契约：A64 的保留 `HLT` 编码产生内部冷出口，Hosted 在映射许可下读取并写回显式控制块，再切换 Frame 和取码 ISA。控制块保存两套架构现场及活动状态，并按 A64 TID 注册到各执行任务的独立槽位；fork/vfork 子任务和 pthread 不共享待恢复现场。A64 活跃时仍使用原来的 Sentry Context，x64 现场保存在控制块中，因此不会把 x64 状态绑定到宿主 TID。A64 dispatcher 只在首次进入时保存栈顶，后续 HLT 返回不再嵌套已废弃的调用帧。Sentry 永远只接收 A64 Context。具体交接见 [Hosted 执行](hosted.md#x64rt-与-isa-切换)。

ET_EXEC 与 ET_DYN 的文件映射、load bias、bss、初始栈/auxv 已有真实 Hosted 验证。x64rt 自己完成 `RELATIVE`、`GLOB_DAT`、`JUMP_SLOT`、`64` 与 `PC32` 动态重定位，未定义强符号无法解析时明确报错；带 `PT_INTERP` 的输入也不加载 x64 解释器，主程序直接从自身入口启动，`AT_BASE=0`。`AT_EXECFN` 与原始 argv 分离，`execve` 与 `execveat` 通过当前 x64rt 重新执行目标，由 Sentry 完成旧地址空间销毁和 CLOEXEC，不使用旧 Box64 回退。`execveat` 的 `AT_EMPTY_PATH` 与 `AT_SYMLINK_NOFOLLOW` 以独立打开的 FD 传入新实例，保持目标文件身份并支持 `/dev/fd` 形式的 `AT_EXECFN`；未知 flags 返回 EINVAL，空路径未指定 `AT_EMPTY_PATH` 时返回 ENOENT。

x64 与 A64 原生运行库必须各自拥有 program break，不能共用 Sentry 为 `/rosetta` 建立的原生 `brk`。x64 的初始 break 取主程序最后一个 `PT_LOAD` 的页尾；扩展使用 `MAP_FIXED_NOREPLACE` 匿名读写页，遇到已有映射时返回当前 break，收缩按页解除映射。状态由 x64rt 地址空间内的互斥对象持有，因此线程与 `CLONE_VM` 共享、普通 fork 随地址空间复制、exec 重新初始化；A64 musl/C 运行库的内部分配不会改写 x64 程序的堆映射。

没有 A64 Linux 库 wrapping：未解析的强符号在装载时报错，弱符号解析为 0，不能宣称已对齐 Box64 的原生库调用机制。

需要自定义子栈或虚拟 TLS/信号处置的非共享 `clone/clone3` 使用独立 A64 运行时栈和子入口，A64 Rust 不直接在 x64 子栈上执行；x64 子栈、FS 与 disposition 只写入 guest 控制状态。原生 `clone3` 参数由子启动块持有到 syscall 完成，非 `CLONE_VM` 父进程立即回收自己的启动块与 A64 栈副本，共享地址空间的实例仍按等待路径回收。

syscall 转换覆盖启动、映射、FD/管道/ioctl/sendfile、路径 namespace、权限与文件时间、基本元数据、身份、时钟、TLS、信号、fork/clone/clone3/vfork、execve/execveat 与 wait4 等当前所需子集，不是完整 Linux ABI。`F_GETFL/F_SETFL` 双向转换 x64/A64 文件状态标志，包括内核 ABI 的 `O_LARGEFILE`；FD 的 CLOEXEC 仍由 `F_GETFD/F_SETFD` 处理。pthread 使用独立 A64 原生线程和 x64 控制块；`CHILD_CLEARTID` 清零与 futex 唤醒支持 join。vfork 子任务使用独立 A64 栈，运行时栈在对应 `wait4` 成功后回收。更多 syscall、A64 动态库 wrapping 和完整生命周期仍未完成，当前不能宣称完整官方测试通过。

## 信号与进程状态

| 机制 | 当前契约 |
|---|---|
| 故障与信号分离 | Sentry 先处理原始 x64 故障；可重试的合法映射只恢复执行，只有实际进入原生 signal gate 的事件才构造 x64 handler 帧。内部 `SIGCHLD/si_code=0` 中断不作为 guest 信号交付。真正 syscall 分派期间先暂存异步信号，取得并写回真实返回值后再交付，避免 `rt_sigreturn` 把 syscall 编号留在 RAX；A64 故障门不使用该延迟标志 |
| disposition | 进程共享 64 项 action，线程间不复制。musl 保留的 32–34 号和信号掩码使用真实 A64 kernel ABI，避免 libc 包装拒绝或过滤。exec 启动只从原生状态恢复 `SIG_IGN`，捕获项保持默认，符合捕获重置、忽略保留的内核语义 |
| 信号帧 | 按 x86_64 rt 布局保存 restorer、304 字节 ucontext、128 字节 siginfo 和独立非压缩 XSAVE 映像；包含 GPR/RFLAGS、TRAPNO/ERR/CR2、XMM/x87、YMM 高半部与交付前 mask。支持嵌套 handler 和 `rt_sigreturn` |
| 备用栈 | 每线程 `sigaltstack`、`SA_ONSTACK`、`SS_ONSTACK` 与 sigreturn 恢复；`MINSIGSTKSZ=2048` |
| 等待与非法帧 | `rt_sigpending` 与 `rt_sigsuspend` 已有验证；非法 `rt_sigreturn` 恢复默认 SIGSEGV disposition、解除阻塞并强制当前任务终止 |
| 未完成 | 更多等待/排队信号、全部标志与异步生命周期尚未覆盖 |

## 能力边界

| 范围 | 状态 |
|---|---|
| A64 数据处理、SIMD 原编码 | 支持保留寄存器与 SP 的重命名；认证密钥、MTE tag 等不借用宿主状态。不是完整 A64 覆盖 |
| A64 访存 | 整数单寄存器、成对、SIMD 单/成对与 structure/lane（LD1–LD4/ST1–ST4、LDnR）、literal、预取、独占、有序、LSE 原子。LDNP/STNP、STGP、SVE/SME、LDTR/STTR、CASP 未实现，明确报错 |
| A64 控制流 | 区域、调用区域、跨产物原生分派。跨冷边界的独占进展未解决 |
| A64 系统指令 | 显式白名单，见[系统指令](codegen.md#系统指令) |
| x64 前端 | 整数、控制流、字符串、原子、x87/MMX、SSE/SSE2/SSSE3/SSE4、VEX 128 位、已映射 lane-wise 256 位 YMM、movemask/VPTEST 合并、widening、标量与 128 位广播、F/I 128 位跨 lane 排列/插入/提取、64 位立即数与 32 位动态跨 lane 排列、变量半部内排列、立即数 blend、逐 lane 变量移位、标量与打包精度转换、重复装载、MOVNT 对齐读写、掩码读写、VZERO、FXSAVE/FXRSTOR 与 XSAVE（x87|SSE|YMM）；完整 AVX/AVX2、更多 XSAVE 扩展、自修改代码检测和完整 Linux Hosted ABI 未实现 |
| 代码缓存 | 进程内追加发布，满额整体回收后按需重编译（[Arena](hosted.md#取码与产物复用)），没有按热度的局部淘汰。持久层按编译器指纹、Target、入口 PC、完整 Source 与 deferred 记录保存 Artifact；Executor 后台异步载入本组，执行线程只查有界内存索引。当前可重定位无普通绝对数据地址依赖的 Artifact，控制出口与 CALL 目标、LR、本地 RET 续点、ADR/ADRP 和指令相对数据的 MOVZ/MOVK 序列随基址修补；普通绝对内存地址仍要求精确 PC，多块 bundle 尚未实现 |
| 线程与进程 | Hosted Create/Start/停止、fork、clone/clone3、pthread、vfork、execve 已有验证；线程迁移、全部 clone 选项、信号/生命周期完整语义与非局部跳转未验收 |
| 产品 | APK/Worker 未切换，仍使用 a64shim；产品 x64 入口仍是原版 Box64；完整 gVisor baseline 与产品普通软件均未在 shim 上验收 |

## 依赖

| 依赖 | 职责与状态 |
|---|---|
| `mimalloc` | 全局分配器，宿主与 Android 统一 |
| `log`、`android_logger` | 执行线程冷路径初始化 Android 日志后端 |
| `zbus`、`async-io`、`futures-lite` | 执行端控制服务（认证、首报、映射 FD 交付、取消）；Hosted 已接入，APK 内未验收 |
| `uniffi`、`prost` | 导出 Executor 对象；引导与回执消息只来自 `proto/`。Worker 侧 Kotlin 绑定尚未接入 |
| `libc`、`rustix`、`ndk`、`ndk-sys`、`linux-raw-sys`、`zerocopy` | 原生 API 与布局 |
| `dynasm`、`yaxpeax-arm`、`yaxpeax-x86` | 机器码汇编与两种 ISA 的解码 |
| `serde`、`postcard`、`xxhash-rust`、`rusqlite` | Artifact 持久缓存的序列化、内容校验、身份与 SQLite；路径由 Kotlin 提供的 dataDir 派生 |

测试与诊断工具见 [shim/tools](../../shim/tools/README.md)。

`shim/x64rt` 的 ELF 头与程序头解析使用 `goblin` 0.8.2，不维护手写的二进制字段读取器；运行时只负责映射、权限、初始执行状态和 ABI 语义。
