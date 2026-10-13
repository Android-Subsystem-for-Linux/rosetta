# Rust 引擎分配器

[性能测量](performance.md) · [执行模型](execution.md)

**Android 的 a64shim Rust 全局分配器使用 mimalloc 0.1.52，降低翻译与缓存对象的分配成本。guest、Go 和 ART 继续使用各自的分配器。**

```mermaid
flowchart LR
    R["Rust 译码 / 区域 / 缓存对象"] --> M["Rust GlobalAlloc<br/>mimalloc"]
    G["guest 程序"] --> L["guest 自带分配器"] --> K["gVisor / 执行端映射"]
    M --> H["Android 宿主内存"]
```

## 接入契约

- 版本与传递依赖由 Cargo.lock 固定，默认特性关闭，不启用 override 或 secure。
- Rust/UniFFI 对象按原 Rust 释放契约回收，不劫持进程级 C malloc。
- mimalloc crate 是 Microsoft C 实现的 Rust 包装；libmimalloc-sys 经 cc 编译，沿现有 NDK/Corrosion 工具链。
- 直接 Cargo 检查提供既有 Android CC/AR；诊断 CMake 的 CFLAGS 使用 CMAKE_C_COMPILER_TARGET，包含 ABI 与最低 API26。
- 热机器码不会因更换 Rust 分配器自动变快；MemoryFile、JIT arena 与缓存存储契约独立。

## 独立翻译器对照

Redmi 22101317C/API34，Android/arm64 **release 探针**，固定 CPU7，System/mimalloc 交替。每侧四个进程、每进程八轮，发射物校验一致；API26/API36 两侧探针也通过。

| 工作 | System | mimalloc | 耗时变化 |
|---|---:|---:|---:|
| 4000 次基本块翻译，每块 64 条 | 208.12 ms | 138.07 ms | −33.7% |
| 1000 次有界递归区域构建 | 25.21 ms | 22.32 ms | −11.5% |
| 原生探针 RSS | 约 3.5 MiB | 约 4.0 MiB | 约 +0.5 MiB |

这是原生翻译器结果，不含 APK 的 ART、Worker、完整取源/发布或 guest I/O。

## 分配器 APK 对照

同一真机、debug APK，其他控制流源码相同，仅切换 Rust 全局分配器。System APK 为 `66752f9c782b262ec12740926c48e07cfd76d28a19934737612e951cde7e4db9`；mimalloc 为 `3222db5dc4975e5e820aab2969087d4fd0fe3981a1fd27eff29fc8658878f081`。DEX、资源与共享 schema 相同，Go 机器码相同；构建标识与生成路径差异单独核对。

| 工作 | System | mimalloc | 耗时变化 |
|---|---:|---:|---:|
| 4096 个小函数首次取用 | 14.45 µs/入口 | 13.55 µs/入口 | −6.2% |
| 长重复诊断首次取用 | 17.66 µs/入口 | 16.29 µs/入口 | −7.7% |
| 长重复热态调用 | 42.66 ns/次 | 40.44 ns/次 | −5.2% |
| 普通递归树 | 62.21 ms | 62.23 ms | 约持平 |

十二核热态变化大多在约 ±1.4% 内；首次取用包含取源、翻译和发布，不能称为 APK 整体加速。另开完整 30 轮内存诊断：单 executor PSS 中位数 80.6→84.1 MiB，约 +3.5 MiB；这不是全项目峰值。

该专门对照与当前最终产物不同，不混算收益。当前 APK 的真机数据、空间成本和 baseline 只在[性能与验收](performance.md)报告。[crate 文档](https://docs.rs/mimalloc/0.1.52/mimalloc/)与[构建源码](https://github.com/purpleprotocol/mimalloc_rust/blob/master/libmimalloc-sys/build.rs)说明其 C 包装、TLS 与编译配置。
