# 宿主加速推理子系统（KServe v2 / Triton）

[文档目录](../../README.md) · [总体架构](../../architecture/overview.md) · [应用数据目录](../../architecture/storage-layout.md) · [安全模型](../../architecture/security.md) · [运行指南](../../guide/running.md)

> 对应代码：`runtime/inference/` · `guest/inference/` · `bindings/onnxruntime/` · `bindings/qnn/` · `bindings/neuropilot/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/internal/hostdev/shm_exporter.go` · `runtime/sentry/go/pkg/sentry/boot/inference.go` · `tests/inference/`

**ASL 为开启 `dev.asl.inference=true` 的容器提供标准 KServe v2（NVIDIA Triton）gRPC 宿主加速推理服务。** 容器内无需安装自定义驱动或定制运行时，直接使用原版 `tritonclient[grpc]` 连接 `/mnt/asl/run/inference/grpc.sock` 即可调用宿主 ONNX Runtime 1.32.0、NNAPI、XNNPACK 与厂商 NPU 扩展，并经通用 `dev.asl.Shm1` 通道通过原生 `/dev/shm` 实现零拷贝张量传输。

## 整体架构

全局共享单例 `InferenceService`（归属可选 `split_inference` 分包，`SharedSingleton`、`idleTimeout = null`）承载单一进程内的 ONNX Runtime 实例与多容器路由；每个启用推理的容器获得完全隔离的 Unix 域套接字与模型目录，互不串扰：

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
    subgraph Inf["InferenceService 单例 Employee（Kotlin + Rust）"]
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
| --- | --- | --- |
| 能力开关 | `dev.asl.inference="true"` | 默认关闭；缺 `split_inference` 时抛出 `FeatureNotInstalledException`；共享网络子容器（`--network container:<id>`）返回 `ErrNotImplemented`；开启后禁止 checkpoint / restore |
| 内部 D-Bus 注解 | `dev.asl.inference.socket` | 由 `EngineService` 注入为 `<dataDir>/run/inference/<hex16>/dbus.sock`，不向容器暴露 |
| 容器可见 gRPC 端点 | `<dataDir>/run/inference/<hex16>/s` → `/mnt/asl/run/inference`（`bind,ro`） | 目录 `0755`、`grpc.sock` `0666`；`docker stop` 清理 `<hex16>/` 并解绑监听器 |
| 容器上下文指南 | `features/inference.erofs` → `/mnt/asl/opt/inference`（只读 EROFS） | 启用 `dev.asl.inference=true` 时按需懒挂，内含 `README.md` 便于容器内代理与开发者发现协议与路径 |
| 容器模型仓库 | `<dataDir>/run/inference/models/<hex16>` → `/mnt/inference/models`（`bind,rw`） | 目录 `0777`；`docker stop && docker start` 保留模型仓，`docker rm` 永久清理 |
| 宿主私有暂存区 | `<codeCacheDir>/inference/staging/<hex16>/` | 仅在含外部权重文件时复制使用，加载完毕即删；`InferenceSession.open` 启动时清扫残留 |

`<hex16>` 取 `SHA-256(containerId)` 前 8 字节的 16 位小写十六进制，与 `graphics` / `tpm` 一致，防止超出 Android `108 B` `sun_path` 上限。`SentryService.executeDriverPlans` 在 `Sentry.boot()` 之前同步调用 `InferenceDriver.onSingletonReady` 完成套接字绑定，消除启动竞态。若 `InferenceService` 被系统 LMK 回收，新实例启动时自动扫描 `<dataDir>/run/inference/<hex16>/s` 重新绑定存活容器，Sentry 侧 `inferenceSession` 重连循环也会自动拉起单例并重新 `Attach()`。

## KServe v2 gRPC 协议面

`runtime/inference/rust` 基于固定版本的 `triton-inference-server/common`（`grpc_service.proto` 与 `model_config.proto`，经 `@protobuf//:protoc` 与 `tonic-prost-build` 生成）实现 `inference.GRPCInferenceService`：

