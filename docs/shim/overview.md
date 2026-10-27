# shim：新一代执行端

[文档目录](../README.md) · [代码生成](codegen.md) · [Hosted 执行](hosted.md) · [分层成本](../results/shim.md)

`shim/` 是用 Rust 独立实现的执行端：解码 guest 指令，经同一个 A64 后端生成满足地址窗口、虚拟 TLS 和 syscall 虚拟化契约的机器码，在 executor 的原生线程上执行，并按上游 systrap 协议把 syscall、故障和中断交回 Sentry。它将替换旧执行端 a64shim，切换状态只在[总体架构](../architecture/overview.md#执行端)维护。

| 问题 | 现状 |
|---|---|
| 能运行什么 | 原始 A64 程序经Go Sentry/appfs 运行：BusyBox shell、文件操作、子程序 exec、16 MiB sha256sum。验证在独立 Android 原生进程中完成（[hosted-tests](../../shim/tools/hosted-tests/README.md)），尚未进入 APK |
| 多快 | [分层成本](../results/shim.md)记录 A64 独立执行器的测量，结论只对应其中注明的源码与构建；x64 普通程序性能尚未测量 |
| x86_64 | 由 shim 自带的 x64 前端直接译码并生成 A64，不依赖 Box64；覆盖整数、控制流、字符串、原子、基础SIMD与FXSAVE/FXRSTOR状态。独立 x64rt 已跑通静态 ET_EXEC 和使用真实 x64 `ld-linux/libc` 的原版动态 test01；完整 Linux ABI 与普通软件全集尚未验收 |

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

x64 前端与 A64 前端共用后端和运行时，但不调用 Box64。当前覆盖 MOV及零/符号扩展、LEA、8/16/32/64位寄存器、立即数与内存整数子集（含高字节寄存器）、near JMP/CALL/RET、全部16种Jcc条件、字符串、部分原子读改写、SIMD整数数据操作、FXSAVE/FXRSTOR 和 syscall 边界。操作数范围见[部分寄存器与整数](codegen.md#x64-部分寄存器与整数)及[SIMD数据路径](codegen.md#x64-simd-数据路径)。CALL/RET 使用真实 guest 栈；Jcc 可以读取任意入口或控制流合流的 RFLAGS，见[控制流与标志](codegen.md#x64-控制流与标志)。完整指令、SIMD浮点算术、x87 运算、自修改代码检测和完整 Linux Hosted ABI 尚未实现；当前动态成功只对应本文明确列出的原始输入，不能推广为普通动态程序全集。[原子访存](codegen.md#x64-原子访存)的跨 16 字节慢路径排空同进程执行会话；外部进程与未登记原生访问者的并发语义仍未解决。

原版Box64作为普通A64输入运行的官方测试只证明A64覆盖，不能记为新shim直接执行x64的结果。

现行 a64shim 产品的 Box64 路径见 [Box64](../x64/box64.md)。

## x64rt 与 ISA 切换

`shim/x64rt` 是独立的 A64 Linux guest 组件，负责 x64 ELF 元数据、用户态栈和 Linux/x64 ABI；shim 仍负责全部指令翻译、执行现场和缓存。两者不是两个 DBT，也不经过 Binder 或 Sentry RPC 切换 ISA。最终 guest 入口名为 `/sys/kernel/x64rt/rosetta`，但当前产品资源里的该文件仍是 Box64，独立 x64rt 只在验证 rootfs 中使用，尚未替换产品入口。

当前 `ENTER/RESUME` gate 是**暂定的可替换方案**，不是最终冻结的 ISA 契约：A64 的保留 `HLT` 编码产生内部冷出口，Hosted 在映射许可下读取并写回显式控制块，再切换 Frame 和取码 ISA。控制块保存两套架构现场及活动状态；A64 活跃时仍使用原来的 Sentry Context，x64 现场保存在控制块中，因此不会把 x64 状态绑定到宿主 TID。Sentry 永远只接收 A64 Context。具体交接见 [Hosted 执行](hosted.md#x64rt-与 isa-切换)。

ET_EXEC 与 ET_DYN 的文件映射、load bias、bss、初始栈/auxv 已有真实 Hosted 验证。带 `PT_INTERP` 的输入同时映射原始 x64 `ld-linux`，以解释器入口启动，并分别提供主程序 `AT_ENTRY` 和解释器 `AT_BASE`；重定位与依赖解析由这个真实动态链接器完成，不由 x64rt 另写一套。syscall 转换当前覆盖文件、映射、身份、时钟、TLS 等启动所需子集，原 Box64 动态 test01 已输出 `Hello x86_64 World!` 并退出 0。动态库 wrapping、其余 syscall、完整信号 ABI、嵌套回调、线程与完整生命周期仍未实现；这一个动态样例不能折算为 Box64 官方 34 项或普通软件全集通过。缺页先经 A64 fault gate 交回 Sentry，再恢复原 x64 PC。

## 能力边界

| 范围 | 状态 |
|---|---|
| A64 数据处理、SIMD 原编码 | 支持保留寄存器与 SP 的重命名；认证密钥、MTE tag 等不借用宿主状态。不是完整 A64 覆盖 |
| A64 访存 | 整数单寄存器、成对、SIMD 单/成对与 structure/lane（LD1–LD4/ST1–ST4、LDnR）、literal、预取、独占、有序、LSE 原子。LDNP/STNP、STGP、SVE/SME、LDTR/STTR、CASP 未实现，明确报错 |
| A64 控制流 | 区域、调用区域、跨产物原生分派。跨冷边界的独占进展未解决 |
| A64 系统指令 | 显式白名单，见[系统指令](codegen.md#系统指令) |
| x64 前端 | 整数、控制流、字符串、部分原子、基础SSE/SSE2数据操作与FXSAVE/FXRSTOR；仍缺完整指令/标志行为、SIMD浮点算术、x87运算、自修改代码检测及完整Linux Hosted ABI。原始动态 test01 已通过，普通动态程序全集未验收 |
| 代码缓存 | 进程内追加发布，满额整体回收后按需重编译（[Arena](hosted.md#取码与产物复用)），没有按热度的局部淘汰。持久 SQLite/AOT 缓存未实现 |
| 线程与进程 | Hosted 的 Create/Start/停止已实现；fork/clone/vfork/exec 的完整生命周期、线程迁移与非局部跳转未验收 |
| 产品 | APK/Worker 未切换；完整 gVisor baseline 与产品普通软件均未在 shim 上运行 |

## 依赖

| 依赖 | 职责与状态 |
|---|---|
| `mimalloc` | 全局分配器，宿主与 Android 统一 |
| `log`、`android_logger` | 执行线程冷路径初始化 Android 日志后端 |
| `zbus`、`async-io`、`futures-lite` | 执行端控制服务（认证、首报、映射 FD 交付、取消）；Hosted 已接入，APK 内未验收 |
| `uniffi`、`prost` | 导出 Executor 对象；引导与回执消息只来自 `proto/`。Worker 侧 Kotlin 绑定尚未接入 |
| `libc`、`rustix`、`ndk`、`ndk-sys`、`linux-raw-sys`、`zerocopy` | 原生 API 与布局 |
| `dynasm`、`yaxpeax-arm`、`yaxpeax-x86` | 机器码汇编与两种 ISA 的解码 |
| `serde`、`postcard`、`xxhash-rust`、`rusqlite` | 持久缓存的序列化、身份与 SQLite；缓存服务尚未实现，Kotlin 提供的 dataDir 已保留为其输入 |

测试与诊断工具见 [shim/tools](../../shim/tools/README.md)。

`shim/x64rt` 的 ELF 头与程序头解析使用 `goblin` 0.8.2，不维护手写的二进制字段读取器；运行时只负责映射、权限、初始执行状态和 ABI 语义。
