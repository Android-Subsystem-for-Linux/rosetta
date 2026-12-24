# 宿主加速推理子系统（KServe v2 / Triton）

[文档目录](../../README.md) · [总体架构](../../architecture/overview.md) · [应用数据目录](../../architecture/storage-layout.md) · [安全模型](../../architecture/security.md) · [运行指南](../../guide/running.md)

> 对应代码：`runtime/inference/` · `guest/inference/` · `bindings/onnxruntime/` · `bindings/qnn/` · `bindings/neuropilot/` · `contracts/dbus/` · `runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev/shm_exporter.go` · `runtime/core/go/sentry/pkg/sentry/boot/inference.go` · `tests/inference/`

**ASL 为开启 `dev.asl.inference=true` 的容器提供基于标准 KServe v2（NVIDIA Triton）gRPC 协议的宿主原生加速推理服务：容器内无需安装自定义驱动或定制运行时，直接使用原版 `tritonclient[grpc]` 连接 `/mnt/asl/run/inference/grpc.sock`，即可通过宿主 `InferenceRole`（ONNX Runtime 1.32.0 + NNAPI / CPU XNNPACK 及独立厂商 NPU SPI 分包如 `split_inference_qnn`、`split_inference_neuropilot`）执行推理，并借助通用 `dev.asl.Shm1` P2P D-Bus 通道实现基于容器原生 `tmpfs` `/dev/shm` 的零拷贝张量传输。**

## 整体架构

全局共享单例 `InferenceRole`（归属可选 `split_inference` 分包，`SharedSingleton`、`idleTimeout = null`）承载单一进程内的 ONNX Runtime 实例与多容器路由；每个启用推理的容器获得完全隔离的 Unix 域套接字与模型目录，互不串扰：

```mermaid
flowchart LR
    subgraph Guest["容器进程（标准 Linux）"]
        Client["原版 tritonclient[grpc]<br/>unix:///mnt/asl/run/inference/grpc.sock"]
        Shm["容器原生 tmpfs<br/>/dev/shm/&lt;key&gt;"]
        Models["容器可写模型仓<br/>/mnt/inference/models/"]
    end
    subgraph Sentry["Sentry Employee（Go）"]
        Exp["hostdev.ShmExporter<br/>dev.asl.Shm1.Lookup"]
        Tmpfs["gVisor tmpfs<br/>PrepareHostMemFD"]
    end
    subgraph Inf["InferenceRole 单例 Employee（Kotlin + Rust）"]
        Grpc["tonic KServe v2 gRPC<br/>run/inference/&lt;hex16&gt;/s/grpc.sock (0666)"]
        Dbus["P2P D-Bus 桥<br/>run/inference/&lt;hex16&gt;/dbus.sock (0600)<br/>Inference1.Attach · ShmSink1.Deliver"]
        ShmReg["ShmRegion<br/>F_SEAL_SHRINK + MmapRaw"]
        Repo["repo.rs<br/>O_NOFOLLOW + 私有拷贝 staging"]
        Ort["OrtEngine（ort 2.0.0-rc.15）<br/>libonnxruntime.so 1.32.0 + 厂商 SPI"]
    end

    Client -->|KServe v2 gRPC| Grpc
    Grpc --> Repo
    Repo -->|只读复制| Models
    Grpc -->|Shm1.Lookup| Dbus
    Dbus <-->|双向 P2P D-Bus| Exp
    Exp --> Tmpfs
    Tmpfs -.->|共享物理页| Shm
    Exp -->|ShmSink1.Deliver memfd| Dbus
    Dbus --> ShmReg
    ShmReg -->|零拷贝指针| Ort
    Grpc --> Ort
```

## OCI 注解、目录隔离与生命周期