| RPC 类别 | 已实现方法 | 说明 |
| --- | --- | --- |
| 健康与元数据 | `ServerLive`、`ServerReady`、`ServerMetadata`、`ModelReady`、`ModelMetadata`、`ModelConfig` | 无 `config.pbtxt` 时从 ONNX Session I/O 自动推断配置；存在时经 `prost-reflect` 解析 |
| 模型仓库管理 | `RepositoryIndex`、`RepositoryModelLoad`、`RepositoryModelUnload` | 仅接受单段合法模型名，自动选取最高正整数版本目录，支持并发热重载（在途推理经 `Arc<dyn LoadedModel>` 完成） |
| 张量推理 | `ModelInfer`、`ModelStreamInfer` | 支持 `raw_input_contents`、系统共享内存与混合输出；双向流按帧保序执行，经 `error_message` 上报单帧错误而不中断流；`InferTensorContents` 返回 `UNIMPLEMENTED` |
| 系统共享内存 | `SystemSharedMemoryStatus`、`SystemSharedMemoryRegister`、`SystemSharedMemoryUnregister` | 兼容 POSIX `shm_open` 单前导 `/` 键（如 `"/mb_in"`），拒绝 `byte_size == 0` 及跨别名同源重叠写 |
| 暂不支持 | `ModelStatistics`、`CudaSharedMemory*`、`TraceSetting`、`LogSettings` | 明确返回 `UNIMPLEMENTED` |

> [!NOTE]
> **UDS `:authority` 互操作**：原版 C++ `grpc-core`（含 Python `tritonclient[grpc]` 与 `grpcurl`）连接 `unix:///...` 时会将百分号编码路径（如 `mnt%2Fasl%2Frun%2Finference%2Fgrpc.sock`）填入 HTTP/2 `:authority`。仓库通过 `bazel/patches/http_rfc3986_pct_encoded_host.patch` 在 Rust `http` crate 1.6.0 中按 RFC 3986 §3.2.2 补齐 `reg-name` 的合法 `%XX` 校验，确保客体原版 `tritonclient.grpc.InferenceServerClient(url="unix:///mnt/asl/run/inference/grpc.sock")` 零修改可用。

## 通用零拷贝 `/dev/shm`（`dev.asl.Shm1`）与防 `SIGBUS` 设计

容器的 `/dev/shm` 保持原生 gVisor `tmpfs` 不变，对 Python `multiprocessing`、`shm_unlink` 等 POSIX 行为零影响，未启用推理的容器零开销。跨进程零拷贝由通用契约 `contracts/dbus/src/shm.rs` 与 `hostdev.ShmExporter` 承担，与推理业务解耦：

1. **双向 P2P D-Bus 建链**：Sentry 在 `r.Stage()` 获得 `RootMountNamespace` 后拨号 `<hex16>/dbus.sock`（`AuthMode::External`、`0600`），先导出 `dev.asl.Shm1`（`/dev/asl/Shm`），再调用 `dev.asl.Inference1.Attach()` 登记会话。
2. **同步反向交付 FD**：宿主收到 `SystemSharedMemoryRegister` 后调用 `Shm1.Lookup(req_id, clean_key)`。Sentry 以 `O_RDWR | O_NOFOLLOW` 打开 `/dev/shm/<clean_key>`、核验 `S_IFREG`、经 `tmpfs.PrepareHostMemFD` 懒晋升为宿主 `memfd` 并 `F_DUPFD_CLOEXEC`，再同步反向调用 `ShmSink1.Deliver(req_id, dupFD)` 交付 FD 后立即关闭副本并释放 VFS 引用，避开 `godbus` `Export` 返回 `UnixFD` 时的异步写回风险。
3. **防 `SIGBUS` 与内存安全**：
   - `prepareHostMemFD` 仅对真实 `memfd_create` 文件（`rf.memfd == true`）透传宿主机 seal，避免普通 `/dev/shm` 文件把内部哨兵 `F_SEAL_SEAL` 错传给宿主 `memfd`。
   - 宿主 `ShmRegion::from_memfd` 对收到的 `memfd` 施加 `F_SEAL_SHRINK`（容器随后 `ftruncate(0)` 返回 `EPERM`，绝不触发 `SIGBUS`），并以 `memmap2::MmapRaw` 建立原始指针 `MAP_SHARED` 映射消除 Rust 别名 UB；`BOOL` 输入先拷入私有缓冲再校验 `0/1`。
   - 模型加载对 `<models_dir>` 逐层 `O_NOFOLLOW` + `verify_contained` 防逃逸，并将单文件 `.onnx` 完整读入私有内存（外部权重复制至 `staging`），加载后截断或删除源文件不影响活跃会话。

## 后端路由与 EP 生命周期

后端选择按以下优先级确定：

1. `RepositoryModelLoadRequest.parameters["backend"]`
2. `config.pbtxt` 中的 `parameters["backend"]`
3. `config.pbtxt` 中全为 `KIND_CPU` 的 `instance_group`
4. 默认 `auto`：已装且通过硬件探针的高优先级厂商 SPI EP → Android `NNAPI` → `CPU / XNNPACK`

