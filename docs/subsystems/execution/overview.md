# shim：执行端

[文档目录](../../README.md) · [代码生成](codegen.md) · [Hosted 执行](hosted.md) · [分层成本](../../results/shim.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/` · `contracts/abi/rust/shim/` · `bindings/mimalloc/` · `bindings/zstd/`

`runtime/executor/rust/`（Cargo crate `shim`，Android 产物 `libasl.executor.so`）是用 Rust 独立实现的执行端：解码 guest 指令，经同一个 A64 后端生成满足地址窗口、虚拟 TLS 和 syscall 虚拟化契约的机器码，在 executor 的原生线程上执行，并按 `platform/asl` 协议把 syscall、故障和中断交回 Sentry。它是产品唯一的执行端，见[总体架构](../../architecture/overview.md#指令怎样执行)。

## 阅读导引

按你的关注视角选择阅读顺序：

| 视角 | 推荐顺序 | 回答的问题 |
|---|---|---|
| **系统集成视角**（Employee / Sentry / x86·x64 接入） | 本文 → [Hosted 执行](hosted.md) → [x86 / x86_64 兼容层](x64-compat.md) | executor 怎样经 NDK Binder / `platform/asl` 接入 Sentry、地址窗口与暂停关闭、xta64 怎样经 `/dev/xta64` 切换 ISA |
| **DBT 编译器视角**（翻译 / 恢复 / 缓存） | [代码生成](codegen.md) → [x86 / x64 前端](x64-frontend.md) → [故障与中断恢复](recovery.md) → [缓存与代码一致性](cache-and-coherence.md) | 寄存器契约与访存翻译、x86/x64 指令与内存序语义、信号精确恢复与延迟标志、L1 Arena / L2 持久缓存与跳转表 |
| **能力与实测** | 下文[能力边界](#能力边界) · [验收结果](../../results/acceptance.md) · [分层成本](../../results/shim.md) | 当前支持与不支持的边界、ARM64 / Box64 验收结果、与原生和原版 Box64 的性能对照 |

```mermaid
flowchart TB
    A["A64 字节"] --> AF["A64 前端"]
    X["x86 / x64 字节"] --> XF["x86 / x64 前端"]
    AF --> B["可达区域分析"]
    XF --> B
    B --> C["共用 A64 后端"]
    C --> P["Artifact：机器码与恢复记录"]
    P --> E["发布到 Arena，原生线程执行"]
    E --> R["跳转衔接、故障恢复或返回 Sentry"]
```

Artifact 是一次编译的产物：机器码、来源字节、逐原生 PC 的恢复记录和衔接偏移。Executable 是它在本进程代码区（Arena）中发布后的可执行视图。

## 模块

| 模块 | 职责 |
|---|---|
| `source` | 唯一的原始来源：ISA 与按地址排序的真实字节段。逐段字节相等才算同源 |
| `target` | 编译条件：guest 承诺的 A64 特性与原生代码要求的特性（DIT、LSE、AES、PMULL、CRC），显式构造，不探测编译主机 |
| `frontend` | A64 轻路径保留可直接执行的原编码，只展开需要虚拟化的效果；x86（32 位 `Isa::X86`）与 x64（64 位 `Isa::X64`）统一用 `yaxpeax-x86` 译码。共享扫描器收集可达指令，支持变长与重叠入口，详见[代码区域](codegen.md#控制流与代码区域) |
| `ir` | 共享操作：逻辑寄存器、有效地址、TLS、访存次序、运算与标志、控制转移与 32 位 x86 专用操作。A64 不强制展开成 SSA |
| `backend` | `Compiler::compile_block(block, target)` 消费已译码区域，生成机器码、恢复记录与衔接偏移，产出 `Artifact`；`compile` 接收显式线性 Source |
| `helpers` | 无 `unsafe`、无分配、不访客体内存的纯 Rust 冷路径 `extern "C"` Helper（80 位 `u128` x87 与超越函数、32 位 BCD/标志辅助、`PCMP*STR*`、标量 SHA1/SHA256、128÷64 长除法、`PDEP`/`PEXT`、`CPUID`），由生成码经 `Frame.helpers` 间接跳板调用以保持 SHC3 位置无关 |
| `recovery` | 纯 Rust 的位置解释：从原生信号现场与入口 Frame 重建 guest 架构状态，不读宿主内存、不分配 |
| `state` | guest `Frame`（GPR、SP、PC、PSTATE/RFLAGS、Q、TLS，以及 x64 的 x87/MXCSR 状态）与一次原生调用的 `NativeControl` |
| `execution` | 执行映像在 shim 内的入口身份（`ExecutionEntry` / `ExecutionBinding`），按显式交付映像的偏移绑定 `EXECUTION_ENTER` / `EXECUTION_RETURN` 与 `ExecutionConfig` |
| `bootstrap` | 由 `contracts/proto/` 生成的引导与就绪消息 |
| `runtime` | 唯一允许 `unsafe` 的层：Arena、执行线程登记、信号、跳转表、地址空间、`asl` 协议视图（`runtime::protocol`）、Hosted `Executor` 与 `IExecutor` NDK Binder 服务端；共享 `wire` 布局常量由 `tools/hosted-abi` 生成，挂载于 `crate::abi` 并于 `runtime::abi` 复用 |

## x86 / x86_64 前端

x86/x64 前端直接译码 32 位 `i386`（`Isa::X86`）与 64 位 `x86_64`（`Isa::X64`），并与 A64 前端共用后端、运行时、三级独立跳转表和恢复机制。具体指令语义、内存序、浮点与 SIMD 见 [x86 / x64 前端](x64-frontend.md)。

## xta64 与 ISA 切换

`xta64`（X86/X64 to A64）是 A64 Linux guest 中的兼容层。它复用启用 `BOX32` 的 Box64 装载、动态链接、库包装、回调、信号与线程实现；Box64 的解释器和 dynarec 不进入产品 loader，`guest/xta64/src/run.rs` 只负责经 `/dev/xta64` 执行入口运行 x86/x64 并把事件交回兼容层，不维护第二套装载器或符号表。

```mermaid
flowchart TB
    X["x86 / x64 程序与未包装共享库"] --> G["/dev/xta64 执行入口<br/>原生切换指令集与寄存器现场"]
    G <--> S["shim x86 / x64 前端<br/>直接译为 A64 执行"]
    G <--> A["xta64：Box64 / Box32 兼容层<br/>与已包装 A64 系统库"]
    A --> B["shim A64 前端"]
    B --> K["platform/asl 交由 Sentry 处理系统调用"]
```

包装（wrapping）是把 x86/x64 库调用转换为 A64 库调用；执行入口是 xta64 经 [`/dev/xta64`](x64-compat.md#devxta64-执行接口) 取得的普通函数，负责切换指令集和寄存器现场。兼容层、库搜索、状态切换与 bridge 直接调用见 [x86 / x86_64 兼容层](x64-compat.md)。

## 能力边界

| 范围 | 状态 |
|---|---|
| A64 数据处理、SIMD 原编码 | 支持保留寄存器与 SP 的重命名；认证密钥、MTE tag 等不借用宿主状态。不是完整 A64 覆盖 |
| A64 访存 | 整数单寄存器、成对、SIMD 单/成对与 structure/lane（LD1–LD4/ST1–ST4、LDnR）、literal、预取、独占、有序、LSE 原子。LDNP/STNP、STGP、SVE/SME、LDTR/STTR、CASP 未实现，明确报错 |
| A64 控制流 | 区域、调用区域、跨产物跳转表衔接。跨冷边界的独占进展未解决 |
| A64 系统指令 | 显式白名单，见[系统指令](codegen.md#系统指令) |
| x64 前端 | 已支持指令与语义差异见 [x64 前端](x64-frontend.md)；完整 AVX/AVX2、全部 Linux 信号与线程语义尚未验收 |
| 代码缓存 | 进程内 Arena 满额整体回收；`code_cache/shim` 的持久缓存由缓存线程在后台复用兼容产物。普通绝对数据地址的重定位和多块组合缓存未实现，见[缓存与代码一致性](cache-and-coherence.md) |
| 线程与进程 | Hosted Create/Start/停止、fork、clone/clone3、pthread、vfork、execve 已有验证；线程迁移、全部 clone 选项、信号/生命周期完整语义与非局部跳转未验收 |
| 产品 | Employee 进程使用 shim；[验收结果](../../results/acceptance.md)与[性能结果](../../results/shim.md)分别标注产品 APK 或独立 Hosted 路径 |

## 依赖

| 依赖 | 职责与状态 |
|---|---|
| `asl-mimalloc` | 全局分配器（经 `//bindings/mimalloc` 动态链接独立 `libmimalloc.so`，宿主与 Android 统一） |
| `asl-zstd` | 经 `//bindings/zstd` 动态链接独立 `libzstd.so`，负责 `SHC3` 持久缓存的 Zstd L3 + 静态 64 KiB 字典压缩与解压 |
| `asl-abi-shim` | `//contracts/abi/rust/shim` 单源 `/dev/xta64` 执行接口与 `ExecutionBridgeCache` ABI 契约 |
| `log`、`android_logger`、`thiserror` | 执行线程冷路径初始化 Android 日志后端与结构化错误类型 |
| `uniffi`、`cxx`、`prost` | `uniffi` 向 `ExecutorRole` 导出单函数 `create_executor_binder`；`cxx` 桥接 `aidl --lang=ndk` 生成的 C++ `BnExecutor`（及 `ExecutorAttachResult`）与 Rust `EndpointState`；引导、就绪与映射批次消息只来自 `contracts/proto/` |
| `libc`、`rustix`、`ndk-sys`、`linux-raw-sys`、`zerocopy` | 原生 API 与布局 |
| `dynasm`、`yaxpeax-arm`、`yaxpeax-x86` | 机器码汇编与 A64 / x86 / x64 三种 ISA 的解码 |
| `serde`、`postcard`、`xxhash-rust` | Artifact 的序列化、内容校验和缓存身份。持久存储是 executor 直接读写的 [`code_cache/shim` 文件](cache-and-coherence.md#持久缓存的文件)，不经过 Kotlin |
| `foldhash` | 编译期恢复布局去重的散列 |

测试与诊断工具见 [tests/hosted](../../../tests/hosted/README.md)。