| 项目 | 路径 / 注解 | 权限与生命周期 |
|---|---|---|
| 能力开关 | `dev.asl.inference="true"` | 默认关闭；未装 `split_inference` 时抛出 `FeatureNotInstalledException`；共享网络子容器（`--network container:<id>`）由 `errdefs.ErrNotImplemented` 拒绝；开启后禁止 checkpoint/restore |
| 内部 D-Bus 注解 | `dev.asl.inference.socket` | 由 `EngineRole` 自动注入为 `<dataDir>/run/inference/<hex16>/dbus.sock`，不向容器暴露 |
| 容器可见 gRPC 端点 | `<dataDir>/run/inference/<hex16>/s` → `/mnt/asl/run/inference`（`bind,ro`） | 目录 `0755`、`grpc.sock` `0666`；`docker stop` 清理 `<hex16>/` 并解绑监听器 |
| 容器上下文指南 | `features/inference.erofs.zst` → `/mnt/asl/opt/inference`（只读 EROFS） | 启用 `dev.asl.inference=true` 时按需懒挂，包含 `README.md`，方便容器内 LLM 代理与开发者发现接入协议、路径与约束 |
| 容器模型仓库 | `<dataDir>/run/inference/models/<hex16>` → `/mnt/inference/models`（`bind,rw`） | 目录 `0777`；`docker stop && docker start` 保留模型仓，`docker rm` 永久清理 |
| 宿主私有暂存区 | `<codeCacheDir>/inference/staging/<hex16>/` | 仅在含外部权重文件时复制使用，模型加载完毕立即删除；`InferenceSession.open` 启动时清扫残留 |

`<hex16>` 取 `SHA-256(containerId)` 前 8 字节的 16 位小写十六进制（与 `display`/`tpm` 一致，防止超出 Android `108 B` `sun_path` 上限）。`SentryRole.executeDriverPlans` 在 `Sentry.boot()` 之前同步调用 `InferenceDriver.onSingletonReady` 完成套接字绑定，避免容器启动与客户端连接竞态；若 `InferenceRole` 被 Android LMK 回收，新实例启动时自动扫描 `<dataDir>/run/inference/<hex16>/s` 重新绑定存活容器，同时 Sentry 侧 `inferenceSession` 重连循环自动拉起单例并重新 `Attach()`。

## KServe v2 gRPC 协议面

`runtime/inference/rust` 直接基于固定版本的 `triton-inference-server/common`（`grpc_service.proto` 与 `model_config.proto`，经 `@protobuf//:protoc` 与 `tonic-prost-build` 生成）实现 `inference.GRPCInferenceService`：

| RPC 类别 | 已实现方法 | 说明 |
|---|---|---|
| 健康与元数据 | `ServerLive`、`ServerReady`、`ServerMetadata`、`ModelReady`、`ModelMetadata`、`ModelConfig` | 无 `config.pbtxt` 时自动从 ONNX Session I/O 推断配置；存在 `config.pbtxt` 时经 `prost-reflect` 解析 |
| 模型仓库管理 | `RepositoryIndex`、`RepositoryModelLoad`、`RepositoryModelUnload` | 仅支持单段合法模型名，自动选择最高正整数版本目录，支持并发热重载（在途推理经 `Arc<dyn LoadedModel>` 安全完成） |
| 张量推理 | `ModelInfer`、`ModelStreamInfer` | 支持 `raw_input_contents`（对齐与紧凑模式）、系统共享内存与混合输出；双向流式 `ModelStreamInfer` 按帧保序执行并通过 `ModelStreamInferResponse.error_message` 上报单帧错误而不中断流；`InferTensorContents` 显式返回 `UNIMPLEMENTED` |
| 系统共享内存 | `SystemSharedMemoryStatus`、`SystemSharedMemoryRegister`、`SystemSharedMemoryUnregister` | 兼容 POSIX `shm_open` 单前导 `/` 键（如 `"/mb_in"`），拒绝 `byte_size == 0` 及跨别名同源重叠写 |
| 暂不支持 | `ModelStatistics`、`CudaSharedMemory*`、`TraceSetting`、`LogSettings` | 明确返回 `UNIMPLEMENTED` |

> **UDS `:authority` 互操作说明**：原版 C++ `grpc-core`（含 Python `tritonclient[grpc]` 与 `grpcurl`）连接 `unix:///...` 时会将百分号编码的路径（如 `mnt%2Fasl%2Frun%2Finference%2Fgrpc.sock`）填入 HTTP/2 `:authority`，这是 RFC 3986 §3.2.2 合法的 `pct-encoded reg-name`，但上游 Rust `http` crate 1.6.0 仍拒绝主机名中的 `%`（`hyperium/http#528` / `#836`）导致 `RST_STREAM(PROTOCOL_ERROR)`。仓库通过 `bazel/patches/http_rfc3986_pct_encoded_host.patch` 在 `http` crate 中严格按 RFC 3986 §3.2.2 补齐 `reg-name` 的合法 `%XX` 校验（不篡改请求头，也不放行非 RFC 的 `unix:///`、裸 `/` 或端口段 `%`），确保客体侧原版 `tritonclient.grpc.InferenceServerClient(url="unix:///mnt/asl/run/inference/grpc.sock")` 零参数修改开箱即用。

