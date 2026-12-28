# runtime/executor 的约定

本文件是 DBT 执行端域 `runtime/executor/{kotlin,rust}/`（Rust Cargo crate `shim` 与 Kotlin `ExecutorService`）的模块规则，与[仓库约定](../../AGENTS.md)及[基础框架约定](../../framework/AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。x86/x64 兼容层与 Box64/Box32 的规则见 [guest/xta64/AGENTS.md](../../guest/xta64/AGENTS.md)，与 Sentry 的 `platform/asl` 协议接缝见 [runtime/sentry/AGENTS.md](../sentry/AGENTS.md#platformasl-执行平台)。

产品执行端是 `runtime/executor/rust`（产出 `libasl.executor.so`）与 `runtime/executor/kotlin`（包 `com.github.asl.sys.executor`，`ExecutorService`，零 `runtime/*` 兄弟模块依赖）；x86/x64 兼容层是 `guest/xta64`，与 `runtime/executor/rust` 及 `contracts/abi/rust/shim`（`asl-abi-shim`）同属仓库根的 Cargo workspace（并统一由 Bazel `rules_rust` 构建）。旧执行端 a64shim 只在 git 历史中保留作参照。

## 设计

- 用 Rust 独立实现 A64/x86/x64 译码后的分析、转换、发射、状态恢复与运行时机制，生成满足虚拟 TPIDR、地址窗口和 syscall 虚拟化契约的最终 A64 指令。Box64、QEMU、Frida、DynamoRIO 与 git 历史中的旧 a64shim 只提供研究和工程参照。
- 每项设计说明职责、生命周期、正确性及性能依据，并对照成熟 DBT 与旧遗产的实际机制、生成代码和完整运行成本。
- 新实现与实验放在 `runtime/executor/rust/`、`guest/xta64/` 或独立验证目录；不恢复旧 a64shim 的模块、接入代码或架构候选。
- 优先构建和验证 arm64。shim 的 x86/x64 前端直接译码 i386/x86_64 并生成 A64，不依赖 Box64 的 dynarec；原版 Box64 只作功能与性能对照，不能冒充 shim 的 x86/x64 能力。
- Direct / Uniform 热路径不做逐访存安全检查（对标 Box64），由地址窗口两端 4 GiB `PROT_NONE` 保护带把 guest 越界访存报告为 SIGSEGV；16 KiB 宿主混合子页 Soft-MMU 路径在索引平坦 4 KiB PTE 表前执行无 `NZCV` 副作用的动态 `WINDOW_SIZE` 边界校验。
- 保留仅限同 PID 的 `process_vm_readv` 源码读取故障回退（16 KiB 宿主按 4 KiB 切块并在驱逐别名槽上回退 `pread`）。
- 同级仓库 `../a64dbt` 只作只读参考，正确性须独立核对。

## 运行能力与依赖

- shim（Cargo crate `shim`，Android 产物 `libasl.executor.so`）承担完整框架运行能力：mimalloc 分配器、zstd 字典压缩、android_logger/log 日志、NDK Binder（`libbinder_ndk` API 29）`IExecutor` 服务端、NDK/Linux 基础 API、Artifact 序列化与持久复用。
- 全局分配器通过 `//bindings/mimalloc` 动态链接独立 `libmimalloc.so`，持久缓存字典压缩通过 `//bindings/zstd` 动态链接独立 `libzstd.so`（macOS/Linux 单测同步走 `.dylib`/`.so`），不限定 Android；日志和 NDK 等确有平台语义的能力才按目标平台配置。架构专属指令族归对应前端，运行时测试通过统一入口组织；不为外观统一增加无职责层级。
- 原生基础 API 优先复用 libc/rustix，NDK API 优先 ndk/ndk-sys；只有缺失的声明才扩展现有 bindgen 或最小 C ABI 声明，不重复生成已有定义。Rust 与 Kotlin 之间的绑定必须保持使用 UniFFI（任何情况下都不得移除 `shim` 层的 UniFFI，UniFFI 包名 `com.github.asl.sys.executor.bindings`、`cdylib_name = "asl.executor"`）；JNA 仅用于经 `//framework/foundation/kotlin`（`com.github.asl.foundation.os` 的 `LibAndroid`、`LibBinderNdk`）直接调用 Android 系统 NDK C 库函数（如 `libandroid.so` 的 `ANativeWindow_*` 与 `libbinder_ndk.so` 的 `AIBinder_*`）。`IExecutor` NDK Binder 服务端由 `contracts/aidl/executor/` 下的唯一 `IExecutor.aidl` 经 `aidl --lang=ndk --min_sdk_version=29` 生成 C++ `BnExecutor`，并通过 `cxx.rs`（`#[cxx::bridge(namespace = "asl::executor")]`）对接 Rust `EndpointState`；对宿主 `ExecutorService` 经 UniFFI 导出 `create_executor_binder`（Kotlin 拿到 `+1` `AIBinder*` 地址后再经 `//framework/foundation/kotlin` 的 `LibBinderNdk.toJavaBinder` 调用 `libbinder_ndk.so` 翻转为 `IBinder`，Go 与 Rust 两侧均不导出手工 JNI 函数）。跨进程 Binder 只传代理引用，不传原生堆指针。
- 源码、操作、解码、发射与恢复层禁止 `unsafe`；原生效果只在 `runtime`。

## DBT 持久缓存

- DBT 持久缓存是 `code_cache/shim/` 下按代追加的共享 `mmap` 表与数据文件（`SHC3`：`meta` + `<代>.table` + `<代>.data`），由 shim 的 Rust 代码直接读写，不经 Kotlin，供同一 App 的 executor 按源码与编译条件无锁零拷贝复用；冷入口支持 `Block::scan` 前置 16 B 前缀快速探测与精确键校验，后台写入用目录 `flock` 串行化并两代分段淘汰。
- `fingerprint.bzl` 的编译器指纹决定磁盘缓存 group：新增或移动发射器相关源码（含 `.rs`、`.S` 与 `dict.zstd`）时，确认它们仍被指纹覆盖；只服务测试的 `tests` 目录、`tests.rs` 文件与 `src/bin` 离线工具（如 `shim_cache_dict.rs`）不进入指纹。

## 验证

- 热路径改动必须有能逐条检查翻译结果并实际执行的设备探针。
- 新增 x64 指令/边界/缺页设备测试统一复用 `src/runtime/tests/x64_fixture` 测试夹具驱动，不重复编写 BRK/保护页脚手架。
