# shim：执行端

[文档目录](../README.md) · [代码生成](codegen.md) · [Hosted 执行](hosted.md) · [分层成本](../results/shim.md)

`shim/` 是用 Rust 独立实现的执行端：解码 guest 指令，经同一个 A64 后端生成满足地址窗口、虚拟 TLS 和 syscall 虚拟化契约的机器码，在 executor 的原生线程上执行，并按上游 systrap 协议把 syscall、故障和中断交回 Sentry。它是产品唯一的执行端，见[总体架构](../architecture/overview.md#执行端)。

| 问题 | 去哪里看 |
|---|---|
| 能运行什么、验收到什么程度 | 原版 arm64 Linux 程序，以及经 xta64 运行的 x86_64 程序；结果见[验收结果](../results/acceptance.md)，不支持的指令与机制见下文[能力边界](#能力边界) |
| 多快 | [分层成本](../results/shim.md)：普通程序、系统调用与端到端，分别与原生和原版 Box64 对照 |
| x86_64 怎样执行 | x64 前端直接译码并生成 A64；xta64 由 Box64 兼容层加 shim gate 构成，见下文 |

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
    T -->|跨产物| D[出口内联查跳转表]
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
| `runtime` | 唯一允许 `unsafe` 的层：Arena、执行线程登记、信号、跳转表、地址空间、systrap 协议视图、Hosted Executor；`runtime::abi` 是从 Go systrap 声明生成的共享布局常量（`shim/tools/abi`） |

## x86_64 前端

```mermaid
flowchart LR
    X["x86_64 原始字节"] --> F["yaxpeax-x86 译码"]
    F --> I["共享 IR：寄存器、标志、访存与控制流"]
    I --> B["A64 后端"]
    B --> S["shim 执行与精确恢复"]
    S --> R["Frame 与执行边界：Stop"]
```

x64 前端与 A64 前端共用后端和运行时，但不调用 Box64。当前覆盖整数、控制流、字符串、原子、x87/MMX、SSE/SSE2/SSSE3/SSE4 数据操作、VEX 128 位形式、已映射 lane-wise 256 位 YMM 操作、movemask/VPTEST 合并、widening、标量与 128 位广播、VPERM2F/I128、VINSERTF/I128、VEXTRACTF/I128、VPERMQ/VPERMPD、VPERMD/VPERMPS、变量 VPERMILPS/VPERMILPD、VBLENDPS/VBLENDPD、VPBLENDD、VPSLLVD/VPSLLVQ、VPSRLVD/VPSRLVQ、VPSRAVD、CVTSS2SD/CVTSD2SS、CVTDQ2PS/CVTPS2PD/CVTDQ2PD/CVTPD2PS/CVTPD2DQ/CVTTPD2DQ、MOVDDUP/MOVSHDUP/MOVSLDUP、MOVNTPS/MOVNTPD/MOVNTDQ/MOVNTDQA、VMASKMOVPS/VMASKMOVPD、VPMASKMOVD/VPMASKMOVQ、VTESTPS/VTESTPD、VZEROUPPER/VZEROALL、FXSAVE/FXRSTOR、XSAVE（x87|SSE|YMM）和 syscall 边界。操作数范围见[部分寄存器与整数](x64.md#x64-部分寄存器与整数)及[SIMD数据路径](x64.md#x64-simd-数据路径)。CALL/RET 使用真实 guest 栈；Jcc 可以读取任意入口或控制流合流的 RFLAGS，见[控制流与标志](x64.md#x64-控制流与标志)。完整 AVX/AVX2、更多 XSAVE 扩展和完整 Linux Hosted ABI 尚未实现；自修改代码由写保护发现，见[x64 自修改代码](hosted.md#x64-自修改代码)；官方测试结果只对应[验收结果](../results/acceptance.md#box64-官方测试)列出的输入，不能推广为普通程序全集。[原子访存](x64.md#x64-原子访存)的跨 16 字节慢路径排空同进程执行会话；外部进程与未登记原生访问者的并发语义仍未解决。

原版Box64作为普通A64输入运行的官方测试只证明A64覆盖，不能记为新shim直接执行x64的结果。

xta64 的资源与 Box64 版本见 [Box64](../x64/box64.md)。

## xta64 与 ISA 切换

`shim/xta64` 是 A64 Linux guest 兼容层，不是第二个 DBT。构建时保留 Box64 的 `mainobj`：ELF 装载器、动态符号解析、A64 库 wrapping、x64 syscall ABI、回调、信号和线程；只把 Box64 的执行入口 `Run` 替换为本项目的 gate。Box64 的解释器和 dynarec 不进入 `loader`，原版 Box64 子模块保持只读并继续用于完整对照。

`loader` 是动态链接 A64 glibc 的普通 A64 程序，`PT_INTERP` 和 `DT_RPATH` 指向 `/sys/kernel/xta64/lib/`。Box64  wrapped 的 A64 glibc 等库由 shim 的 A64 前端执行；应用自带且未 wrap 的 x64 库由 Box64 装载器装载并经 shim 的 x64 前端执行。不使用 x64 `ld-linux` 或 x64 glibc。

| 阶段 | 当前机制 |
|---|---|
| 进入 | xta64 以 `x0 = x64emu_t*` 执行唯一的 `HLT #0x724`；shim 读取 bindgen 生成的 `x64emu_t` 布局，装入 x64 Frame，保存当前 A64 gate 恢复点。切换在同一原生调用内完成，见 [xta64](xta64.md#原生调用内的切换) |
| x64 事件 | SYSCALL、INT3、INT n、软件异常和未实现指令作为 `Xta64Event` 返回；C gate 调用 Box64 的 `EmuX64Syscall`、`EmuInt3`、`EmitSignal` 等既有入口 |
| bridge 与回调 | INT3 的 RIP 遵循 Box64 `CC 'S' 'C'` bridge 约定。Box64 ARM64 判为简单的 wrapper 由 shim 直接调用 A64 目标（对应 `call_n`），其余经 gate 由 A64 wrapper 执行；嵌套回调再次经过同一 gate，不写专用符号 wrapper，见 [bridge 直接调用](xta64.md#bridge-直接调用) |
| 返回 | shim 把精确 x64 状态写回 `x64emu_t`，恢复原 A64 PC/SP/TLS/PSTATE，以 `x0/x1` 返回事件；当前 Context 在软件事件后继续持有，避免伪造 Sentry 事件 |
| 原生故障 | 真实取指/访存故障先交 Sentry；重试或原生信号完成后返回 gate，Box64 的原生信号处理器继续使用 `x64emu_t` |

`x64emu_t` 是兼容层唯一的 x64 状态容器。Rust/C 两侧布局由 bindgen 从 Box64 的实际编译命令生成，gate 常量与事件由 cbindgen 从 `shim/abi/xta64.rs` 生成；没有手写 FFI 镜像结构。转换只读写架构状态，Box64 的 context、线程和信号字段不被 shim 复制或另建所有者。

官方测试、baseline 与性能的当前结果见[验收结果](../results/acceptance.md)与[分层成本](../results/shim.md)。

## 能力边界

| 范围 | 状态 |
|---|---|
| A64 数据处理、SIMD 原编码 | 支持保留寄存器与 SP 的重命名；认证密钥、MTE tag 等不借用宿主状态。不是完整 A64 覆盖 |
| A64 访存 | 整数单寄存器、成对、SIMD 单/成对与 structure/lane（LD1–LD4/ST1–ST4、LDnR）、literal、预取、独占、有序、LSE 原子。LDNP/STNP、STGP、SVE/SME、LDTR/STTR、CASP 未实现，明确报错 |
| A64 控制流 | 区域、调用区域、跨产物跳转表衔接。跨冷边界的独占进展未解决 |
| A64 系统指令 | 显式白名单，见[系统指令](codegen.md#系统指令) |
| x64 前端 | 整数、控制流、字符串、原子、x87/MMX、SSE/SSE2/SSSE3/SSE4、VEX 128 位、已映射 lane-wise 256 位 YMM、movemask/VPTEST 合并、widening、标量与 128 位广播、F/I 128 位跨 lane 排列/插入/提取、64 位立即数与 32 位动态跨 lane 排列、变量半部内排列、立即数 blend、逐 lane 变量移位、标量与打包精度转换、重复装载、MOVNT 对齐读写、掩码读写、VZERO、FXSAVE/FXRSTOR 与 XSAVE（x87|SSE|YMM）；自修改代码由写保护发现。完整 AVX/AVX2、更多 XSAVE 扩展未实现 |
| 代码缓存 | 进程内追加发布，满额整体回收后按需重编译（[Arena](hosted.md#取码与产物复用)），没有按热度的局部淘汰。持久层按编译器指纹、Target、入口 PC、完整 Source 与 deferred 记录保存 Artifact；Executor 后台异步载入本组，执行线程只查有界内存索引。当前可重定位无普通绝对数据地址依赖的 Artifact，控制出口与 CALL 目标、LR、本地 RET 续点、ADR/ADRP 和指令相对数据的 MOVZ/MOVK 序列随基址修补；普通绝对内存地址仍要求精确 PC，多块 bundle 尚未实现 |
| 线程与进程 | Hosted Create/Start/停止、fork、clone/clone3、pthread、vfork、execve 已有验证；线程迁移、全部 clone 选项、信号/生命周期完整语义与非局部跳转未验收 |
| 产品 | workers 使用 shim；验收结果见[验收结果](../results/acceptance.md)，产品层成本见[分层成本](../results/shim.md#完整产品中的-dbt-核) |

## 依赖

| 依赖 | 职责与状态 |
|---|---|
| `mimalloc` | 全局分配器，宿主与 Android 统一 |
| `log`、`android_logger` | 执行线程冷路径初始化 Android 日志后端 |
| `zbus`、`async-io`、`futures-lite` | 执行端控制服务（认证、首报、映射 FD 交付、取消），见 [ExecutorControl](../ipc/executor-control.md) |
| `uniffi`、`prost` | 向 Worker 的 Kotlin 导出 Executor 对象；引导与回执消息只来自 `proto/` |
| `libc`、`rustix`、`ndk`、`ndk-sys`、`linux-raw-sys`、`zerocopy` | 原生 API 与布局 |
| `dynasm`、`yaxpeax-arm`、`yaxpeax-x86` | 机器码汇编与两种 ISA 的解码 |
| `serde`、`postcard`、`xxhash-rust`、`rusqlite` | Artifact 持久缓存的序列化、内容校验、身份与 SQLite；路径由 Kotlin 提供的 dataDir 派生 |
| `foldhash` | 编译期恢复布局去重的散列；rusqlite 的 hashbrown 已依赖同一版本 |

测试与诊断工具见 [shim/tools](../../shim/tools/README.md)。

xta64 的 ELF 解析、动态重定位、A64 库 wrapping 与 Linux ABI 由 Box64 的成熟实现提供；`src/gate.c` 只负责把这些事件交给 shim，不维护第二套装载器或符号表。