## 通用零拷贝 `/dev/shm`（`dev.asl.Shm1`）与防 `SIGBUS` 设计

容器的 `/dev/shm` 保持原生 gVisor `tmpfs` 不变（Python `multiprocessing`、`shm_unlink` 等标准 POSIX 行为零影响，未启用推理的容器完全零开销）。跨进程零拷贝由通用契约 `contracts/dbus/src/shm.rs` 与 `hostdev.ShmExporter` 承担，不与推理业务耦合：

1. **双向 P2P D-Bus 建链**：Sentry 在 `r.Stage()` 获得 `RootMountNamespace` 后拨号 `<hex16>/dbus.sock`（`AuthMode::External`、`0600`），先导出 `dev.asl.Shm1`（`/dev/asl/Shm`），再调用 `dev.asl.Inference1.Attach()` 登记会话。
2. **同步反向交付 FD**：宿主收到 `SystemSharedMemoryRegister(name, key, offset, byte_size)` 后，调用 `Shm1.Lookup(req_id, clean_key)`；Sentry `hostdev.ShmExporter` 以 `O_RDWR | O_NOFOLLOW` 打开容器 `/dev/shm/<clean_key>`、验证 `S_IFREG`、经 `tmpfs.PrepareHostMemFD` 懒晋升为宿主 `memfd`、执行 `F_DUPFD_CLOEXEC`，并同步反向调用 `ShmSink1.Deliver(req_id, dupFD)` 交付 FD，随后立即关闭副本并释放 VFS 引用（绕开 `godbus` `Export` 返回 `UnixFD` 的异步写回 UAF 与泄漏问题）。
3. **防 `SIGBUS` 与无 UB 映射**：
   - `3rdparty/gvisor/pkg/sentry/fsimpl/tmpfs/regular_file.go` 的 `prepareHostMemFD` 仅对真实 `memfd_create` 文件（`rf.memfd == true`）透传宿主机 seal，避免普通 `/dev/shm` 文件把内部哨兵 `F_SEAL_SEAL` 错传给宿主 `memfd`。
   - 宿主 `ShmRegion::from_memfd` 对收到的 `memfd` 施加 `F_SEAL_SHRINK`（容器随后调用 `ftruncate(0)` 返回 `EPERM`，绝不触发 `SIGBUS`），并使用 `memmap2::MmapRaw` 建立只持原始指针的 `MAP_SHARED` 映射（避免 `MmapMut` 构造整段 `&[u8]` 导致 Rust 别名 UB）；`BOOL` 共享内存输入先拷贝到私有缓冲区再校验 `0/1`。
   - 模型加载阶段对 `<models_dir>` 逐层 `O_NOFOLLOW` + `verify_contained` 防逃逸，并将单文件 `.onnx` 完整读入私有内存（含外部权重时复制到 `<codeCacheDir>/inference/staging`），容器加载后截断或删除 `model.onnx` 不影响已加载会话。

## 后端路由、内存生命周期与分包边界

- **路由优先级**：`RepositoryModelLoadRequest.parameters["backend"]` → `config.pbtxt` `parameters["backend"]` → `config.pbtxt` 全 `KIND_CPU` `instance_group` → 默认 `auto`（已装且通过硬件探针的高优先级厂商 SPI EP → Android `NNAPI` → `CPU/XNNPACK`）。
- **可复用厂商插件 EP 基建（`ep_cache.rs` + `VendorBackendSupport` + `ZstdBundle` / `NativeLibraryLoader`）**：
  - `runtime/inference/kotlin/api`（位于 `base.apk`）同时提供 SPI 接口（`InferenceBackendProvider` / `PreparedBackend`）与通用 `VendorBackendSupport`（按 Split APK `anchorClass` 定位与预加载 `.so`、公开系统库探测与版本化 EPContext 目录管理）；SoC 型号与路径段净化下沉至 `framework/foundation` 的 `DeviceSocInfo`，固实 `--long` `.tar.zst` 原子只读（`0o400`）启动期自动解压由 `ZstdTarExtractor` + `ZstdBundle` SPI / `ZstdBundles`（`ZstdBundleStartupTasks` 驱动）提供，运行期库加载由完全解耦的 `NativeLibraryLoader`（惰性 `SoLoader 0.13.0` + `DirectorySoSource`）承担，令各厂商分包保持纯 Kotlin 零额外自研 `.so`。
  - `runtime/inference/rust/src/ep_cache.rs` 统一处理插件 EP 的注册名（必须传完整 `ep_name`，如 `"QNNExecutionProvider"` / `"NeuroPilotExecutionProvider"`）、`SessionBuilder::with_devices` 选项前缀（`"<ep_name>."`）、单设备选择（优先 `DeviceType::NPU`，对以 CPU 内存接口呈现的 NeuroPilot 自动回退选取首个匹配设备）、基于 128 位 `xxh3` 的内容寻址 EPContext 二进制缓存（`<codeCacheDir>/inference/ep_context/<vendor>/<sdkVersion>/<socModel>/<key>.ctx.onnx`，原子落盘并在失效时自动重编译），以及**进程启动一次性硬件探针**（以 4 节点量化 QDQ `UINT8` `MatMul` ONNX 含常量权重 + `session.disable_cpu_ep_fallback = "1"` 验证硬件后端能真正初始化，同时覆盖高通 HTP v68–v85 及联发科 NeuroPilot 默认选项与 `compute_light_min_nodes = 16` 门槛，避免 ORT 在 `GetCapability()` 失败时吞错并静默退回未加速 CPU）。
