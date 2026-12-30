# 宿主加速推理子系统（KServe v2 / Triton）

[文档目录](../../README.md) · [服务、进程树与管理链](../process/architecture.md) · [P2P D-Bus 契约](../ipc/native-bindings.md) · [应用数据目录](../../architecture/storage-layout.md) · [验收结果](../../results/acceptance.md)

> 对应代码：`runtime/inference/` · `guest/inference/` · `bindings/bhook/` · `bindings/onnxruntime/` · `bindings/qnn/` · `bindings/neuropilot/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/internal/hostdev/shm_exporter.go` · `runtime/sentry/go/pkg/sentry/boot/inference.go` · `tests/inference/`

**ASL 为开启 `dev.asl.inference=true` 的容器提供标准 KServe v2（NVIDIA Triton）gRPC 宿主加速推理服务（归属可选 `split_inference` 及厂商 NPU 分包）。** 容器里无需安装定制驱动或魔改运行时，直接用原版 `tritonclient[grpc]` 连接 `/mnt/asl/run/inference/grpc.sock`，即可调用宿主的 ONNX Runtime 1.32.0、NNAPI、XNNPACK 与厂商 NPU 加速扩展，还能借助通用 `dev.asl.Shm1` 通道通过容器原生 `/dev/shm` 实现零拷贝张量传输。

## 整体架构

容器内的推理程序通过标准 KServe v2 gRPC 套接字向宿主全局单例 `InferenceService` 发送模型加载与推理请求；对于大张量，容器把数据写入原生 `/dev/shm`，由 Sentry 导出共享内存页给宿主直接零拷贝读写。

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

- **全局单例 + 每容器完全隔离**：`InferenceService` 在宿主进程内共享同一个 `OrtEnv` 与模型路由引擎，同时为每个开启推理的容器分配独立的 `{hex16}`（`SHA-256(containerId)` 前 16 位）目录，将 gRPC 套接字、P2P D-Bus 通道与可写模型仓彻底隔开，不同容器互不串扰。
- **启动无竞态与 LMK 自愈**：`SentryService.executeDriverPlans` 会在 `Sentry.boot()` 之前同步调用 `InferenceDriver.onSingletonReady` 完成套接字绑定，避免容器刚启动就连不上。如果 `InferenceService` 被 Android LMK 回收，新拉起的实例会自动扫描 `{dataDir}/run/inference/{hex16}/s` 重新绑定存活容器，Sentry 侧的重连循环也会自动唤醒单例并重新执行 `Attach()`。
- **通用 `/dev/shm` 零拷贝与插件化 NPU**：共享内存零拷贝沉淀在通用的 `dev.asl.Shm1` 与 `hostdev.ShmExporter` 上，与推理业务解耦；高通 QNN 和联发科 NeuroPilot 则以纯 Kotlin SPI 分包按需加载，不侵入基础推理运行时。

## 容器接入与接口契约

