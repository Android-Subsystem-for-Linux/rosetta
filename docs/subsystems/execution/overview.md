# shim：执行端

[文档目录](../../README.md) · [代码生成](codegen.md) · [Hosted 执行](hosted.md) · [分层成本](../../results/shim.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/` · `contracts/abi/rust/shim/` · `bindings/mimalloc/` · `bindings/zstd/`

`runtime/executor/rust/`（Cargo crate `shim`，Android 产物 `libasl.executor.so`）是用 Rust 实现的产品唯一执行端。它解码 A64、x86 与 x64 指令，经同一个 A64 后端生成满足地址窗口、虚拟 TLS 与系统调用虚拟化契约的机器码，并在 executor 原生线程上运行，通过 `platform/asl` 把系统调用、故障与中断交回 Sentry，详见[总体架构](../../architecture/overview.md#指令怎样执行)。

## 阅读导引

按你的关注视角选择阅读顺序：

| 视角 | 推荐顺序 | 回答的问题 |
|---|---|---|
| **系统集成视角**（Employee / Sentry / x86·x64 接入） | 本文 → [Hosted 执行](hosted.md) → [x86 / x86_64 兼容层](x64-compat.md) → [Wine ARM64EC / WoW64](wine-compat.md) | executor 怎样接入 Sentry、地址窗口与暂停关闭、Linux 与 Wine 怎样经 `/dev/xta64` 切换 ISA |
| **DBT 编译器视角**（翻译 / 恢复 / 缓存） | [代码生成](codegen.md) → [x86 / x64 前端](x64-frontend.md) → [故障与中断恢复](recovery.md) → [缓存与代码一致性](cache-and-coherence.md) | 寄存器契约与访存翻译、x86/x64 指令与内存序语义、精确恢复与延迟标志、L1 Arena 与 L2 持久缓存 |
| **能力与实测** | 下文[能力边界](#能力边界) · [验收结果](../../results/acceptance.md) · [分层成本](../../results/shim.md) | 当前支持与不支持的边界、ARM64 与 Box64 验收结果、与原生及原版 Box64 的性能对照 |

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

`Artifact` 是一次编译的产物，包含机器码、来源字节、逐原生 PC 恢复记录与衔接偏移。`Executable` 是它在本进程代码区（Arena）发布后的可执行视图。

## 模块

| 模块 | 职责 |
|---|---|
| `source` | 唯一原始来源：记录 ISA 与按地址排序的真实字节段；逐段字节相等才算同源 |
| `target` | 编译条件：显式构造 guest 承诺的 A64 特性与原生特性要求（DIT、LSE、AES、PMULL、CRC），不探测编译主机 |
| `frontend` | A64 轻路径保留原编码，只展开需要虚拟化的效果；x86（`Isa::X86`）与 x64（`Isa::X64`）统一由 `yaxpeax-x86` 译码。共享扫描器收集可达指令并支持重叠入口，见[代码区域](codegen.md#控制流与代码区域) |
| `ir` | 共享操作表示：逻辑寄存器、有效地址、TLS、访存次序、运算与标志、控制转移及 32 位 x86 专用操作；A64 不强制展开为 SSA |
| `backend` | `Compiler::compile_block(block, target)` 消费已译码区域，产出含机器码、恢复记录与衔接偏移的 `Artifact`；`compile` 接收显式线性 `Source` |
| `helpers` | 纯 Rust 冷路径 `extern "C"` Helper（无 `unsafe`、无分配、不访客体内存），承接 80 位 x87 与超越函数、BCD、字符串比较、标量 SHA、128÷64 长除法、位排列与 `CPUID`，经跳板调用以保持 `SHC3` 位置无关，见[冷路径跳板](recovery.md#冷路径-rust-helper-跳板与信号中止) |
| `recovery` | 纯 Rust 位置解释：从原生信号现场与入口 `Frame` 重建精确 guest 架构状态，不读宿主内存、不分配 |
| `state` | guest `Frame`（GPR、SP、PC、PSTATE/RFLAGS、Q、TLS，以及 x86/x64 的 x87 与 MXCSR）和单次原生调用的 `NativeControl` |
| `execution` | 执行映像在 shim 内的入口身份（`ExecutionEntry` / `ExecutionBinding`），按显式交付映像偏移绑定 7 个固定入口（`Enter`、`Return`、`SyscallRestart`、`SyscallResume`、`Call`、`CallbackReturn`、`EnterPacked`）与 `ExecutionConfig` |
| `bootstrap` | 由 `contracts/proto/` 生成的引导与就绪消息 |
| `runtime` | 唯一允许 `unsafe` 的层：涵盖 Arena、执行线程登记、信号、跳转表、地址空间、`asl` 协议视图、`Hosted Executor` 与 `IExecutor` NDK Binder 服务端；共享 `wire` 布局常量由 `tools/hosted-abi` 生成至 `crate::abi` |

## x86 / x86_64 前端

x86 / x64 前端直接译码 32 位 `i386`（`Isa::X86`）与 64 位 `x86_64`（`Isa::X64`），并与 A64 前端共用后端、运行时、三种 ISA 各自独立的两级跳转表和恢复机制。具体指令语义、内存序、浮点与 SIMD 见 [x86 / x64 前端](x64-frontend.md)。

## xta64 与 ISA 切换

`/dev/xta64` 是平台中立的执行映像设备，容器内两条单层翻译路径共用同一个 `shim` 执行引擎：

- **Linux ELF（`guest/xta64/linux/`）**：复用启用 `BOX32` 的 Box64 装载、动态链接、库包装、回调、信号与线程实现。`guest/xta64/linux/src/run.rs` 经 `/dev/xta64` 运行 x86/x64 并将事件交回兼容层，不引入 Box64 解释器或 dynarec，见 [x86 / x86_64 兼容层](x64-compat.md)。
- **原生 ARM64 Wine 10/11（`guest/xta64/wine/`）**：提供无 CRT 薄 PE DLL（64 位 ARM64EC `asl.xtajit64.dll` 与 32 位 WoW64 `asl.xtajit.dll`），直接经 `/dev/xta64` 运行 Windows x64/x86 PE，见 [Wine ARM64EC / WoW64 兼容层](wine-compat.md)。

```mermaid
flowchart TB
    XL["Linux x86 / x64 ELF"] --> B["xta64 Linux：Box64 / Box32<br/>装载与已包装 A64 库"]
    XW["Windows x86 / x64 PE"] --> W["ARM64 Wine 10/11<br/>asl.xtajit64.dll · asl.xtajit.dll"]
    B -->|"open / ioctl / mmap"| G["/dev/xta64 执行映像<br/>原生切换 ISA 与现场"]
    W -->|"svc #0 openat / ioctl / mmap"| G
    G <--> S["shim 执行引擎<br/>A64 · x86 · x64 共用后端"]
    S <--> K["platform/asl 协议与 Sentry"]
```

包装（wrapping）指把 x86/x64 库调用转换为 A64 库调用；执行入口是调用方经 [`/dev/xta64`](x64-compat.md#devxta64-执行接口) 取得的普通可调用地址，负责切换指令集和寄存器现场。

## 能力边界

| 范围 | 状态 |
|---|---|
| A64 数据处理、SIMD 原编码 | 支持保留寄存器与 SP 重命名，不借用宿主认证密钥或 MTE tag；非全量 A64 覆盖 |
| A64 访存 | 支持整数单/成对、SIMD 单/成对与 structure/lane（`LD1–LD4`/`ST1–ST4`、`LDnR`）、literal、预取、独占、有序与 LSE 原子；`LDNP`/`STNP`、`STGP`、`SVE`/`SME`、`LDTR`/`STTR`、`CASP` 明确报错 |
| A64 控制流 | 支持区域、调用区域与跨产物跳转表衔接；跨冷边界的独占进展未实现 |
| A64 系统指令 | 显式白名单，见[系统指令](codegen.md#系统指令) |
| x86 / x64 前端 | 同时覆盖 32 位 `Isa::X86` 与 64 位 `Isa::X64`；已支持指令与语义差异见 [x86 / x64 前端](x64-frontend.md)，完整 AVX/AVX2、全部 Linux 信号与线程语义尚未验收 |
| 代码缓存 | 进程内 Arena 满额整体回收；`code_cache/shim` 持久缓存由后台线程复用兼容产物；普通绝对数据地址重定位与多块组合缓存未实现，见[缓存与代码一致性](cache-and-coherence.md) |
| 线程与进程 | Hosted Create/Start/停止、`fork`、`clone`/`clone3`、pthread、`vfork`、`execve` 已有验证；线程迁移、全部 clone 选项与非局部跳转未全量验收 |
| 产品 | Employee 进程使用 shim；[验收结果](../../results/acceptance.md)与[性能结果](../../results/shim.md)分别标注产品 APK 或独立 Hosted 路径 |

## 依赖

| 依赖 | 职责与状态 |
|---|---|
| `asl-mimalloc` | 全局分配器，经 `//bindings/mimalloc` 动态链接独立 `libmimalloc.so`，宿主与 Android 统一 |
| `asl-zstd` | 经 `//bindings/zstd` 动态链接独立 `libzstd.so`，负责 `SHC3` 持久缓存的 Zstd L3 与静态 64 KiB 字典编解码 |
| `asl-abi-shim` | `//contracts/abi/rust/shim` 单源 `/dev/xta64` 执行接口与 `ExecutionBridgeCache` ABI 契约 |
| `log`、`android_logger`、`thiserror` | 执行线程冷路径初始化 Android 日志后端与结构化错误类型 |
| `uniffi`、`cxx`、`prost` | `uniffi` 向 `ExecutorService` 导出单函数 `create_executor_binder`；`cxx` 桥接 NDK `BnExecutor` 与 Rust `EndpointState`；引导与映射消息来自 `contracts/proto/` |
| `libc`、`rustix`、`ndk-sys`、`linux-raw-sys`、`zerocopy` | 原生系统 API 与零拷贝布局转换 |
| `dynasm`、`yaxpeax-arm`、`yaxpeax-x86` | A64 机器码汇编与 A64 / x86 / x64 三种 ISA 解码 |
| `serde`、`postcard`、`xxhash-rust` | Artifact 序列化、内容校验与缓存身份；持久存储由 executor 直接读写 [`code_cache/shim` 文件](cache-and-coherence.md#持久缓存的文件) |
| `foldhash` | 编译期恢复布局去重散列 |

测试与诊断工具见 [tests/hosted](../../../tests/hosted/README.md)。