- **`ort 2.0.0-rc.15` `OrtEnv` 生命周期**：`ort 2.0.0-rc.15` 的进程全局 `CURRENT_ENV` 使用 `OnceLock<Weak<EnvironmentInner>>`，同一进程生命周期内仅允许调用一次 `EnvironmentBuilder::build()`。因此 `OrtEngine` 在互斥锁保护下以进程级 `OnceLock<Environment>` 惰性创建并常驻轻量 `OrtEnv`，在模型卸载与容器解绑时立即释放重量级 `ort::session::Session`，并在连续 30 秒无已加载模型且无在途请求（或收到 Android `onTrimMemory`）时通过 `dlsym(RTLD_DEFAULT, "mallopt")(M_PURGE, 0)` 归还堆页。
- **分包与许可证**（与高通 QNN、联发科 NeuroPilot 等专有硬件加速运行库的链接与组合分发适用 [AGPL-3.0 §7 链接例外](../../../LICENSE-EXCEPTION)）：
  - `split_inference`（`include_in_monolithic = True`，纳入 11 模块 AAB 与单包 APK）：打包 `libasl.inference.so`、`libonnxruntime.so`（Maven Central `onnxruntime-android:1.32.0`，16 KiB `PT_LOAD`，API 29 零多余外部依赖）、`assets/features/inference.erofs.zst`（容器内懒挂至 `/mnt/asl/opt/inference/README.md` 的只读指南）、`InferenceRole` / `InferenceDriver` SPI 以及 `assets/licenses/inference/{onnxruntime-LICENSE.txt,triton-common-LICENSE.txt}`（MIT + BSD-3-Clause）。
  - `split_inference_qnn`（`include_in_monolithic = False`，仅进入 11 模块 AAB 与独立 Split APK，由单体 APK 审计 `forbidden_monolithic_entries` 与分包 `forbidden_entries` 分别保证单体包不带入该分包资产且分包 `lib/` 归零）：打包纯 Kotlin `QnnZstdBundle`（`@AutoService(ZstdBundle::class)`）与 `QnnBackendProvider`（`@AutoService(InferenceBackendProvider::class)`、`priority = 100`）、单一固实压缩包 `assets/inference/qnn/qnn.tar.zst`（将 11 个经 `android_elf_audit` 审计的 16 KB ARM64 `.so`——`libonnxruntime_providers_qnn.so`（2.9.0，MIT）、`libQnnHtp.so`、`libQnnHtpPrepare.so`、`libQnnSystem.so` 与 7 个 `libQnnHtpV{68,69,73,75,79,81,85}Stub.so`（2.53.0，`vendor_native_stub` 审计 18 符号 `libcdsprpc.so` 闭包），106.61 MiB——与 7 个 Hexagon ELF32 Skel（127.72 MiB）合并以 `-19 --long=25` 压为 **47.50 MiB**，`ZIP_STORED`；仅在高通设备上经 `ZstdBundleStartupTasks` 在启动完成前原子以 `0o400` 只读解压至 `<noBackupFilesDir>/zstd-bundles/qnn/2.53.0-ort2.9.0/`，使用侧直接读取就绪目录设置 `ADSP_LIBRARY_PATH` 并通过 `NativeLibraryLoader.load(...)` 加载核心库，交由 `libQnnHtp.so` 经 FastRPC 探测硬件并自选匹配 Stub/Skel），以及 `assets/licenses/inference/qnn/{LICENSE.pdf,NOTICE.txt}`（Qualcomm AI Stack License）；`app/base` 通过 `qnn_native_libs_manifest` 聚合 `<uses-native-library android:name="libcdsprpc.so" android:required="false"/>`。
  - `split_inference_neuropilot`（`include_in_monolithic = False`，仅进入 11 模块 AAB 与独立 Split APK）：打包纯 Kotlin `NeuroPilotBackendProvider`（`@AutoService`、`priority = 90`）、官方 `onnxruntime-ep-neuropilot` v0.4.0 预编译双 `.so`（`libonnxruntime_providers_neuropilot.so` 2.43 MB + `libneuron_op_capability.so` 1.73 MB，均经 16 KB / API 29 ELF 与导出符号审计）及 `assets/licenses/inference/neuropilot/MIT-LICENSE.txt`。遵循上游官方接线：探测 `libneuronusdk_adapter.mtk.so` 后预加载 `libneuron_op_capability.so`、仅在未设或为空 `TMPDIR` 时补设为 `context.cacheDir`（供上游 EPContext 临时 `.dla` 写入）、以 `options = emptyMap()` 沿用上游默认行为并启用标准 ORT EPContext 缓存（注意：上游默认 `NEURON_FLAG_USE_FP16=0`，原生卸载量化 INT8/UINT8/QDQ 与 FP16 模型；若需将 FP32 模型放宽至 FP16 卸载到 NPU，由调用方在 `RepositoryModelLoadRequest.parameters` 显式传 `NEURON_FLAG_USE_FP16=1`）；`app/base` 通过 `neuropilot_native_libs_manifest` 聚合 `<uses-native-library android:name="libneuronusdk_adapter.mtk.so" android:required="false"/>`。