完整 `dev.asl.*` 标签目录见[能力标签字典](../../guide/labels.md)，模型暂存与编译缓存目录布局见[应用数据目录](../../architecture/storage-layout.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签与注解** | `dev.asl.inference="true"` 开启推理；内部注解 `dev.asl.inference.socket` 由 `EngineService` 自动注入为 `{dataDir}/run/inference/{hex16}/dbus.sock`，不向容器暴露 |
| **容器内挂载点** | `{dataDir}/run/inference/{hex16}/s` → `/mnt/asl/run/inference`（`bind,ro`，内含 `0666` 的 `grpc.sock`）；`{dataDir}/run/inference/models/{hex16}` → `/mnt/inference/models`（`bind,rw`，`docker stop/start` 期间保留，`docker rm` 永久清理）；`lib/arm64-v8a/libasl.erofs.features.inference.so`（逻辑名 `features/inference.erofs`）懒挂载到 `/mnt/asl/opt/inference/`，提供接入指南 `README.md` |
| **宿主机进程与分包** | `SharedSingleton`（`EmployeeType("inference")`、`idleTimeout = null`、`retainSelf = true`）。核心推理归属 `split_inference`（已纳入单体 APK），缺包时抛出 `FeatureNotInstalledException`；可选厂商 NPU 分包 `split_inference_qnn` 与 `split_inference_neuropilot` 仅随 AAB 与独立 Split 分发，不打包进单体 APK |
| **权限与 FGS** | 不需要运行时危险权限，也不需要专用前台服务（FGS）类型 |
| **多容器与 Checkpoint** | 共享网络子容器不支持单独开启（返回 `ErrNotImplemented`）；启用 `dev.asl.inference` 的容器不支持 Checkpoint / Restore，执行时直接拒绝（见 `boot/devices.go`） |

## 核心机制与不变量

### KServe v2 gRPC 协议面

宿主侧（`runtime/inference/rust`）基于固定版本的 `triton-inference-server/common`（`grpc_service.proto` 与 `model_config.proto`）实现了标准的 `inference.GRPCInferenceService` 接口：

| RPC 类别 | 已实现方法 | 说明 |
| --- | --- | --- |
| 健康与元数据 | `ServerLive`、`ServerReady`、`ServerMetadata`、`ModelReady`、`ModelMetadata`、`ModelConfig` | 未提供 `config.pbtxt` 时从 ONNX Session I/O 自动推断；存在时通过 `prost-reflect` 解析 |
| 模型仓库管理 | `RepositoryIndex`、`RepositoryModelLoad`、`RepositoryModelUnload` | 仅接受单段合法模型名，自动选取编号最大的正整数版本目录，支持并发热重载（进行中的推理通过 `Arc<dyn LoadedModel>` 在旧会话上安全跑完） |
| 张量推理 | `ModelInfer`、`ModelStreamInfer` | 支持 `raw_input_contents`、系统共享内存及混合输出；双向流按帧保序执行，单帧出错通过 `error_message` 返回而不会中断整条流；`InferTensorContents` 返回 `UNIMPLEMENTED` |
| 系统共享内存 | `SystemSharedMemoryStatus`、`SystemSharedMemoryRegister`、`SystemSharedMemoryUnregister` | 兼容 POSIX `shm_open` 的单前导 `/` 键名（如 `"/mb_in"`），拒绝 `byte_size == 0` 的空区域，也禁止不同别名对同一块底层内存做重叠写入 |
| 暂不支持 | `ModelStatistics`、`CudaSharedMemory*`、`TraceSetting`、`LogSettings` | 明确返回 `UNIMPLEMENTED` |

- **UDS `:authority` 互操作**：原版 C++ `grpc-core`（包括 Python `tritonclient[grpc]` 和 `grpcurl`）在连接 `unix:///...` 时，会把百分号编码后的路径放进 HTTP/2 `:authority` 头。仓库通过 `bazel/patches/http_rfc3986_pct_encoded_host.patch`，在 Rust `http` 1.6.0 中按 RFC 3986 §3.2.2 补齐了 `reg-name` 的 `%XX` 校验，保证原版 `tritonclient[grpc]` 零修改可用。

### 通用零拷贝 `/dev/shm`（`dev.asl.Shm1`）与防 `SIGBUS` 设计

容器里的 `/dev/shm` 保持原生 gVisor `tmpfs` 不变，对 Python `multiprocessing`、`shm_unlink` 等标准用法完全透明。跨进程零拷贝由通用契约 `contracts/dbus/src/shm.rs` 与 `hostdev.ShmExporter` 负责（P2P D-Bus 传输规范见[原生绑定与 P2P D-Bus 契约](../ipc/native-bindings.md)），整个流程分三步：

1. **双向 P2P D-Bus 建链**：Sentry 在 `r.Stage()` 拿到 `RootMountNamespace` 后拨号 `{hex16}/dbus.sock`（`AuthMode::External`、`0600`），先导出 `dev.asl.Shm1`（路径 `/dev/asl/Shm`），再调用 `dev.asl.Inference1.Attach()` 登记会话。
2. **同步反向交付 FD**：宿主收到 `SystemSharedMemoryRegister` 后，反向调用 `Shm1.Lookup(req_id, clean_key)`。Sentry 以 `O_RDWR | O_NOFOLLOW` 打开 `/dev/shm/{clean_key}`，核验普通文件类型（`S_IFREG`），经 `tmpfs.PrepareHostMemFD` 按需晋升为宿主 `memfd` 并用 `F_DUPFD_CLOEXEC` 复制 FD；随后同步调用 `ShmSink1.Deliver(req_id, dupFD)` 交付 FD，并立即关闭本地副本、释放 VFS 引用，避开 `godbus` 异步返回 FD 的风险。
3. **防 `SIGBUS`、输出零拷贝与沙箱隔离**：
   - **区分普通文件与 `memfd` 的 seal**：`prepareHostMemFD` 只对真正由 `memfd_create` 创建的文件（`rf.memfd == true`）透传宿主机 seal，避免给普通 `/dev/shm` 文件误加 `F_SEAL_SEAL`。
   - **防 `SIGBUS` 与别名安全**：宿主 `ShmRegion::from_memfd` 会给收到的 `memfd` 加上 `F_SEAL_SHRINK`；此后容器若试图用 `ftruncate(0)` 截断文件，会直接收到 `EPERM`，绝不会让宿主读到截断页而触发 `SIGBUS`。内存映射采用 `memmap2::MmapRaw` 的原始指针 `MAP_SHARED`，消除 Rust 引用别名 UB；`BOOL` 输入张量先拷入私有缓冲，再逐字节校验 `0/1`。
   - **ORT `IoBinding` 输出零拷贝与多 `Session` 并发池**：
     - 输入张量经 `OrtApi::BindInput` 直接绑定，避免借用 CPU 张量时的隐式克隆。
     - 静态已知正形状且元素对齐的 `/dev/shm` 输出，直接经 `IoBinding::bind_output` 绑定到收缩密封的 `MmapRaw`（0 次拷贝，绑定前经 `validate_no_shm_overlap` 校验无重叠）；动态形状或未对齐的 `/dev/shm` 输出，则经 `IoBinding::bind_output_to_device` 写回 `ShmRegion::write_disjoint`（拷贝次数从 2 次降为 1 次），同时继续保留纯 raw 与混合输出。
     - `config.pbtxt` 中的 `instance_group.count` 由 `SessionPool<Session>`（基于 `Mutex`、`Condvar` 与 RAII `SessionLease`）落实真正的并发推理；`count == 1` 时保持单实例内存开销，严禁绕过 `&mut self` 并发调用单个 `Session`。
   - **模型加载防逃逸与私有拷贝**：加载 `{models_dir}` 时逐层检查 `O_NOFOLLOW` 与 `verify_contained` 防止路径逃逸。单文件 `.onnx` 会完整读入宿主私有内存；含外部权重文件的模型则复制到 `{codeCacheDir}/inference/staging/{hex16}/`（加载完成立即删除，服务启动时自动清扫残留），确保后续修改或删除源目录不影响活跃推理会话。

### 后端路由、EP 生命周期与厂商 NPU 分包

加载模型时，推理后端按以下 4 级优先级确定：

1. `RepositoryModelLoadRequest.parameters["backend"]`
2. `config.pbtxt` 中的 `parameters["backend"]`
3. `config.pbtxt` 中全部 `instance_group` 均为 `KIND_CPU`
4. 默认 `auto`：优先选用已安装且通过硬件探针的高优先级厂商 SPI EP → 其次 Android `NNAPI` → 兜底 `CPU / XNNPACK`

为了让厂商 NPU 分包保持纯 Kotlin 且零额外自研 `.so`，`runtime/inference/kotlin/api`（位于 `base.apk`，提供 `InferenceBackendProvider`、`PreparedBackend`、`VirtualTarZstDir` SPI）与 `DeviceSocInfo` 共同组成了通用插件底座；Rust 侧的 `virtual_dir.rs`（基于 `asl_bhook`、`asl_zstd` 与只读密封 `memfd`）与 `ep_cache.rs` 则分别托管零落盘固件虚拟目录和 EP 生命周期：

- **统一注册与 EPContext 缓存**：按 `"<ep_name>."` 前缀绑定 `SessionBuilder::with_devices`，优先匹配 `DeviceType::NPU`（对于以 CPU 内存形式呈现的 NeuroPilot，会自动回退选取首个匹配设备）。单文件 `InMemory` 模型会按 128 位 `xxh3` 哈希原子缓存编译后的上下文至 `{codeCacheDir}/inference/ep_context/{vendor}/{sdkVersion}/{socModel}/{key}.ctx.onnx`；含外部权重的 `StagedDir` 模型走 `commit_from_file` 并跳过该缓存。
- **启动硬件探针**：服务启动时会加载一份含常量权重的 4 节点量化 QDQ `UINT8` `MatMul` ONNX，并开启 `session.disable_cpu_ep_fallback = "1"` 来验证硬件后端真实可用。这份探针同时兼容高通 HTP v68–v85，以及联发科 NeuroPilot 的默认选项与 `compute_light_min_nodes = 16` 门槛，防止 ORT 在 `GetCapability()` 失败时吞掉错误并静默退回未加速的 CPU。
- **`OrtEnv` 常驻与 30 s `mallopt` 内存归还**：受限于 `ort 2.0.0-rc.15` 全局 `CURRENT_ENV` 单进程仅能初始化一次，`OrtEngine` 通过 `OnceLock<Environment>` 惰性创建并常驻轻量的 `OrtEnv`；模型卸载或容器解绑时立即释放 `Session`。连续 30 s 无已加载模型且无进行中请求（或收到系统 `onTrimMemory`）时，通过 `@crates//:ndk-sys` 直接调用 Bionic `mallopt`（API 34+ 优先 `M_PURGE_ALL = -104`，其余版本或不支持时回退 `M_PURGE = -101`）向系统归还堆页。

| 分包与单体策略 | 核心组件与加载机制 | 许可与边界 |
| --- | --- | --- |
| **`split_inference`**（纳入单体 APK） | 包含 `libasl.inference.so`、`libonnxruntime.so`（1.32.0）、Maven `libbytehook.so` / `libshadowhook.so` / `libshadowhook_nothing.so` 与 `libasl.erofs.features.inference.so`；注册 `InferenceService` 与 `InferenceDriver` SPI | MIT + BSD-3-Clause（完整版本、体积与许可清单见[第三方依赖](../../development/third-party.md)） |
| **`split_inference_qnn`**（仅 AAB / 独立 Split） | 注册 `QnnBackendProvider`（`priority = 100`）SPI 与构建期 `QnnSkelManifest`。内置 11 个 16 KiB 对齐 `.so`（ORT QNN EP 2.9.0 + QNN HTP 2.53.0 Stub v68–v85）以及 `assets/inference/qnn/skel.tar.zst`（7 个 Hexagon Skel）；通过 `ByteHook` 定向 PLT Hook 与 `virtual_dir.rs` 按需将单条目流式解压到只读密封 `memfd`（虚拟路径 `/__asl_qnn_skel__`，配置 `ADSP_LIBRARY_PATH` 实现零落盘，随 `fclose` 立即释放内存）。`app/base` 聚合声明 `libcdsprpc.so` `uses-native-library` | MIT + Qualcomm AI Stack；动态安装免重启，全程不写入磁盘；适用 [AGPL-3.0 §7 链接例外](../../../LICENSE-EXCEPTION) |
| **`split_inference_neuropilot`**（仅 AAB / 独立 Split） | 注册 `NeuroPilotBackendProvider`（`priority = 90`）SPI，内置官方 `onnxruntime-ep-neuropilot` v0.4.0 双 `.so`；`app/base` 聚合声明 `libneuronusdk_adapter.mtk.so` `uses-native-library`。缺少 `TMPDIR` 时自动补为 `context.cacheDir`；默认 `NEURON_FLAG_USE_FP16=0`，可通过请求参数传入 `NEURON_FLAG_USE_FP16=1` 允许 FP32 模型放宽至 FP16 运行 | MIT；适用 [AGPL-3.0 §7 链接例外](../../../LICENSE-EXCEPTION) |

## 能力边界与快速示例

- **未实现接口**：`ModelStatistics`、`CudaSharedMemory*`、`TraceSetting`、`LogSettings` 与 `InferTensorContents` 一律返回 `UNIMPLEMENTED`。
- **路径与生命周期约束**：`/mnt/inference/models` 拒绝符号链接（`O_NOFOLLOW`）；不支持共享网络子容器，也不支持 Checkpoint / Restore。
- **NPU 硬件前提**：真实的 QNN HTP 或 NeuroPilot 硬件加速需要搭载高通 HTP v68+ 或联发科天玑芯片的真机支持。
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
