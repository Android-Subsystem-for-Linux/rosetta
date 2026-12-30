# 宿主加速推理子系统（KServe v2 / Triton）

[文档目录](../../README.md) · [服务、进程树与管理链](../process/architecture.md) · [P2P D-Bus 契约](../ipc/native-bindings.md) · [应用数据目录](../../architecture/storage-layout.md) · [验收结果](../../results/acceptance.md)

> 对应代码：`runtime/inference/` · `guest/inference/` · `bindings/bhook/` · `bindings/onnxruntime/` · `bindings/qnn/` · `bindings/neuropilot/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/internal/hostdev/shm_exporter.go` · `runtime/sentry/go/pkg/sentry/boot/inference.go` · `tests/inference/`

**ASL 为开启 `dev.asl.inference=true` 的容器提供标准 KServe v2（NVIDIA Triton）gRPC 宿主加速推理服务（归属可选 `split_inference` 及厂商 NPU 分包）。** 容器内无需定制驱动或运行时，直接使用原版 `tritonclient[grpc]` 连接 `/mnt/asl/run/inference/grpc.sock` 即可调用宿主 ONNX Runtime 1.32.0、NNAPI、XNNPACK 与厂商 NPU 扩展，并经通用 `dev.asl.Shm1` 通道通过原生 `/dev/shm` 实现零拷贝张量传输。

## 整体架构

```mermaid
flowchart LR
    subgraph Guest["容器进程（标准 Linux）"]
        Client["原版 tritonclient[grpc] · unix:///mnt/asl/run/inference/grpc.sock"]
        Shm["容器原生 tmpfs · /dev/shm/{key}"]
        Models["容器可写模型仓 · /mnt/inference/models/"]
    end
    subgraph Sentry["Sentry Employee（Go）"]
        Exp["hostdev.ShmExporter（dev.asl.Shm1.Lookup）"]
        Tmpfs["gVisor tmpfs（PrepareHostMemFD）"]
    end
    subgraph Inf["InferenceService（SharedSingleton · Kotlin + Rust）"]
        Grpc["tonic KServe v2 gRPC（run/inference/{hex16}/s/grpc.sock）"]
        Dbus["P2P D-Bus 桥（Inference1.Attach · ShmSink1.Deliver）"]
        ShmReg["ShmRegion（F_SEAL_SHRINK + MmapRaw）"]
        Repo["repo.rs（O_NOFOLLOW + 私有拷贝 staging）"]
        Ort["OrtEngine（ort 2.0.0-rc.15 · libonnxruntime.so 1.32.0 + 厂商 SPI）"]
    end

    Client -->|"KServe v2 gRPC"| Grpc
    Grpc --> Repo
    Repo -->|"只读复制"| Models
    Grpc -->|"Shm1.Lookup"| Dbus
    Dbus <-->|"双向 P2P D-Bus"| Exp
    Exp --> Tmpfs
    Tmpfs -.->|"共享物理页"| Shm
    Exp -->|"ShmSink1.Deliver memfd"| Dbus
    Dbus --> ShmReg
    ShmReg -->|"零拷贝指针"| Ort
    Grpc --> Ort
```