## 验证入口

- 宿主 Rust / Go / Kotlin 单测与门禁：`//bindings/{zstd,qnn,neuropilot}/...`、`//framework/foundation/...`、`//runtime/inference/...`、`//runtime/core/go/sentry/pkg/sentry/boot:boot_qemu_test`、`//tests/inference:rootfs_import_smoke_test`、`//app:rosetta_{debug,release}_split_inference_{qnn,neuropilot}_audit_test` 与 `//app:rosetta_{debug,release}_{,aab_}audit_test`。
- 真机端到端套件：`bazel run --config=rbe_run //tests/device -- install --serial <SERIAL> --splits --features=inference,inference_qnn,inference_neuropilot,devtools` 后运行 `bazel run --config=rbe_run //tests/device -- inference --serial <SERIAL>`（自动构建含原版 `tritonclient[grpc]` 与 MobileNetV2 FP32/INT8 的 ARM64 rootfs，验证 `raw`、`/dev/shm` 先注册后写/先写后注册、`ModelStreamInfer` 双向流式与单帧错误恢复、安全逃逸与 `ftruncate(0)`、双容器并发隔离、`stop/start/rm` 持久化与清理、子容器拒绝、原生 `/dev/shm` `multiprocessing` 及反复加载卸载 FD/PSS 稳定性；加 `--expect-missing-split` 可验证缺包时的 `FeatureNotInstalledException`）。
- **已测硬件说明**：已在高通 SM4375（骁龙 4 Gen 1，`holi` 平台 Hexagon v66 cDSP，**无 HTP v68+ / NeuroPilot 硬件**，Android 14）上验证 `split_inference` + `split_inference_qnn` + `split_inference_neuropilot` 联合安装、`ApkServiceLoader` 双厂商 SPI 发现、`NeuroPilotBackendProvider` 检出无 `libneuronusdk_adapter.mtk.so` 后平稳跳过、`QnnZstdBundle` 在启动期将全部 18 个库以 `0o400` 只读原子解包至 `no_backup/zstd-bundles/qnn/2.53.0-ort2.9.0/`，`QnnBackendProvider` 直接经 `NativeLibraryLoader`（惰性 `SoLoader 0.13.0`，`flags=16392`，`files/` 无 `lib-main` 产生）加载核心库 / 注册 `QnnEpFactory`（`devices=["NPU:Qualcomm"]`）并在首次探针检出硬件不可用后干净回退到 `BACKEND_NNAPI` / `BACKEND_CPU` 且全部 E2E/压测/隔离用例通过；真实 `BACKEND_QNN` HTP 加速与 `BACKEND_NEUROPILOT` 加速及 EPContext 缓存基准分别待在骁龙 8 Gen 1+（HTP v68+）与联发科天玑真机上补测。