通用厂商插件基础设施由 `runtime/inference/kotlin/api`（位于 `base.apk`，提供 `InferenceBackendProvider` / `PreparedBackend` SPI 与 `VendorBackendSupport`）、`framework/foundation` 的 `DeviceSocInfo` 以及 `ZstdTarExtractor` / `ZstdBundle` SPI 共同提供，使各厂商 NPU 分包保持纯 Kotlin 且零额外自研 `.so`。Rust 侧由 `runtime/inference/rust/src/ep_cache.rs` 统一管理插件 EP 生命周期：

- **注册与前缀**：统一处理插件 EP 完整注册名（如 `"QNNExecutionProvider"`、`"NeuroPilotExecutionProvider"`）、`SessionBuilder::with_devices` 选项前缀（`"<ep_name>."`）与单设备选择；优先匹配 `DeviceType::NPU`，对以 CPU 内存接口呈现的 NeuroPilot 自动回退选取首个匹配设备。
- **EPContext 缓存**：基于 128 位 `xxh3` 的内容寻址二进制缓存落盘于 `<codeCacheDir>/inference/ep_context/<vendor>/<sdkVersion>/<socModel>/<key>.ctx.onnx`，采用原子写入并在失效时自动重编译。
- **启动硬件探针**：进程启动时执行一次性探针——以含常量权重的 4 节点量化 QDQ `UINT8` `MatMul` ONNX 配合 `session.disable_cpu_ep_fallback = "1"` 验证硬件后端能真实初始化，同时覆盖高通 HTP v68–v85 与联发科 NeuroPilot 默认选项及 `compute_light_min_nodes = 16` 门槛，避免 ORT 在 `GetCapability()` 失败时吞错退回未加速 CPU。
- **`OrtEnv` 与 30 s `M_PURGE`**：`ort 2.0.0-rc.15` 进程全局 `CURRENT_ENV` 使用 `OnceLock<Weak<EnvironmentInner>>`，单进程生命周期仅允许构建一次。`OrtEngine` 在互斥锁保护下以进程级 `OnceLock<Environment>` 惰性创建并常驻轻量 `OrtEnv`，模型卸载或容器解绑时立即释放 `ort::session::Session`；连续 30 秒无已加载模型且无在途请求（或收到 `onTrimMemory`）时通过 `dlsym(RTLD_DEFAULT, "mallopt")(M_PURGE, 0)` 归还堆页。

## 分包架构与厂商 NPU 扩展

推理核心与厂商 NPU 后端按可选 Split APK 拆分，单体 APK 通过 `forbidden_monolithic_entries` 审计确保不打包专有厂商 NPU 资产：

| 分包与单体包含 | 资产与原生库 | 加载机制与许可证 |
| --- | --- | --- |
| **`split_inference`**<br/>`include_in_monolithic = True`（纳入 11 模块 AAB 与单包 APK） | `libasl.inference.so`、`libonnxruntime.so`（1.32.0，16 KiB `PT_LOAD`，API 29 审计）、`lib/arm64-v8a/libasl.erofs.features.inference.so`（懒挂至 `/mnt/asl/opt/inference/README.md`） | `InferenceService` 与 `InferenceDriver` SPI；许可证位于 `assets/licenses/inference/{onnxruntime,triton-common}-LICENSE.txt`（MIT + BSD-3-Clause） |
| **`split_inference_qnn`**<br/>`include_in_monolithic = False`（仅 AAB 与独立 Split） | 11 个 16 KB 宿主 `.so`（`libonnxruntime_providers_qnn.so` 2.9.0、`libQnn{Htp,HtpPrepare,System}.so` 与 7 个 `libQnnHtpV{68,69,73,75,79,81,85}Stub.so` 2.53.0）；7 个 Hexagon ELF32 Skel 固实压缩包 `assets/inference/qnn/skel.tar.zst`（127.72 MiB → **16.91 MiB**，`-19 --long=25`，`ZIP_STORED`） | `QnnBackendProvider`（`priority = 100`）与 `QnnZstdBundle` SPI；`app/base` 聚合 `libcdsprpc.so` `uses-native-library`（18 符号闭包审计）；MIT + Qualcomm AI Stack License（`assets/licenses/inference/qnn/`） |
| **`split_inference_neuropilot`**<br/>`include_in_monolithic = False`（仅 AAB 与独立 Split） | 官方 `onnxruntime-ep-neuropilot` v0.4.0 双 `.so`（`libonnxruntime_providers_neuropilot.so` 2.43 MB、`libneuron_op_capability.so` 1.73 MB，均过 16 KB / API 29 审计） | `NeuroPilotBackendProvider`（`priority = 90`）SPI；`app/base` 聚合 `libneuronusdk_adapter.mtk.so` `uses-native-library`；MIT License（`assets/licenses/inference/neuropilot/MIT-LICENSE.txt`） |

