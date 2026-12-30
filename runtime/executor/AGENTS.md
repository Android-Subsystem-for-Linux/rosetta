# runtime/executor 模块约定

本文件覆盖 DBT 执行端域 `runtime/executor/{kotlin,rust}/`（Rust crate `shim`、`libasl.executor.so` 与 `ExecutorService`），与[仓库约定](../../AGENTS.md)及[框架约定](../../framework/AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。`platform/asl` 协议接缝见 [runtime/sentry/AGENTS.md](../sentry/AGENTS.md#platformasl-执行平台)，x86/x64 兼容层见 [guest/xta64/AGENTS.md](../../guest/xta64/AGENTS.md)。

## 架构与设计红线

- 用 Rust 独立实现 A64/x86/x64 分析、转换、发射、状态恢复与运行时；不依赖 Box64 dynarec，不恢复 git 历史中旧 a64shim 代码，同级 `../a64dbt` 仅作只读参考。
- `ExecutorService`（`runtime/executor/kotlin`）零 `runtime/*` 兄弟模块依赖；`shim` 保持平台中立，只认 `/dev/xta64` 公开契约，不识别 `x64emu_t` 或 Wine/Windows 结构。
- Direct / Uniform 热路径靠窗口两端 4 GiB `PROT_NONE` 保护带拦截越界；16 KiB 宿主 Soft-MMU 在索引 624 MiB 平坦 PTE 前做无 `NZCV` 副作用的 `WINDOW_SIZE` 边界校验；保留同 PID `process_vm_readv` 冷取码回退。
- `Code::ARENA_BYTES` 为 **64 MiB** 稀疏 `memfd` L1 代码区（位于 ARM64 ±128 MiB `B` 跳程内，未触碰页不占物理内存）。
- 源码、操作、解码、发射与恢复层**禁止 `unsafe`**；原生效果仅限 `runtime/`。

## 构建、绑定与依赖

- `runtime/executor/rust/BUILD.bazel` 严格分离 `_SHIM_PROD_SRCS` 与 `_SHIM_TEST_SRCS`：生产目标 `asl_executor_so_raw` 零单测输入，`shim_emission` 仅追加 `src/runtime/tests/emission.rs`。
- 全局分配器动态链 `//bindings/mimalloc`（`libmimalloc.so`），缓存字典压缩动态链 `//bindings/zstd`（`libzstd.so`）；`binder_build.rs` 复用 `//tools/rust-build-support` 的 `cxx-build` 脚手架。
- Rust ↔ Kotlin 必须保持 **UniFFI**（`com.github.asl.sys.executor.bindings`，严禁手写 JNI）；`IExecutor` 服务端经 `contracts/aidl/executor/` + `cxx.rs` 对接，UniFFI 导出 `create_executor_binder` 返回 `+1` `AIBinder*`，由 Kotlin `LibBinderNdk.toJavaBinder` 转为 `IBinder`。

## DBT 持久缓存（`SHC3`）与验证

- 持久缓存由 Rust 直接读写 `code_cache/shim/`（`meta` + `<代>.table` + `<代>.data`，不经 Kotlin），后台写入以目录 `flock` 串行并两代淘汰。
- 新增或移动发射器源码（`.rs`/`.S`/`dict.zstd`）时确认仍被 `fingerprint.bzl` 覆盖；测试目录、`tests.rs` 与 `src/bin` 不进指纹。
- 热路径改动必须有真机探针验证；新增 x64 指令/边界/缺页测试统一复用 `src/runtime/tests/x64_fixture`。
