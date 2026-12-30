# shim：执行端

[文档目录](../../README.md) · [代码生成](codegen.md) · [Hosted 执行](hosted.md) · [双宿主页虚拟化](subpage-virtualization.md) · [分层成本](../../results/shim.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/executor/rust/` · `contracts/abi/rust/shim/` · `bindings/mimalloc/` · `bindings/zstd/`

在没有 Root 或 KVM 硬件虚拟化的 Android 手机上，容器里的二进制程序不能直接交给 CPU 裸跑——系统调用会穿透到 Android 内核，内存地址和线程局部存储（TLS）也会与宿主冲突。**`runtime/executor/rust/`（Cargo crate `shim`，Android 产物 `libasl.executor.so`）是用 Rust 编写的动态二进制翻译（DBT）执行引擎，也是产品唯一的执行端。** 不管客体程序是 ARM64（A64）、x86 还是 x86_64（x64），都由它解码后送进同一个 A64 后端，生成满足地址窗口隔离、虚拟 TLS 与系统调用拦截规则的原生机器码，在 `executor` 进程的原生线程上运行；一旦触发系统调用、内存故障或中断，再通过 `platform/asl` 交回 Sentry 内核处理，详见[总体架构](../../architecture/overview.md)。

## 阅读导引

按你的关注视角选择阅读顺序：

| 视角 | 推荐顺序 | 回答的问题 |
|---|---|---|
| **系统集成**（Employee / Sentry / x86·x64 接入） | 本文 → [Hosted 执行](hosted.md) → [x86 / x86_64 兼容层](x64-compat.md) → [Wine ARM64EC / WoW64](wine-compat.md) | `executor` 怎样接入 Sentry、地址窗口如何暂停与关闭、Linux 与 Wine 怎样通过 `/dev/xta64` 切换指令集架构（ISA） |
| **DBT 编译器**（翻译 / 恢复 / 缓存） | [代码生成](codegen.md) → [x86 / x64 前端](x64-frontend.md) → [故障与中断恢复](recovery.md) → [缓存与代码一致性](cache-and-coherence.md) | 寄存器分工与访存翻译、x86/x64 指令与内存序语义、精确恢复与延迟标志、L1 代码区（Arena）与 L2 持久缓存 |
| **4 KiB / 16 KiB 双宿主页** | [双宿主页与子页虚拟化](subpage-virtualization.md) | 4 KiB 客体页如何在 16 KiB 宿主页 Android 内核上，通过 3 层架构（gVisor + PTE/AliasPool + Soft-MMU）近原生运行 |
| **能力与实测** | 下文[能力边界](#能力边界) · [验收结果](../../results/acceptance.md) · [分层成本](../../results/shim.md) | 当前支持与不支持的边界、ARM64 与 Box64/Wine 验收结果、与原生及原版 Box64 的性能对照 |

## 整体架构

无论输入是原生 A64 Linux 程序、Linux x86/x64 程序还是 Windows x86/x64 程序，最终都走同一条“前端译码 → 共享 IR → 共用 A64 后端 → 发布与原生执行”流水线：

```mermaid
flowchart TB
    A["A64 客体字节"] --> AF["A64 前端"]
    XL["Linux x86 / x64 ELF（Box64 / Box32）"] --> DEV["/dev/xta64 执行映像与纯汇编 interwork"]
    XW["Windows x86 / x64 PE（Wine ARM64EC / WoW64）"] --> DEV
    DEV --> XF["x86 / x64 前端（yaxpeax-x86）"]
    AF --> B["可达区域分析与共享 IR"]
    XF --> B
    B --> C["共用 A64 后端"]
    C --> P["Artifact：机器码 · 恢复记录 · 衔接偏移"]
    P --> E["发布至 L1 Arena / L2 SHC3 并在原生线程执行"]
    E --> R["跳转表衔接 · 精确故障恢复 · 返回 Sentry"]
```

两个高频术语的含义如下：
- **`Artifact`**：一次编译产出的代码块包，里面包含生成的原生机器码、对应的客体来源字节、逐原生 PC 的恢复记录以及跨块衔接偏移。
- **`Executable`**：`Artifact` 发布到进程内代码内存区（L1 Arena）之后的可执行视图；同时它也可以压缩落盘到跨进程共享的磁盘持久缓存（L2 `SHC3`），省去下次冷启动重新编译。

`/dev/xta64` 是平台中立的执行映像设备，把两条单层翻译路径统一接入同一个 `shim` 引擎，全程零双重翻译：
- **Linux ELF（`guest/xta64/linux/`）**：复用开启 `BOX32` 的 Box64 来负责程序装载、动态链接、库包装（把 x86/x64 库调用转成 A64 库调用）、回调、信号与线程管理，但不引入 Box64 自身的解释器或 dynarec，见 [x86 / x86_64 兼容层](x64-compat.md)。
- **原生 ARM64 Wine 10/11（`guest/xta64/wine/`）**：提供不依赖 C 运行时库（CRT）的薄 Windows PE DLL——64 位 ARM64EC `asl.xtajit64.dll` 与 32 位 WoW64 `asl.xtajit.dll`，直接通过 [`/dev/xta64`](x64-compat.md#devxta64-执行接口) 运行 Windows x64/x86 PE 程序，见 [Wine ARM64EC / WoW64 兼容层](wine-compat.md)。

## 模块组织

`runtime/executor/rust/src/lib.rs` 按“编译流水线与运行时隔离”划分为 12 个顶层模块，以及编译期生成的 `abi` 协议常量，其中只有 `runtime` 允许写 `unsafe` 代码：

| 模块 | 职责 |
|---|---|
| `source` | 唯一原始代码来源：记录指令集架构（ISA）与按地址排序的真实客体字节段，只有逐段字节完全相等才算同源 |
| `target` | 编译条件：显式构造 guest 承诺的 A64 特性与原生特性要求（`DIT`、`LSE`、`AES`、`PMULL`、`CRC`、`LRCPC`、`LRCPC2`、`LRCPC3`），以及 x86/x64 浮点、TSO 内存序档位（`X64TsoMode`）与 CPU 特性门控（`x64_cpu_features`），不探测编译主机 |
| `frontend` | A64 轻路径尽量保留原编码，只展开需要虚拟化的效果；x86（`Isa::X86`）与 x64（`Isa::X64`）由 `yaxpeax-x86` 统一译码，见 [x86 / x64 前端](x64-frontend.md) 与[代码区域](codegen.md#控制流与代码区域) |
| `ir` | 共享中间表示（IR）：描述逻辑寄存器、有效地址、TLS、访存次序、运算与标志、控制转移以及 32 位 x86 专用操作；A64 不强制展开为 SSA |
| `backend` | `Compiler::compile_block(block, target)` 与 `compile_block_with(..., SoftMmuMode)` 消费已译码代码区域，产出包含机器码、恢复记录与衔接偏移的 `Artifact` |
| `soft_mmu` | 16 KiB 宿主页做 4 KiB 子页虚拟化时的共享软页表（Soft-MMU）契约：定义平坦 4 KiB 页表项（PTE）位布局、`BRK #0x7000..#0x7007` 陷阱码、`SoftMmuPlan`/`SoftMmuMode`、`SoftMmuContext` 与 `SoftMmuCrossDesc`，见[双宿主页虚拟化](subpage-virtualization.md) |
| `helpers` | 用纯 Rust 编写的冷路径 `extern "C"` Helper（无 `unsafe`、不做堆分配、不访问客体内存），通过位置无关跳板调用，详见[冷路径跳板](recovery.md#冷路径-rust-helper-跳板与信号中止) |
| `recovery` | 用纯 Rust 实现的精确位置解释：根据原生信号现场与入口 `Frame` 重建精确的 guest 架构状态，不读宿主内存也不分配内存 |
| `state` | guest 现场快照 `Frame`（通用寄存器 GPR、SP、PC、PSTATE/RFLAGS、向量 Q、TLS，以及 x86/x64 的 x87 与 MXCSR）与单次原生调用控制块 `NativeControl` |
| `execution` | `/dev/xta64` 16 KiB 执行映像在 `shim` 内部的入口身份（`ExecutionEntry` / `ExecutionBinding`），按 `native_code_bitmap` 与 `isa` 严格分区绑定固定偏移入口与 `ExecutionConfig` |
| `bootstrap` | 由 `contracts/proto/` 生成的引导与就绪消息 |
| `runtime` | 唯一允许 `unsafe` 的层：包含 L1 Arena、执行线程登记、信号处理、跳转表、地址空间与别名池（`AliasPool`）、Soft-MMU 跨页助手、`asl` 协议视图、`Hosted Executor` 与 `IExecutor` NDK Binder 服务端；共享 `wire` 布局常量由 `tools/hosted-abi` 生成到 `crate::abi` |

## 能力边界

下表列出当前执行引擎明确支持与明确不支持的功能边界：

| 范围 | 状态 |
|---|---|
| 宿主页大小 | 支持 4 KiB 与 16 KiB 宿主页内核（客体页恒为 4 KiB），明确拒绝 64 KiB 等其余宿主页，见[双宿主页虚拟化](subpage-virtualization.md) |
| A64 数据处理与 SIMD | 支持保留寄存器与 SP 重命名，不借用宿主指针认证密钥或 MTE tag；不是全量 A64 指令覆盖 |
| A64 访存 | 支持整数单/成对、SIMD 单/成对与 structure/lane（`LD1–LD4`/`ST1–ST4`、`LDnR`）、literal、预取、独占、有序与 LSE 原子指令；`LDNP`/`STNP`、`STGP`、`SVE`/`SME`、`LDTR`/`STTR`、`CASP` 会明确报错 |
| A64 控制流 | 支持代码区域、区域内调用并入与跨产物跳转表衔接；不支持跨冷边界保持硬件独占监视器进展 |
| A64 系统指令 | 采用显式白名单，见[系统指令](codegen.md#系统指令) |
| x86 / x64 前端 | 覆盖 32 位 `Isa::X86` 与 64 位 `Isa::X64`，支持 4 级 x64 TSO 内存序（`Relaxed`..`Full`，含 `LRCPC1/2/3` / Half-Barrier 与 `BUS_ADRALN` 自愈）及多指令块遇 `UnsupportedInstruction` 降级单指令边界返回（不终止 Executor）；已支持指令与完整 AVX2/FMA3/F16C 边界见 [x86 / x64 前端](x64-frontend.md) |
| 代码缓存 | 进程内 64 MiB L1 Arena 写满后整体回收；跨进程 L2 `SHC3` 共享 mmap 持久缓存由 `CachePool` 按完整 `Target` 分组隔离（单进程最多保活 4 组，Linux 与 Wine 均可命中）并由后台线程落盘复用；普通绝对数据地址重定位与多块组合缓存尚未实现，见[缓存与代码一致性](cache-and-coherence.md) |
| 线程与进程 | Hosted Create/Start/停止、`fork`、`clone`/`clone3`、pthread、`vfork`、`execve` 均有验证；线程迁移、全部 clone 选项与非局部跳转尚未全量验收 |
| 产品 | Employee 进程统一使用 `shim`；[验收结果](../../results/acceptance.md)与[分层成本](../../results/shim.md)会分别标注测自产品 APK 还是独立 Hosted 路径 |

## 依赖

| 依赖 | 职责与来源 |
|---|---|
| `asl-mimalloc` | 全局内存分配器，通过 `//bindings/mimalloc` 动态链接独立 `libmimalloc.so`，宿主测试与 Android 保持一致 |
| `asl-zstd` | 通过 `//bindings/zstd` 动态链接独立 `libzstd.so`，负责 `SHC3` 持久缓存的 Zstd L3 与静态 64 KiB 字典编解码 |
| `asl-abi-shim` | 位于 `//contracts/abi/rust/shim` 的唯一定义源，承载 `/dev/xta64` 执行接口与 `ExecutionBridgeCache` ABI 契约 |
| `log`、`android_logger`、`thiserror` | 执行线程在冷路径初始化 Android 日志后端，以及结构化错误类型定义 |
| `uniffi`、`cxx`、`prost` | `uniffi` 向 `ExecutorService` 导出单函数 `create_executor_binder`；`cxx` 桥接 NDK `BnExecutor` 与 Rust `EndpointState`；引导与映射消息由 `contracts/proto/` 生成 |
| `libc`、`rustix`、`ndk-sys`、`linux-raw-sys`、`zerocopy` | 原生系统调用封装与零拷贝结构体布局转换 |
| `dynasm`、`dynasmrt`、`yaxpeax-arch`、`yaxpeax-arm`、`yaxpeax-x86` | A64 机器码汇编，以及 A64 / x86 / x64 三种 ISA 的指令解码 |
| `serde`、`postcard`、`xxhash-rust`、`foldhash` | `Artifact` 序列化、内容校验、缓存身份计算与编译期恢复布局去重散列；持久存储由 `executor` 直接读写 [`code_cache/shim` 文件](cache-and-coherence.md#持久缓存的文件) |

测试与诊断工具见 [tests/hosted](../../../tests/hosted/README.md)。