- **全局单例 + 每容器完全隔离**：`InferenceService` 共享进程内单一 `OrtEnv` 与模型路由，同时为每个启用推理的容器派生独立 `{hex16}`（`SHA-256(containerId)` 前 16 位）目录，隔离 gRPC 套接字、P2P D-Bus 通道与可写模型仓，互不串扰。
- **启动无竞态与 LMK 自愈**：`SentryService.executeDriverPlans` 在 `Sentry.boot()` 之前同步调用 `InferenceDriver.onSingletonReady` 完成套接字绑定；若 `InferenceService` 被系统 LMK 回收，新实例启动自动扫描 `{dataDir}/run/inference/{hex16}/s` 重新绑定存活容器，Sentry 侧重连循环亦自动拉起单例并重新 `Attach()`。
- **通用 `/dev/shm` 零拷贝与插件化 NPU**：零拷贝机制沉淀在通用 `dev.asl.Shm1` / `hostdev.ShmExporter`，与推理业务解耦；高通 QNN 与联发科 NeuroPilot 作为纯 Kotlin SPI 分包按需加载，不侵入基础运行时。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[运行指南](../../guide/running.md#容器能力开关devasl-标签)，模型暂存与编译缓存目录布局见[应用数据目录](../../architecture/storage-layout.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签与注解** | `dev.asl.inference="true"` 开启推理；内部注解 `dev.asl.inference.socket` 由 `EngineService` 注入为 `{dataDir}/run/inference/{hex16}/dbus.sock`（不向容器暴露） |
| **容器内挂载点** | `{dataDir}/run/inference/{hex16}/s` → `/mnt/asl/run/inference`（`bind,ro`，`grpc.sock` `0666`）；`{dataDir}/run/inference/models/{hex16}` → `/mnt/inference/models`（`bind,rw`，`docker stop/start` 保留、`docker rm` 永久清理）；`lib/arm64-v8a/libasl.erofs.features.inference.so`（逻辑名 `features/inference.erofs`）懒挂至 `/mnt/asl/opt/inference/` 提供接入指南 `README.md` |
| **宿主机进程与分包** | `SharedSingleton`（`EmployeeType("inference")`、`idleTimeout = null`、`retainSelf = true`），核心归属 `split_inference`（纳入单体 APK），缺包抛出 `FeatureNotInstalledException`；可选厂商 NPU 分包 `split_inference_qnn` 与 `split_inference_neuropilot` 仅随 AAB 与独立 Split 分发（不进单体 APK） |
| **权限与 FGS** | 无需运行时危险权限或专用 FGS 类型 |
| **多容器与 Checkpoint** | 共享网络子容器返回 `ErrNotImplemented`；启用 `dev.asl.inference` 的容器拒绝 Checkpoint / Restore（见 `boot/devices.go`） |

## 核心机制与不变量

### KServe v2 gRPC 协议面

`runtime/inference/rust` 基于固定版本 `triton-inference-server/common`（`grpc_service.proto` 与 `model_config.proto`）实现 `inference.GRPCInferenceService`：

| RPC 类别 | 已实现方法 | 说明 |
| --- | --- | --- |
| 健康与元数据 | `ServerLive`、`ServerReady`、`ServerMetadata`、`ModelReady`、`ModelMetadata`、`ModelConfig` | 无 `config.pbtxt` 时从 ONNX Session I/O 自动推断；存在时经 `prost-reflect` 解析 |
| 模型仓库管理 | `RepositoryIndex`、`RepositoryModelLoad`、`RepositoryModelUnload` | 仅接受单段合法模型名，自动选取最高正整数版本目录，支持并发热重载（在途推理经 `Arc<dyn LoadedModel>` 完成） |
| 张量推理 | `ModelInfer`、`ModelStreamInfer` | 支持 `raw_input_contents`、系统共享内存与混合输出；双向流按帧保序执行并经 `error_message` 上报单帧错误不中断流；`InferTensorContents` 返回 `UNIMPLEMENTED` |
| 系统共享内存 | `SystemSharedMemoryStatus`、`SystemSharedMemoryRegister`、`SystemSharedMemoryUnregister` | 兼容 POSIX `shm_open` 单前导 `/` 键（如 `"/mb_in"`），拒绝 `byte_size == 0` 及跨别名同源重叠写 |
| 暂不支持 | `ModelStatistics`、`CudaSharedMemory*`、`TraceSetting`、`LogSettings` | 明确返回 `UNIMPLEMENTED` |

- **UDS `:authority` 互操作**：原版 C++ `grpc-core`（含 Python `tritonclient[grpc]` 与 `grpcurl`）连接 `unix:///...` 时会将百分号编码路径填入 HTTP/2 `:authority`。仓库通过 `bazel/patches/http_rfc3986_pct_encoded_host.patch` 在 Rust `http` 1.6.0 按 RFC 3986 §3.2.2 补齐 `reg-name` `%XX` 校验，保障原版 `tritonclient[grpc]` 零修改可用。

### 通用零拷贝 `/dev/shm`（`dev.asl.Shm1`）与防 `SIGBUS` 设计

容器 `/dev/shm` 保持原生 gVisor `tmpfs` 不变（对 Python `multiprocessing`、`shm_unlink` 等零影响）。跨进程零拷贝由通用契约 `contracts/dbus/src/shm.rs` 与 `hostdev.ShmExporter` 承担（P2P D-Bus 传输规范见[原生绑定与 P2P D-Bus 契约](../ipc/native-bindings.md)）：

1. **双向 P2P D-Bus 建链**：Sentry 在 `r.Stage()` 获得 `RootMountNamespace` 后拨号 `{hex16}/dbus.sock`（`AuthMode::External`、`0600`），先导出 `dev.asl.Shm1`（`/dev/asl/Shm`），再调用 `dev.asl.Inference1.Attach()` 登记会话。
2. **同步反向交付 FD**：宿主收到 `SystemSharedMemoryRegister` 后调用 `Shm1.Lookup(req_id, clean_key)`。Sentry 以 `O_RDWR | O_NOFOLLOW` 打开 `/dev/shm/{clean_key}`、核验 `S_IFREG`、经 `tmpfs.PrepareHostMemFD` 懒晋升为宿主 `memfd` 并 `F_DUPFD_CLOEXEC`，再同步反向调用 `ShmSink1.Deliver(req_id, dupFD)` 交付 FD 后立即关闭副本并释放 VFS 引用，规避 `godbus` 异步返 FD 风险。
3. **防 `SIGBUS`、输出零拷贝与沙箱隔离**：
   - `prepareHostMemFD` 仅对真实 `memfd_create` 文件（`rf.memfd == true`）透传宿主机 seal，避免普通 `/dev/shm` 文件误传 `F_SEAL_SEAL`。
   - 宿主 `ShmRegion::from_memfd` 对收到的 `memfd` 施加 `F_SEAL_SHRINK`（容器随后 `ftruncate(0)` 返回 `EPERM`，绝不触发 `SIGBUS`），并以 `memmap2::MmapRaw` 建立原始指针 `MAP_SHARED` 映射消除 Rust 别名 UB；`BOOL` 输入先拷入私有缓冲再校验 `0/1`。
   - **ORT `IoBinding` 输出零拷贝与多 `Session` 并发池**：输入张量经 `OrtApi::BindInput` 避免借用 CPU 张量的隐式克隆；静态已知正形状且元素对齐的 `/dev/shm` 输出经 `IoBinding::bind_output` 直接绑定至收缩密封 `MmapRaw`（0 拷贝，前置 `validate_no_shm_overlap` 防重叠）；动态形状或未对齐 `/dev/shm` 输出经 `IoBinding::bind_output_to_device` 写回 `ShmRegion::write_disjoint`（2 拷贝降为 1 拷贝），并保留纯 raw 与混合输出。`config.pbtxt` 的 `instance_group.count` 由 `SessionPool<Session>`（`Mutex` + `Condvar` + RAII `SessionLease`）落实真并发推理（`count == 1` 保持单实例内存，严禁绕过 `&mut self` 并发调单 `Session`）。
   - 模型加载对 `{models_dir}` 逐层 `O_NOFOLLOW` + `verify_contained` 防逃逸；单文件 `.onnx` 完整读入私有内存，含外部权重时复制至 `{codeCacheDir}/inference/staging/{hex16}/`（加载即删，启动时清扫残留），源目录截断或删除不影响活跃会话。

### 后端路由、EP 生命周期与厂商 NPU 分包

后端选择按以下优先级确定：

1. `RepositoryModelLoadRequest.parameters["backend"]`
2. `config.pbtxt` 中的 `parameters["backend"]`
3. `config.pbtxt` 中全为 `KIND_CPU` 的 `instance_group`
4. 默认 `auto`：已装且通过硬件探针的高优先级厂商 SPI EP → Android `NNAPI` → `CPU / XNNPACK`

通用厂商插件底座由 `runtime/inference/kotlin/api`（`base.apk`、`InferenceBackendProvider`/`PreparedBackend`/`VirtualTarZstDir` SPI）与 `DeviceSocInfo` 共同提供，使厂商 NPU 分包保持纯 Kotlin 且零额外自研 `.so`。Rust `virtual_dir.rs`（`asl_bhook` + `asl_zstd` + 只读密封 `memfd`）与 `ep_cache.rs` 分别托管零落盘固件虚拟目录与 EP 生命周期：

- **统一注册与 EPContext 缓存**：按 `"<ep_name>."` 前缀绑定 `SessionBuilder::with_devices`（优先匹配 `DeviceType::NPU`，对以 CPU 内存呈现的 NeuroPilot 自动回退选取首个匹配设备）。单文件 `InMemory` 模型以 128 位 `xxh3` 原子缓存编译结果至 `{codeCacheDir}/inference/ep_context/{vendor}/{sdkVersion}/{socModel}/{key}.ctx.onnx`；含外部权重的 `StagedDir` 模型走 `commit_from_file` 并跳过该缓存。
- **启动硬件探针**：进程启动时以含常量权重的 4 节点量化 QDQ `UINT8` `MatMul` ONNX 配合 `session.disable_cpu_ep_fallback = "1"` 验证硬件后端真实可用（同时兼容高通 HTP v68–v85 与联发科 NeuroPilot 默认选项及 `compute_light_min_nodes = 16` 门槛），防止 ORT 在 `GetCapability()` 失败时吞错静默退回未加速 CPU。
- **`OrtEnv` 与 30 s `mallopt` 归还**：因 `ort 2.0.0-rc.15` 全局 `CURRENT_ENV` 单进程仅允许构建一次，`OrtEngine` 以 `OnceLock<Environment>` 惰性创建并常驻轻量 `OrtEnv`，卸载或解绑时立即释放 `Session`；连续 30 s 无模型且无在途请求（或收到 `onTrimMemory`）时经 `@crates//:ndk-sys` 直接调用 Bionic `mallopt`（API 34+ 优先 `M_PURGE_ALL = -104`，其余及不支持时回退 `M_PURGE = -101`）归还堆页。

| 分包与单体策略 | 核心组件与加载机制 | 许可与边界 |
| --- | --- | --- |
| **`split_inference`**（纳入单体 APK） | `libasl.inference.so`、`libonnxruntime.so`（1.32.0）、Maven `libbytehook.so` / `libshadowhook.so` / `libshadowhook_nothing.so`、`libasl.erofs.features.inference.so`；注册 `InferenceService` 与 `InferenceDriver` SPI | MIT + BSD-3-Clause（完整版本、体积与许可清单见[第三方依赖](../../development/third-party.md)） |
| **`split_inference_qnn`**（仅 AAB / 独立 Split） | `QnnBackendProvider`（`priority = 100`）SPI + 构建期 `QnnSkelManifest`；11 个 16 KiB `.so`（ORT QNN EP 2.9.0 + QNN HTP 2.53.0 Stub v68–v85）+ `assets/inference/qnn/skel.tar.zst`（7 个 Hexagon Skel），经 `ByteHook` 定向 PLT Hook 与 `virtual_dir.rs` 按需单条目流式解压至只读密封 `memfd`（`/__asl_qnn_skel__`，`ADSP_LIBRARY_PATH` 零落盘，随 `fclose` 即时释放内存）；`app/base` 聚合 `libcdsprpc.so` `uses-native-library` | MIT + Qualcomm AI Stack；动态安装免重启，全程零磁盘解压；适用 [AGPL-3.0 §7 链接例外](../../../LICENSE-EXCEPTION) |
| **`split_inference_neuropilot`**（仅 AAB / 独立 Split） | `NeuroPilotBackendProvider`（`priority = 90`）SPI；官方 `onnxruntime-ep-neuropilot` v0.4.0 双 `.so`；`app/base` 聚合 `libneuronusdk_adapter.mtk.so` `uses-native-library`；缺 `TMPDIR` 时补为 `context.cacheDir`，默认 `NEURON_FLAG_USE_FP16=0`（可由请求参数传 `NEURON_FLAG_USE_FP16=1` 放宽 FP32 至 FP16） | MIT；适用 [AGPL-3.0 §7 链接例外](../../../LICENSE-EXCEPTION) |

## 能力边界与快速示例

- **能力边界**：`ModelStatistics`/`CudaSharedMemory*`/`TraceSetting`/`LogSettings`/`InferTensorContents` 返回 `UNIMPLEMENTED`；`/mnt/inference/models` 拒绝符号链接（`O_NOFOLLOW`）；共享网络子容器与 Checkpoint / Restore 均拒绝；真实 QNN HTP / NeuroPilot 硬件加速需对应高通 HTP v68+ 或联发科天玑真机支持。
- **验证与实测**：宿主测试、Split 审计与 `//tests/device -- inference` 真机端到端入口见[测试与工具索引](../../testing/overview.md)与[统一验收契约](../../testing/validation.md)，设备验收记录见[验收结果](../../results/acceptance.md)。

```sh
# 启用宿主加速推理并验证 KServe v2 连通性
docker --context asl run --rm --label dev.asl.inference=true python:3.12-slim sh -c '
  pip install -q "tritonclient[grpc]" && python3 -c "
import tritonclient.grpc as g
c = g.InferenceServerClient(url=\"unix:///mnt/asl/run/inference/grpc.sock\")
print(\"live:\", c.is_server_live(), \"meta:\", c.get_server_metadata(as_json=True))
"
'
```
