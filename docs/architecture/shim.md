# shim：A64/x64 → A64 执行端

`shim/` 是用 Rust 独立实现的新一代执行端：分别解码 A64 与 x64，经同一个 A64 后端生成满足地址窗口、虚拟 TLS 和 syscall 虚拟化契约的最终机器码，并在 executor 原生线程上执行。Box64、QEMU、DynamoRIO、Frida 只作机制研究与性能对照，不进入运行时；旧 `a64shim` 只读参考。

当前状态：A64 已能经真实 Sentry 运行普通程序（BusyBox shell、sha256sum），计算密集代码在 A78 上约为原生的 1.00–1.08 倍，见[性能说明](../development/performance.md#新-shim-的分层成本)。x64 只有整数子集；APK 仍使用旧 `a64shim`，产品切换的缺口见[能力边界](#能力边界)。Hosted 接入（引导、Context 调度、syscall 服务、取码与代码复用）见 [shim-hosted.md](shim-hosted.md)。

```mermaid
flowchart LR
    A[A64 原始字节] --> AF[A64 前端]
    X[x64 原始字节] --> XF[x64 前端]
    AF --> B[Block：可达区域与已译码指令]
    XF --> B
    B --> C[A64 后端 Compiler]
    C --> P[不可变 Artifact]
    P --> E[Executable：Arena 中的执行视图]
    E --> T[ExecutionThread 执行]
    T -->|跨产物| D[固定原生分派器]
    D -->|命中| E
    T --> R[边界 / 同步故障 / 控制通知]
```

## 模块

| 模块 | 职责 |
|---|---|
| `source` | 唯一的原始来源：ISA 与按地址排序的真实字节段。逐段字节相等才算同源。 |
| `target` | 编译条件：guest 承诺的 A64 特性与原生代码要求的特性（DIT、LSE），显式构造，不探测编译主机。 |
| `frontend` | A64 轻路径保留可直接执行的原编码，只把需要虚拟化的效果（访存、TLS、控制流、系统指令）变成共享操作；x64 用 yaxpeax-x86 直接产生共享操作。`Block` 沿本次来源收集可达区域。 |
| `ir` | 共享操作：逻辑寄存器、有效地址、TLS、访存次序、运算与标志、控制转移。A64 不强迫展开成 SSA。 |
| `backend` | `Compiler::compile(source, target)` 生成进程地址无关的机器码、逐原生 PC 的恢复记录与相对衔接偏移，产出 `Artifact`。 |
| `recovery` | 纯 Rust 的位置解释：从原生信号现场与入口 Frame 重建 guest 架构状态，不读宿主内存、不分配。 |
| `state` | guest `Frame`（GPR、SP、PC、PSTATE、Q、FPCR/FPSR、TLS）与一次原生调用的 `NativeControl`。 |
| `runtime` | 唯一允许 `unsafe` 的层：Arena、执行线程登记、信号、原生分派、地址空间、systrap 协议视图、Hosted Executor。 |
| `bootstrap`、`abi` | 由 `proto/` 生成的引导消息；由 Go systrap 声明生成的共享布局常量（`shim/tools/abi`）。 |

## 生成码的寄存器契约

| 寄存器 | 内容 |
|---|---|
| x0–x15、x19–x26、x29、x30 | 同号 guest GPR，常驻硬件。 |
| x16、x17 | 后端临时寄存器；guest x16/x17 的值在 Frame。 |
| x18 | Android 平台寄存器（ShadowCallStack），保持宿主值；guest x18 在 Frame。 |
| x27 | 地址窗口基址 B：guest 地址 G 的宿主地址为 B + G。B 按 32 字节对齐。 |
| x28 | 当前 Frame。 |
| SP | A64：B + guest SP，整个原生调用期间有效；x64：宿主栈。 |
| Q0–Q31、NZCV、FPCR/FPSR | guest 值常驻硬件。 |

guest 的 x16/x17/x18/x27/x28 称为保留寄存器：用到时从 Frame 装入或借用一个本指令不触及的普通寄存器，结束前恢复。A64 SP 驻留硬件 SP 的结果是：以 SP 为基址的访存保留原编码、原生写回和硬件 SP 对齐检查（Linux 设置 SCTLR_EL1.SA0，错位访问产生真实 SIGBUS/BUS_ADRALN，故障地址减去 B 即 guest SP）；`ADD/SUB SP, SP, #imm` 原样执行；SP 作为普通数值读写时才各加一条 `SUB Xd, SP, X27` 或 `ADD SP, Xn, X27`。

硬件 SP 指向 guest 栈，因此：

- 执行线程登记独立的信号栈（至少 128KiB，两端保护页），进程级的六个托管信号（SEGV、BUS、ILL、FPE、TRAP、CHLD）总是带 `SA_ONSTACK` 安装。其他线程若有 sigaltstack（Bionic 线程默认有），这六个信号的处理也在其上运行。
- 分派器与入退场代码不使用 SP 下方的内存：分派器暂存到 `NativeControl.scratch`，生成码经 `Frame.control` 找到本次调用的控制块。
- 受控执行线程在出生时屏蔽未托管的异步信号。

## 访存

| 形态 | 生成代码 |
|---|---|
| 普通 GPR 基址 + 立即数/寄存器偏移 | `ADD X16, X27, Xn` 后保留原寻址编码，共两条。 |
| 前/后索引写回（普通 GPR 基址） | 先 `ADD/SUB Xn, Xn, #imm` 推进基址，再经 X16 中的原映射地址访存：下一次地址只依赖一条 ADD。访存完成前的故障或通知从 X16 恢复原基址。 |
| SP 基址 | 原编码直接以硬件 SP 为基址，写回即提交。 |
| LDP/STP、LDPSW、SIMD 单/成对 | 保留一条原生指令及其部分写入、原子性条件。 |
| LSE CAS、SWP、LDADD 等九族 | 地址映射加一条原生原子指令；要求宿主 LSE，无软件展开。 |
| LDXR/STXR、LDAR/STLR | 原生指令；含独占 load 的区域整体留在一个 Artifact，见下文。 |
| x64 访存 | 当前用保守 DMB 排序，尚无屏障分析。 |

DBT 不做逐访存检查（对标 Box64）；窗口两端的保护页只用于把越界访问报告为 SIGSEGV。

## 控制流与代码区域

**区域。** A64 入口沿本次取得的来源收集直接跳转、条件分支与调用可达的指令，组成一个 Artifact；区域内部边直接是原生分支，循环不回 Rust。`BL` 的目标已在区域内时，调用写入完整 LR 后直接跳转，对应的返回点并入区域；区域内的 `RET` 先完整比较 64 位目标与已知返回点（多个返回点共用一棵按 PC 位划分的比较树），不中则沿原 Return 出口离开。没有私有返回栈，guest 改写 LR 或栈上返回地址时按真实值执行。区域跨度上限 16KiB，SVC、IC、ISB 和未实现指令结束执行路径。

**跨产物。** 区外的 Jump、Call、Return 和顺序接续经固定分派器（`runtime/asm/dispatch.S`）衔接另一份已准入的 Artifact，不回 Rust：

1. 以 PC 查 1024 槽直接映射索引（`NativeCache`），比较完整 guest PC。
2. 查本线程会话戳；未盖戳时完整比较目标的全部来源段，并在机器码发布进度变化时执行本核 ISB，然后盖戳。
3. 发布新的恢复 owner，跳到目标的衔接前缀；前缀检查待处理的控制通知，有则保存目标 PC 后完整离场。

命中路径只用 x0、x1、x16、x17，不保存 Q 寄存器或 NZCV。独占区域、带待补缺边的产物和 x64 产物仍冷退出到 Rust。

**独占访问。** 含 LDXR 的区域按整区寄存器使用分析，把保留寄存器与实际用到的 TLS 放进区域内不用的普通 GPR 或 Q lane，使 LDXR 与 STXR 之间不访问 Frame、不回 Rust，成功与否由真实硬件监视器决定。跨 BR/BL/RET 等冷边界保持监视器进展、LDXP/STXP 尚未实现。

## 源码一致性

翻译结果在一个**执行会话**内只核对一次来源。会话是一次从 Rust 进入原生代码到返回 Rust 的区间；Rust 入场核对入口产物的来源，分派器对会话内首次命中的目标核对来源，之后同会话命中只核对会话戳。

| 事件 | 处理 |
|---|---|
| guest `IC IVAU`（同 AS 任意线程） | 返回 Rust，按 backing 身份与偏移查找受影响产物；字节确实变了才暂停全部执行线程、清索引并撤销产物。 |
| guest `ISB` | 返回 Rust，结束会话；后续目标重新核对。DIC=1 的宿主上省略 IC 的正确程序因此也能看到新代码。 |
| mmap/mprotect/munmap | Sentry 的映射编辑先暂停并排空所有执行线程，编辑后清空索引，下次准入重新核对权限与字节。 |
| syscall、故障、控制通知、Context 再激活 | 都先返回 Rust，结束会话。两次激活之间的外部写入或文件截断在下一次使用时被看到。 |
| 会话内没有同步事件的写入 | 不保证看到，直到上述任一事件。这与 A64 的要求一致：执行侧没有上下文同步时架构不保证取到新指令。 |

这一契约对 A64 足够；x64 程序不执行 IC，自修改代码还需要写保护与脏页跟踪，尚未实现。跨 Executor（另一进程共享映射）的写入同样只在下一次会话可见。每次发布机器码先对 Arena 写别名做 DC CVAU、对执行别名做 IC IVAU；消费线程的 ISB 由入场与会话戳保证。

## 精确异常与恢复

每个原生 PC 区间指向一份恢复记录：逻辑 PC 与只记录偏离入口契约的寄存器位置（借用寄存器、临时结果、未提交的写回）。恢复器从信号现场与入口 Frame 重建完整架构状态，规则包括：

- 访存成功后立即进入下一条 guest PC 的恢复阶段，不为补齐结果重读 guest 内存；同步 Data Abort 恢复基址与索引别名，其余 load 目的按架构为 UNKNOWN。
- 纯整数操作的前导指令中被打断时，从未覆盖的输入完成该操作；不适用于访存、原子或可故障操作。
- A64 未覆盖的 SP 恒为硬件 SP 减 B。
- 真实故障保留内核的完整 siginfo 与 ESR，只把故障地址换算成 guest 地址；软件构造的异常（未实现特性的 SIGILL 等）不伪造 ESR 或原生 PC。

执行线程首次登记时安装进程级处置：只处理落在本线程当前 Artifact 内的同步故障和控制通知，其余信号（含 `kill`、排队信号）原样转交原处置链。线程身份由常驻 pthread key 查找，信号处理不分配、不取锁。

## 原生控制

Sentry 的控制 pipe 由执行线程以 `F_OWNER_TID`/`SIGCHLD` 自行绑定；Hosted 另建内部 socketpair（`Wake`）用于暂停与停止通知。通知只置 sticky pending：入口门、目标衔接前缀和逐 PC 恢复负责在精确点离场，返回 Rust 后再确认通知、检查 RunControl 与 TC.Interrupt。执行线程安装一次轻量 seccomp 过滤（拒绝 execve、clone、ptrace 等，限制 tgkill/process_vm_readv 只能指向本进程），成功后才发布 TID。

## Target 与 CPU 特性

`A64Features` 显式记录 DIT 与 LSE。guest 获得某特性而原生目标不满足时构造失败；发布时用 `getauxval(AT_HWCAP)` 核对实际宿主，不满足返回 Unsupported，不消耗代码区。未向 guest 提供的特性指令交付精确的 SIGILL。CTR_EL0/DCZID_EL0 原样暴露宿主值。

## 依赖

| 依赖 | 职责与状态 |
|---|---|
| `mimalloc` | 全局分配器，宿主与 Android 统一。 |
| `log`、`android_logger` | 执行线程冷路径初始化 Android 日志后端。 |
| `zbus`、`async-io`、`futures-lite` | 执行端控制服务（认证、首报、映射 FD 交付、取消），Hosted 已接入，APK 内未验收。 |
| `uniffi`、`prost` | 导出 Executor 对象；引导与回执消息只来自 `proto/`。Worker 侧绑定尚未接入。 |
| `libc`、`rustix`、`ndk`、`ndk-sys`、`linux-raw-sys`、`zerocopy` | 原生 API 与布局。 |
| `dynasm`、`yaxpeax-arm`、`yaxpeax-x86` | 机器码汇编与两种 ISA 的解码。 |
| `serde`、`postcard`、`xxhash-rust`、`rusqlite` | 持久缓存的序列化、身份与 SQLite；缓存服务尚未实现。 |

## 能力边界

| 范围 | 状态 |
|---|---|
| A64 数据处理、SIMD 原编码 | 支持保留寄存器与 SP 的重命名；认证密钥、MTE tag 等不借用宿主状态。非完整 A64 覆盖。 |
| A64 访存 | 整数单寄存器、成对、SIMD 单/成对、literal、预取、独占、有序、LSE 原子。LDNP/STNP、STGP、structure/lane、SVE/SME、LDTR/STTR、CASP 未实现，明确报错。 |
| A64 控制流 | 区域、调用区域、跨产物原生分派。跨冷边界的独占进展未解决。 |
| A64 系统指令 | DC/IC/DMB/DSB/ISB、CNTFRQ/CNTVCT、BRK、DIT 的三种访问。其他系统寄存器不放开。 |
| x64 | MOV、LEA、部分整数运算、Jcc、syscall 边界；没有 CALL/RET、完整标志、SIMD/x87、原子、自修改代码检测，没有普通 Linux 程序能力。 |
| 代码缓存 | 每个 Hosted 实例 64MiB Arena 追加发布；满额时暂停全部执行线程整体回收后按需重新编译（与 QEMU 的 tb_flush 相同），没有按热度的局部淘汰。持久 SQLite/AOT 缓存未实现。 |
| 线程与进程 | Hosted 的 Create/Start/停止已实现；fork/clone/vfork/exec 的完整生命周期、线程迁移与非局部跳转未验收。 |
| 产品 | APK/Worker 未切换，UniFFI 绑定未交付；完整 gVisor baseline、原版 Box64 官方测试与产品普通软件均未完成。 |

完整替换须满足[性能归因与验收要求](../development/performance.md#优化分析的必需证据)。在此之前不删除旧 `a64shim`。

## 开发与验证

| 命令 | 内容 |
|---|---|
| `./gradlew :shim:check --warning-mode fail` | 宿主纯翻译测试与 ABI 一致性；根 `qualityCheck` 另含 Android Clippy。 |
| `bash shim/tools/device-tests.sh SERIAL REPORT [MASK]` | 交叉编译库测试并在真机执行，取回发射物逐条反汇编。 |
| `bash shim/tools/hosted-tests.sh SERIAL REPORT ROOTFS [MASK] -- PROG ARGS` | 原 Go Sentry/Gofer 与新 Executor 运行调用方提供的普通 rootfs 程序，见 [hosted-tests](../../shim/tools/hosted-tests/README.md)。 |
| `bash shim/tools/queue-tests.sh`、`syscall-tests.sh`、`control-tests.sh` | 与未修改的 Go contextQueue、syscall 线程、控制驱动真实互通。 |
| `python3 shim/tools/abi/generate.py [--check]` | 从 Go systrap 声明重新生成共享布局。 |

库测试中显式忽略的诊断项需单独执行：`runtime::tests::interrupt::every_reachable_runtime_transition_pc_preserves_supported_state`（入退场每个 PC 的真实 pipe 通知）、`runtime::tests::native::control::every_reachable_native_dispatch_and_target_prefix_pc_handles_a_real_pipe_notice`（分派器与衔接前缀每个 PC）、`runtime::tests::dit`（须在 HWCAP 提供 DIT 的设备）、`runtime::tests::hosted::algorithms::actual_engine_algorithm_probe`（DBT 层算法测量，见 [a64bench](../../tests/bench/a64bench/README.md)）。默认测试中的逐词 BRK 恢复把不可达注入点单独计数，不算通过。真机测试不安装 APK，也不能在容器或 baseline 运行时进行。
