# runtime/inference 模块约定

本文件覆盖宿主硬件加速推理扩展（`runtime/inference/rust/`、`runtime/inference/kotlin/{api,core}/`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。`onnxruntime` 原生绑定见 [bindings/AGENTS.md](../../bindings/AGENTS.md)，架构设计见 [docs/subsystems/inference/overview.md](../../docs/subsystems/inference/overview.md)。

## 模块边界

- `runtime/inference/kotlin/api`（包 `com.github.asl.sys.inference.backend`，打入 `base.apk` 的 `_APP_BASE_CODE_DEPS`）仅暴露极薄的厂商后端 SPI 契约（`InferenceBackendProvider`、`PreparedBackend`），零运行时逻辑、零 `runtime/core/kotlin` 或 `app/` 依赖，供后续独立厂商分包实现并由 `ApkServiceLoader` 发现。
- `runtime/inference/kotlin/core`（包 `com.github.asl.sys.inference`，归属可选 `split_inference` 分包，同包打包 `libasl.inference.so`、`libonnxruntime.so` 与 MIT/BSD-3-Clause 许可证）只依赖 `//framework/{foundation/kotlin,binder/runtime,process/runtime}`、`//contracts/parcel/process`、`//runtime/core/kotlin:driver_api` 与 `//runtime/inference/kotlin/api`，注册全局按需单例 `RoleKey("inference")`（`InferenceRole`，`SharedSingleton`、`idleTimeout = null`）与 `ContainerDriver`（`InferenceDriver`），**不依赖** `//runtime/core/kotlin` 完整实现或 `//app`。未安装 `split_inference` 时请求 `dev.asl.inference=true` 直接抛出 `FeatureNotInstalledException`。
- `runtime/inference/rust`（Rust，`libasl.inference.so`）消费 `//framework/dbus`、`//contracts/dbus` 与 `//tools/rust-build-support:rust_build_support_tonic`（从 `@triton_common` 生成 KServe v2 `tonic` 服务端与 `prost-reflect` 描述符集），通过 `ort 2.0.0-rc.15`（`load-dynamic`）动态加载 `libonnxruntime.so`（1.32.0），并使用同步 UniFFI 0.33（内部 2 线程 Tokio 运行时承载多容器 gRPC 与 P2P D-Bus）向 Kotlin 暴露 `NativeInferenceServer`。

## 关键不变量

- **单进程单 `OrtEnv` 约束**：`ort 2.0.0-rc.15` 内部 `CURRENT_ENV` 为进程级 `OnceLock<Weak<EnvironmentInner>>`，仅允许调用一次 `EnvironmentBuilder::build()`。`OrtEngine::ensure_env()` 必须在互斥锁下惰性初始化并常驻轻量 `Environment`；空闲与内存紧张时释放 `ort::session::Session` 并经 `dlsym(RTLD_DEFAULT, "mallopt")(M_PURGE, 0)` 归还堆页（保持零手写 `extern "C"` 块以通过 `no_handwritten_c_ffi`）。
- **幂等绑定与 LMK 自愈**：`InferenceServer::bind_container` 必须持 `bind_mu` 先查 `containers` 再建套接字，防止冷启时 `InferenceSession.open` 的存活目录扫描与 `InferenceDriver.onSingletonReady` 重复绑定误删 `dbus.sock` 或 `grpc.sock`。
- **防 `SIGBUS` 与零别名 UB**：所有容器 `/dev/shm` 共享内存必须经通用 P2P D-Bus `dev.asl.Shm1.Lookup` → `ShmSink1.Deliver` 取得宿主 `memfd`，施加 `F_SEAL_SHRINK` 后以 `memmap2::MmapRaw` 映射（严禁使用 `MmapMut` 构造整段 `&[u8]` 或写回别名）；`BOOL` 共享内存输入必须先拷贝出共享页再校验 `0/1`；模型加载必须逐层 `O_NOFOLLOW` 并读入宿主私有内存或 `<codeCacheDir>/inference/staging/<hex16>/` 后关闭容器 FD。
- **独立厂商包隔离**：基础包 `split_inference` 允许进入单体 APK（`include_in_monolithic = True`）；后续厂商 NPU 闭源驱动分包（`split_inference_qnn`、`split_inference_neuropilot`）必须保持 `include_in_monolithic = False`，绝不污染单体包体积或开源许可证边界。