- **QNN `ZstdBundle` 按需解压与 `:supervisor` 孤儿回收**：仅在高通设备启用推理时，由 `QnnBackendProvider.prepare()` 经 `ZstdBundles.ensureReady(QnnZstdBundle.Spec, context)` 将 Skel 原子解压至 `<noBackupFilesDir>/zstd-bundles/qnn/2.53.0/` 并设置 `ADSP_LIBRARY_PATH`，随后由 `libQnnHtp.so` 经 FastRPC 探测硬件并自选匹配 Stub / Skel。动态安装 Split 免重启生效，分包卸载后由 `:supervisor` 启动时的 `ZstdBundle` 孤儿清理自动回收目录。
- **NeuroPilot `TMPDIR` 与 `NEURON_FLAG_USE_FP16`**：探测 `libneuronusdk_adapter.mtk.so` 后预加载 `libneuron_op_capability.so`，仅在 `TMPDIR` 未设或为空时补设为 `context.cacheDir` 供 EPContext 临时 `.dla` 写入。默认以 `options = emptyMap()` 沿用上游 `NEURON_FLAG_USE_FP16=0`（原生卸载 INT8 / UINT8 / QDQ 与 FP16 模型）；如需将 FP32 模型放宽至 FP16 卸载到 NPU，由调用方在 `RepositoryModelLoadRequest.parameters` 中显式传入 `NEURON_FLAG_USE_FP16=1`。
- **AGPL-3.0 §7 链接例外**：与高通 QNN、联发科 NeuroPilot 等专有硬件加速运行库的链接与组合分发适用 [AGPL-3.0 §7 链接例外](../../../LICENSE-EXCEPTION)。

## 验证入口

```sh
# 宿主单测与构建期分包 / ELF 审计门禁
bazel test //bindings/{zstd,qnn,neuropilot}/... //framework/foundation/... //runtime/inference/... \
  //runtime/sentry/go/pkg/sentry/boot:boot_qemu_test //tests/inference:rootfs_import_smoke_test \
  //app:rosetta_{debug,release}_split_inference_{qnn,neuropilot}_audit_test \
  //app:rosetta_{debug,release}_{,aab_}audit_test

# 真机安装 Split APK 并运行端到端套件
bazel run --config=rbe_run //tests/device -- install --serial <SERIAL> --splits \
  --features=inference,inference_qnn,inference_neuropilot,devtools
bazel run --config=rbe_run //tests/device -- inference --serial <SERIAL>
```

真机端到端套件自动构建含原版 `tritonclient[grpc]` 与 MobileNetV2 FP32 / INT8 的 ARM64 rootfs，覆盖以下验收项：

- **张量与流式协议**：`raw` 推理、`/dev/shm` 先注册后写与先写后注册、`ModelStreamInfer` 双向流式保序及单帧错误恢复。
- **安全与隔离**：路径逃逸拦截、`ftruncate(0)` 防 `SIGBUS`、双容器并发隔离、共享网络子容器拒绝、原生 `/dev/shm` `multiprocessing` 兼容性。
- **生命周期与稳定性**：`stop` / `start` / `rm` 模型仓持久化与清理、反复加载卸载的 FD 与 PSS 稳定性；附加 `--expect-missing-split` 可验证缺包时的 `FeatureNotInstalledException`。

> [!NOTE]
> **已测硬件状态（高通 SM4375，骁龙 4 Gen 1 / Hexagon v66 cDSP，Android 14）**：
> - 已验证 `split_inference`、`split_inference_qnn` 与 `split_inference_neuropilot` 联合安装，全量 E2E、压测与隔离用例通过。
> - 验证路径覆盖双厂商 SPI 发现、`NeuroPilotBackendProvider` 检出缺少 `libneuronusdk_adapter.mtk.so` 后平稳跳过，以及 `QnnBackendProvider` 按需解包 7 个 Skel 至 `no_backup/zstd-bundles/qnn/2.53.0/` 并在探针检出无 HTP v68+ 后干净回退至 `BACKEND_NNAPI` / `BACKEND_CPU`。
> - 真实 `BACKEND_QNN` HTP 加速、`BACKEND_NEUROPILOT` 加速及 EPContext 缓存基准待在骁龙 8 Gen 1+（HTP v68+）与联发科天玑真机上补测。
