# Rust 引擎分配器

[性能测量](performance.md) · [控制流区域](control-flow.md)

**mimalloc 用于降低 a64shim 自身的翻译和缓存分配成本，不替换 guest 程序的分配器。** 热机器码执行不因更换 Rust 全局分配器自动变快。

```mermaid
flowchart LR
    R["Rust 引擎<br/>译码 / 区域 / 缓存对象"] --> M["Rust GlobalAlloc<br/>mimalloc"]
    G["guest 程序<br/>malloc / Rust 分配"] --> L["guest 自带 libc/分配器"] --> K["guest 内存系统调用<br/>gVisor / 执行端映射"]
    M --> H["Android 宿主内存"]
```

## 独立对照

Redmi 22101317C/API34，原生 Android/arm64 **release 探针**，固定 CPU7，System/mimalloc 按 ABBA 与 BAAB 交替，共每侧四个进程、每进程八轮。比较相同 a64shim 源码和探针依赖锁，仅切换根二进制的 Rust 全局分配器；代码发射物校验值一致。API26/API36 的两侧探针也运行成功。

| 工作 | System | mimalloc | 耗时变化 |
|---|---:|---:|---:|
| 4000 次基本块翻译，每块 64 条指令 | 208.12 ms | 138.07 ms | −33.7% |
| 1000 次有界递归区域构建 | 25.21 ms | 22.32 ms | −11.5% |
| 原生探针 RSS | 约 3.5 MiB | 约 4.0 MiB | 增加约 0.5 MiB |

System ELF SHA-256：`3e0f1e92f691b2e02f0c7baea755b38daab54a2edb4ba478d52b8dd1e654eaa7`；mimalloc ELF：`33e6fae24c32eef68d509e7a9b78364b55a6b87239d1b4c228926641ab423e66`。探针源指纹 `f4c7ada22e44989d377fa50272fa97c01d739cb6fbad98e8ed724c904fef496c`，依赖锁指纹 `26842663e913ce3ccae46554c166a12d03a407b5397f1ae67b174f1e87ae9949`。

该对照测量原生翻译器，不含 APK 的 ART、Worker 出生、完整源码读取/发布、持久缓存或 guest 数据 I/O；不能按上述百分比宣称 APK 整体加速。Shell 原生探针也不能代替普通 App Worker 的正确性验证。

## APK 对照

同一 Redmi、debug APK，保持四项控制流优化和全部其他源码相同，只切换 Rust 全局分配器声明；按“mimalloc、System、System、mimalloc”安装，清数据后覆盖安装。System APK 为 `66752f9c782b262ec12740926c48e07cfd76d28a19934737612e951cde7e4db9`，mimalloc APK 为 `3222db5dc4975e5e820aab2969087d4fd0fe3981a1fd27eff29fc8658878f081`。

APK 内容差异包括分配器对应的 `liba64shim.so`，以及 Go 的构建标识和 `.gopclntab` 中生成路径：Go 库的机器码、其他节的内容与布局一致；DEX、资源和共享 schema 相同。构建对照后，默认源码已恢复，恢复构建的 Rust 库与冻结 mimalloc 库指纹相等。

| 输入 | System | mimalloc | 耗时变化 |
|---|---:|---:|---:|
| 4096 个小函数首次取用 | 14.45 µs/入口 | 13.55 µs/入口 | −6.2% |
| 单独长重复诊断的首次取用 | 17.66 µs/入口 | 16.29 µs/入口 | −7.7% |
| 长重复的热态调用 | 42.66 ns/次 | 40.44 ns/次 | −5.2% |
| 普通递归树 | 62.21 ms | 62.23 ms | 约持平 |

首次取用包含取源、翻译和发布，不能当作纯编译时间。完整十二核的热态容器时间变化均在约 ±1.4% 内，短遍历除外；混合 Map 的中位数少 5.6%，仍有较大波动，不据此宣称稳定应用加速。普通算法的排序与解析变化约 +1.4%、+0.6%。每侧四对十二核、两对普通算法与两对长重复的记录、迭代数和校验值均完整。

另开完整 30 轮普通算法的内存诊断，不把带内存采样的计时混入上述结果。每侧一个 executor、四次采样：System PSS 中位数 80.6 MiB，mimalloc 84.1 MiB，增加约 3.5 MiB；采样最大值 81.0→85.1 MiB。这是该负载的采样最大值，不是全项目峰值。mimalloc 自身映射的驻留量约 49 MiB，包含替代系统分配器的存储，不能把它全部算作增量。

当前 mimalloc APK 已在 API26 的真实产品链路完成十二核校验；API26/API36 独立诊断 APK 的 ART/Go/Binder 共存六组均通过。真机独立诊断有四组完成，剩余两组的结果未确认，不记为通过。完整 baseline 的成绩仍绑定其自己的最终安装产物。

## 最小接入范围

| 路径 | 改动 |
|---|---|
| `a64shim/Cargo.toml` | Android 依赖固定 `mimalloc = 0.1.52`，默认特性关闭；不启用 `override` 或 `secure` |
| `a64shim/Cargo.lock` | 锁定 Rust 包装、`libmimalloc-sys 0.1.49` 及其 `cc` 构建依赖 |
| `a64shim/src/lib.rs` | Android Rust 全局分配器选择 `MiMalloc`；通过原有 Rust/UniFFI 释放契约释放 Rust 对象 |
| `ci/checks/native-quality.sh` | 直接 Cargo 的 Android 检查沿用现有 NDK 路径设置 `CC_aarch64_linux_android` 和 `AR_aarch64_linux_android=llvm-ar` |
| `tests/dbt_fgs_probe/CMakeLists.txt` | 诊断目标的 C 依赖使用 `CFLAGS_aarch64_linux_android=--target=${CMAKE_C_COMPILER_TARGET}`，沿用 NDK 工具链给定的 ABI 与最低 API |

[mimalloc crate](https://docs.rs/mimalloc/0.1.52/mimalloc/) 是 Microsoft C 实现的 Rust 包装，`libmimalloc-sys` 通过 `cc` 编译已有 C 源码，不是纯 Rust 重写。[构建源码](https://github.com/purpleprotocol/mimalloc_rust/blob/master/libmimalloc-sys/build.rs)有 TLS 与版本配置。Corrosion 提供 CC/AR；NDK30 的 C 头文件还要求 target 明确包含 API 等级，不能只传 `aarch64-linux-android`。诊断目标沿用 `CMAKE_C_COMPILER_TARGET` 补齐它，产品 Gradle、CMake、KSP 和产物路径保持原样；直接 Cargo 检查使用已有 API26 编译器包装程序。

不劫持进程级 C malloc，不改变 Go 堆、ART 或 guest 分配器，不修改 memfd/JIT arena 和缓存存储架构。API26 的库加载、TLS、跨线程分配/释放、执行线程 seccomp 和 UniFFI 生命周期须在真实 APK 里验证；保留完整质量检查，记录 cold/热态 A/B 与多线程峰值内存，再决定是否接受产品收益。
