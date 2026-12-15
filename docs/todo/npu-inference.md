# Linux 客体通用 NPU 推理（Agent 执行计划）

本文件属于 `docs/todo/`，写给接手实施的代理。完成或放弃后按仓库约定删除。

## 0. 先读这里

**目标**：Linux 容器里的普通 ONNX Runtime 程序经一个标准接口用上手机 NPU。厂商覆盖尽力而为；宿主没有可用 NPU 时，程序照常在客体 CPU 上运行，不报错、不需要配置。

**方案**：客体提供一个 ONNX Runtime 插件执行提供程序（plugin EP）`libasl_ort_ep.so`。它把整张模型图经 `decorfs` host UDS 交给宿主常驻 Worker `InferenceRole`，宿主用官方 ORT Android 库在 NPU 上执行；宿主拒绝时整图留在客体 CPU EP。Sentry 零改动。

```mermaid
flowchart LR
    subgraph Guest["Linux 容器（--label dev.rosetta.inference=true）"]
        App["程序 + 官方 ORT ≥ 1.24"] --> Ep["libasl_ort_ep.so"]
        App --> Cpu["客体 CPU EP（回落）"]
    end
    Ep -->|"/mnt/asl/run/inference/server<br/>SEQPACKET + memfd"| Srv
    subgraph Host["InferenceRole（独立常驻 Worker）"]
        Srv["librosetta_inference.so"] -->|"高通"| Qnn["ORT QNN 构建 → HTP"]
        Srv -->|"其他"| Nnapi["ORT 标准构建 → NNAPI"]
    end
```

**从哪开始**：按 §6.1 的顺序做 Phase 1，每一步是一个独立提交。

**需要用户确认的事项**：
- Phase 2 开工前：QNN 运行库能否随 APK 分发。POM 写的许可证是 “Qualcomm AI Hub Model License”，条款见 AAR 内的 `LICENSE.pdf`。

**设备**：共享真机 `ERLDU19614006718` 是麒麟 980（API 29，NNAPI 1.1 NPU 驱动 `ipuadaptor`），只能验证 NNAPI 路径。用前先看 `/proc/loadavg`。Phase 2 需要一台骁龙 8 Gen 1 或更新的真机，目前没有。正确性验证用模拟器 Pixel_9a_2（API 36）。

---

## 1. 组成与流程

| 组件 | 位置 | 职责 |
| --- | --- | --- |
| 协议 | `contracts/proto/rosetta/inference/inference.proto` | 宿主与客体唯一的控制面定义（§3） |
| 宿主原生服务 | `runtime/inference/native/` → `librosetta_inference.so` | 监听 socket、选后端、`dlopen` ORT、执行会话 |
| 宿主 Worker | `runtime/inference/android/`（包 `com.github.rosetta.sys.inference`） | `InferenceRole`：`RoleKey("inference")`、`retainSelf = true`，与 `AudioRole` 同型 |
| 客体插件 EP | `guest/inference/` → `/mnt/asl/opt/inference/lib/libasl_ort_ep.so` | 向客体 ORT 报告虚拟 NPU、整图认领、转发执行 |
| 客体诊断 CLI | `/mnt/asl/opt/inference/bin/asl-inference-info` | 打印宿主后端与 SoC |
| 引擎 | `runtime/core/sentry/pkg/engine/runtime.go` | 标签 `dev.rosetta.inference=true` 时只读挂载 socket 目录 |

一次会话的流程：

```mermaid
sequenceDiagram
    participant O as 客体 ORT
    participant E as libasl_ort_ep.so
    participant H as InferenceRole
    O->>E: GetSupportedDevices
    E->>H: QueryCaps
    H-->>E: Caps（后端为空表示无 NPU）
    E-->>O: 虚拟 NPU 设备 / 无设备
    O->>E: GetCapability(graph)
    E->>H: AttachMemory(空 memfd)，写入模型与权重，LoadModel
    H-->>E: ModelLoaded / UNSUPPORTED
    E-->>O: 认领全部节点 / 不认领
    O->>E: Compute(inputs)
    E->>H: Run（张量在共享 arena）
    H-->>E: RunDone（输出偏移与形状）
```

厂商覆盖：

| SoC | 宿主后端 | 级别 |
| --- | --- | --- |
| 高通骁龙，HTP v68–v81 | ORT QNN 构建 + QNN HTP，设备端编译，EPContext 缓存 | 一等支持（Phase 2） |
| 联发科、Google Tensor、三星、华为麒麟等 | ORT 标准构建 + NNAPI（禁用 NNAPI 参考 CPU 实现） | 尽力而为（Phase 1） |
| 无 NPU、模拟器 | 无 | 客体 EP 不报告设备，全在客体 CPU |

NNAPI 不接的节点由宿主 ORT CPU EP 执行。Phase 1 测量 NPU 覆盖率低的模型，如果整图转发比客体 CPU 慢，再加覆盖率门槛。

---

## 2. 宿主（`runtime/inference/`）

### 2.1 目录

```text
runtime/inference/
├── AGENTS.md                       # 模块约定（配 CLAUDE.md 软链），并登记到根 AGENTS.md 表格
├── android/
│   ├── BUILD.bazel                 # 照 runtime/audio/android/BUILD.bazel
│   ├── consumer-rules.pro          # 照抄音频的 JNA/UniFFI 规则
│   └── src/main/
│       ├── AndroidManifest.xml     # <uses-native-library android:name="libcdsprpc.so" android:required="false"/>
│       └── kotlin/com/github/rosetta/sys/inference/
│           ├── InferenceRole.kt    # @AutoService(RoleFactory::class)
│           ├── InferenceControl.kt # @BinderService：socketPath()、caps()
│           └── InferenceSession.kt # 原生服务句柄，挂在 Role 作用域
└── native/
    ├── BUILD.bazel                 # rust_shared_library + cargo_build_script(bindgen, prost) + android_elf_audit
    ├── Cargo.toml / build.rs / uniffi.toml
    └── src/
        ├── lib.rs                  # UniFFI 导出 InferenceServer（open / caps / shutdown）
        ├── ort.rs                  # OrtApi 安全封装
        ├── backend.rs              # 后端探测、选择 ORT 构建、Skel 落盘
        ├── server.rs               # accept、每连接一个任务、空闲计时
        ├── connection.rs           # 每连接的 memory 表、model 表、请求分派
        └── wire.rs                 # SEQPACKET 收发与 SCM_RIGHTS
```

依赖方向：`runtime/inference/android` 只依赖 `//framework/worker/runtime` 与 `//framework/binder/*`，不依赖 `//runtime/core/android` 与 `//app`。

`runtime/audio/native/src/endpoint.rs` 的 `Endpoint::reserve`（固定目录持 flock、保留目录 inode、只重建 socket 文件）要移到共享 crate（如 `framework/endpoint/`），socket 文件名改为参数，音频与推理共用。

### 2.2 生命周期

| 状态 | 进入条件 | 持有资源 |
| --- | --- | --- |
| Dormant | `bound()`：探测后端（不加载 ORT），`Endpoint::reserve` 监听 `<filesDir>/inference/run/server` | socket、探测结果 |
| Active | 第一个 `LoadModel`：`dlopen` 选中的 ORT 构建，创建 `OrtEnv` | `OrtEnv`、各连接的会话与映射 |
| IdleGrace | 最后一个连接断开，计时 30 s；期间有 `LoadModel` 回到 Active | 同 Active |
| Dormant | 30 s 到期，释放 `OrtEnv`；ORT 库保持映射 | socket、探测结果 |

- 连接断开时立即释放该连接的会话、映射与 FD。
- 不做内存配额与淘汰。内存压力由 Worker 进程隔离承担，Worker 被杀后客体 EP 重连重载（§4.1）。

### 2.3 后端选择（`backend.rs`）

1. `dlopen("libcdsprpc.so")` 成功即视为高通。加载 `libonnxruntime_qnn.so`，QNN EP 选项 `backend_path=libQnnHtp.so`，初始化失败则报告无后端。API 29/30 没有 `ro.soc.*`，所以不用平台名列表判断；`ro.soc.manufacturer`、`ro.soc.model`、`ro.board.platform` 只写进 `Caps.soc` 供诊断。
2. 其他 SoC：用 NDK `ANeuralNetworks_getDeviceCount`/`ANeuralNetworksDevice_getName` 枚举设备并排除 `nnapi-reference`。还有设备就加载 `libonnxruntime.so`，会话启用 NNAPI EP 并设 `NNAPI_FLAG_CPU_DISABLED`；没有设备就报告无后端。
3. 一个进程只加载一个 ORT 构建。两者 SONAME 都是 `libonnxruntime.so`，按文件名 `dlopen`。`librosetta_inference.so` 不对 ORT 建 `DT_NEEDED`，只经 `dlsym("OrtGetApiBase")` 取函数表，请求 `ORT_API_VERSION` 29，bindgen 用 `onnxruntime-android-qnn-1.29.0` AAR 的 `headers/`。

### 2.4 QNN 落盘与编译缓存（Phase 2）

- Hexagon `libQnnHtpV<N>Skel.so`（v68/v69/v73/v75/v79/v81，原始 6 个共 85.4 MB）是 ELF32，不能放进 `lib/`（APK 审计要求 ELF64）。构建期用 `@zstd//:zstd_cli`（`-19`）把 6 个文件打包为单个固实归档 `assets/inference/qnn/skel.tar.zst`（跨版本去重，APK 内按 `ZIP_STORED` 存放避免二次压缩）。首次选中 QNN 时经 `//framework/zstd`（复用 APK 已有的 `libzstd.so`，Phase 2 按需补标准帧流式解压接口）解压落盘到 `<filesDir>/inference/qnn/2.42.0/`：先写临时目录、`fsync`、`chmod 0444`，再 `rename` 发布。目录已存在就直接用。
- 加载 QNN 前在 Worker 进程内 `setenv("ADSP_LIBRARY_PATH", <该目录>)`，FastRPC 从这里找 Skel。
- 编译缓存用 ORT 会话配置 `ep.context_enable=1`、`ep.context_file_path=<codeCacheDir>/inference/epctx/<key>.onnx`，`key = SHA-256(模型 ‖ 权重 ‖ ORT 版本 ‖ QNN 版本 ‖ ro.soc.model)`。命中时直接加载缓存模型。容量上限等 Phase 2 测量后再定。

### 2.5 会话与执行

- `LoadModel`：确认两个 memfd 带 `F_SEAL_SHRINK|F_SEAL_GROW`（防客体截断引发 `SIGBUS`）后 `mmap(PROT_READ, MAP_SHARED)`；`CreateSessionFromArray(模型)`，权重经 `AddExternalInitializersFromFilesInMemory` 以 location `asl-weights` 引用映射区；映射保持到会话释放。
- `Run`：输入用 `CreateTensorWithDataAsOrtValue` 直接包住 arena 映射；输出由宿主 ORT 分配，运行后拷进 arena 输出区，返回偏移、形状、类型。空间不够返回 `STATUS_RESOURCE_EXHAUSTED` 与所需字节数。
- 同一连接内请求串行；连接之间并行，阻塞调用放进 `spawn_blocking`。会话不跨连接共享：宿主 memfd 不带写封印，客体加载后仍能改内容。

---

## 3. 协议（`contracts/proto/rosetta/inference/inference.proto`）

- 每条 `SOCK_SEQPACKET` 报文恰好一个 `Request` 或 `Response`，上限 64 KiB；模型、权重和张量全部放在 `SCM_RIGHTS` 附带的 memfd 里。
- 宿主与客体出自同一 APK，不做版本协商。宿主遇到未知枚举、越界偏移、缺封印时一律返回 `STATUS_INVALID_ARGUMENT`。
- **memfd 必须先发后写**：Sentry 在第一次发送客体 memfd 时新建宿主 memfd，并把已有内容整份拷过去（`3rdparty/gvisor/pkg/sentry/fsimpl/tmpfs/regular_file.go` 的 `prepareHostMemFD`），之后客体映射直接落在宿主 memfd 上。先写后发会多一次全量拷贝。
- 接入方式照 `contracts/proto/rosetta/display/agent.proto`：加进 `contracts/proto/BUILD.bazel` 的 `exports_files`，两侧 Rust 用 `prost-build` + `//bazel/rules:protoc` 生成。

```protobuf
syntax = "proto3";

package rosetta.inference;

option go_package = "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/inference;inferencepb";

message Request {
  uint64 id = 1;
  oneof payload {
    QueryCaps query_caps = 2;
    AttachMemory attach_memory = 3;   // SCM_RIGHTS 附带 memfd，数量与 sizes 一致
    DetachMemory detach_memory = 4;
    LoadModel load_model = 5;
    UnloadModel unload_model = 6;
    Run run = 7;
  }
}

message Response {
  uint64 id = 1;
  Status status = 2;
  oneof payload {
    Caps caps = 3;
    MemoryAttached memory_attached = 4;
    ModelLoaded model_loaded = 5;
    RunDone run_done = 6;
  }
}

enum StatusCode {
  STATUS_UNSPECIFIED = 0;
  STATUS_OK = 1;
  STATUS_INVALID_ARGUMENT = 2;
  STATUS_UNSUPPORTED = 3;          // 无 NPU 后端、算子或 opset 不支持：客体整图回落 CPU
  STATUS_RESOURCE_EXHAUSTED = 4;   // 输出区不足，required_bytes 给出所需大小
  STATUS_BACKEND_FAILURE = 5;
}

message Status {
  StatusCode code = 1;
  string message = 2;
  uint64 required_bytes = 3;
}

enum Backend {
  BACKEND_UNSPECIFIED = 0;
  BACKEND_QNN_HTP = 1;
  BACKEND_NNAPI = 2;
}

message QueryCaps {}

message Caps {
  repeated Backend backends = 1;     // 空表示没有 NPU
  string soc = 2;                    // 诊断用，如 "QTI/SM8650"、"kirin980"
  string ort_version = 3;
  repeated string npu_devices = 4;   // NNAPI 设备名或 HTP 架构，诊断用
}

message AttachMemory {
  repeated uint64 sizes = 1;         // 每个 memfd 的字节数；发送时内容为空
}

message MemoryAttached {
  repeated uint32 ids = 1;
}

message DetachMemory {
  uint32 id = 1;
}

message LoadModel {
  uint32 model_memory = 1;           // ONNX ModelProto
  uint64 model_bytes = 2;
  uint32 weights_memory = 3;         // 外部数据 location "asl-weights"；0 表示无外部权重
  uint64 weights_bytes = 4;
}

message ModelLoaded {
  uint32 model = 1;
  Backend backend = 2;
}

message UnloadModel {
  uint32 model = 1;
}

message TensorRef {
  string name = 1;
  int32 element_type = 2;            // ONNXTensorElementDataType 数值；不支持字符串张量
  repeated int64 shape = 3;
  uint64 offset = 4;                 // arena 内偏移，64 字节对齐
  uint64 bytes = 5;
}

message Run {
  uint32 model = 1;
  uint32 arena_memory = 2;
  repeated TensorRef inputs = 3;
  repeated string output_names = 4;
  uint64 output_offset = 5;
  uint64 output_capacity = 6;
}

message RunDone {
  repeated TensorRef outputs = 1;
  uint64 host_run_ns = 2;            // 宿主 OrtApi::Run 墙钟
}
```

---

## 4. 客体（`guest/inference/` → `/mnt/asl/opt/inference/`）

### 4.1 插件 EP `libasl_ort_ep.so`

纯 Rust `cdylib`：edition 2024，`-Crelocation-model=pic`，平台 `//bazel/platforms:linux_arm64_gnu`，`DT_NEEDED` 只有 glibc。只导出 `CreateEpFactories` 与 `ReleaseEpFactory`，用 `#[unsafe(no_mangle)] pub extern "C" fn` 写（`no_handwritten_c_ffi` 只禁止手写 `extern "C" { ... }` 导入块）。不链接 `libonnxruntime.so`，全部调用经 ORT 传入的 `OrtApiBase`。

- **绑定**：bindgen 处理 `onnxruntime-linux-aarch64-1.24.4.tgz` 的 `include/onnxruntime_c_api.h` 与 `onnxruntime_ep_c_api.h`，请求 `GetApi(24)`。客体 ORT 低于 1.24 时返回空，`CreateEpFactories` 返回错误，ORT 照常运行，只是没有这个 EP。
- **工厂**：EP 名 `AslNpu`，厂商 `ASL`。`GetSupportedDevices` 用短连接发 `QueryCaps`。`backends` 非空时用 `CreateHardwareDevice(OrtHardwareDeviceType_NPU, ...)` 建虚拟 NPU 设备（元数据写 `soc` 与后端名）并 `CreateEpDevice`；为空或 socket 不存在时不返回设备。
- **`CreateEp`**：每个 ORT 会话一个 `OrtEp` 实例，持有自己的懒连接和一把互斥锁，同一会话内的并发 `Run` 串行。
- **`GetCapability(graph)`**：
  1. 只处理顶层图，嵌套子图的调用不认领。图输入输出含字符串或非张量类型时不认领。
  2. 把 OrtGraph 序列化为 ONNX `ModelProto`，照 ORT 仓库的 `include/onnxruntime/core/providers/utils/ort_graph_to_proto.h` 用 Rust 重写。`onnx.proto` 取自固定版本的 ONNX 发布包，用 prost 生成。初始化器数据（经 `ValueInfo_GetInitializerValue` 读取）写进 weights memfd，proto 里标为外部数据（location `asl-weights`，带 offset 和 length）。
  3. `AttachMemory` 发送空 memfd，写入模型和权重，再发 `LoadModel`。成功就用 `EpGraphSupportInfo_AddNodesToFuse` 认领全部节点。失败不认领，经 ORT logger 记录宿主的 `message`，同一图只记一次。
  4. ORT 会对同一图多次调用 `GetCapability`，按图身份缓存已加载的 `model`。
- **`Compile`**：为融合节点生成 `OrtNodeComputeInfo`，绑定 `model` 与输出名顺序。
- **`Compute`**：按需扩大 arena（新 memfd 走 `AttachMemory`，旧的 `DetachMemory`），拷入输入，发 `Run`。收到 `STATUS_RESOURCE_EXHAUSTED` 时按 `required_bytes` 扩容并重试一次。最后用 `KernelContext_GetOutput` 按返回形状分配输出并拷回。
- **断线恢复**：遇到 `EPIPE`/`ECONNRESET` 就重连，用仍持有的 memfd 重新 `AttachMemory` + `LoadModel`，重试当前 `Run` 一次；仍失败返回 `ORT_EP_FAIL`。
- **已知成本**：客体 ORT 持有一份权重，weights memfd 是第二份，QNN 编译结果是第三份。Phase 1 记录各模型的 PSS，再决定是否优化。

### 4.2 用户用法（写进正式文档）

```python
import onnxruntime as ort

ort.register_execution_provider_library("AslNpu", "/mnt/asl/opt/inference/lib/libasl_ort_ep.so")
devices = [d for d in ort.get_ep_devices() if d.ep_name == "AslNpu"]
opts = ort.SessionOptions()
if devices:
    opts.add_provider_for_devices(devices, {})
session = ort.InferenceSession("model.onnx", sess_options=opts)
```

C/C++ 用 `OrtApi::RegisterExecutionProviderLibrary` + `SessionOptionsAppendExecutionProvider_V2`，或 `SessionOptionsSetEpSelectionPolicy(PREFER_NPU)`。所有非内置 EP 都这样注册，ORT 没有免代码注册的机制。

### 4.3 诊断 CLI 与打包

- `asl-inference-info` 与 EP 共用一个客体协议 crate（连接、收发、prost 类型），一行输出连接状态、SoC、后端、NPU 设备名与宿主 ORT 版本。
- 目标 `//guest/inference:payload`（`ErofsLayerInfo`），挂到 `mnt.erofs` 的 `opt/inference`：

```text
/mnt/asl/opt/inference/
├── bin/asl-inference-info
├── lib/libasl_ort_ep.so
└── licenses/ASL-GPL-3.0.txt
```

- 构建期 ELF 检查复用 `guest/graphics/pack_bundle.py` 的逻辑（抽成共享函数）：AArch64 ELF64、glibc 符号版本 ≤ `GLIBC_2.38`、无 `DF_STATIC_TLS`、`DT_NEEDED` 只有 glibc、EP 动态导出只有那两个符号。

---

## 5. 引擎、打包与依赖

### 5.1 引擎

| 文件 | 改动 |
| --- | --- |
| `runtime/core/sentry/assets/resources.go` | 新增 `InferenceRunMount = RunMountPath + "/inference"` |
| `runtime/core/sentry/pkg/engine/runtime.go` | 新增 `inferenceAnnotation = "dev.rosetta.inference"` 与 `configureInference`，照 `configureAudio`：值只认 `true`/`false`；建 `<dataDir>/files/inference`（0700）与 `.../inference/run`（0755）；以 `bind,ro` 挂到 `/mnt/asl/run/inference`；更新 `sentrySpec` 的注释。不注入环境变量，`exec.go` 不改。 |
| `app/BUILD.bazel` | `mnt_erofs.empty_dirs` 加 `"run/inference"`；`layers` 加 `"//guest/inference:payload": "opt/inference"`；`_NATIVE_LIBS`、`_STORED_ASSET_FILES`（`skel.tar.zst`）、`_COMPRESSED_ASSET_FILES`（许可证）与应用依赖按 §5.2 登记 |

### 5.2 APK 内容

APK 审计（`bazel/rules/apk_audit.py`）要求 `lib/` 下全是 ELF64、`PT_LOAD` 对齐 ≥ 16 KB、`ZIP_STORED`。下表 AArch64 库实测都是 0x4000 对齐。

| APK 路径 | 来源 | 阶段 |
| --- | --- | --- |
| `lib/arm64-v8a/librosetta_inference.so` | `//runtime/inference/native`，共享 `libc++_shared.so`、`libmimalloc.so`（Phase 2 另共享 `libzstd.so`） | 1 |
| `lib/arm64-v8a/libonnxruntime.so` | `com.microsoft.onnxruntime:onnxruntime-android:1.32.0`（36.3 MB，CPU/XNNPACK/NNAPI） | 1 |
| `lib/arm64-v8a/libonnxruntime_qnn.so` | `com.microsoft.onnxruntime:onnxruntime-android-qnn:1.29.0` 的 `libonnxruntime.so` 改名（24.0 MB，CPU/QNN） | 2 |
| `lib/arm64-v8a/libQnnHtp.so`、`libQnnHtpPrepare.so`、`libQnnSystem.so`、`libQnnHtpV{68,69,73,75,79,81}Stub.so` | `com.qualcomm.qti:qnn-runtime:2.42.0`（版本跟随 ORT-QNN 1.29.0 的 POM），合计 92.9 MB | 2 |
| `assets/inference/qnn/skel.tar.zst` | 同上，6 个 `libQnnHtpV<N>Skel.so`（原始 85.4 MB）经 `@zstd//:zstd_cli -19` 固实打包，APK 内 `ZIP_STORED` | 2 |
| `assets/licenses/inference/` | ORT `LICENSE`；Phase 2 加 QNN `LICENSE.pdf`、`NOTICE.txt`（走 `_COMPRESSED_ASSET_FILES`） | 1 / 2 |

- 每个 `.so` 都过 `android_elf_audit`（16 KB 对齐、无 `DF_STATIC_TLS`、API 29 符号闭包）。`Stub` 库依赖 vendor 库 `libcdsprpc.so`，它不在 API 29 桩里，需要提供一个只含所需导入符号的审计桩作 `extra_providers`（不打包）。
- 体积：Phase 1 约 +37 MB（`libonnxruntime.so` 需 `ZIP_STORED`）；Phase 2 中 `lib/arm64-v8a/` 下高通与 ORT-QNN 库共 116.9 MB（16 KB 对齐与 Android W^X 限制要求 `ZIP_STORED`，不可压缩），加上 `skel.tar.zst`（原始 85.4 MB 固实压缩后预计约 10–20 MB，具体以 Phase 2 实测为准），Phase 2 APK 增量由约 202 MB 降至约 127–137 MB。

### 5.3 依赖接入

| 依赖 | 方式 |
| --- | --- |
| 三个 Android AAR | `remote_deps.file` 固定 Maven Central 版本化 URL（摘要进 `MODULE.bazel.lock`）。新增一条通用规则从 AAR 抽取 `jni/arm64-v8a/*.so` 与 `headers/`，参照 `bazel/rules/aar_prefab.bzl`，按职责通用命名。不走 `rules_jvm_external`，因为只用原生库，要逐个映射和审计。 |
| 客体 ORT 头文件 | `remote_deps.archive`：GitHub release `v1.24.4` 的 `onnxruntime-linux-aarch64-1.24.4.tgz`，只用 `include/` |
| `onnx.proto` | `remote_deps.file`，固定 ONNX 发布版本 |
| 测试模型（如 ONNX Model Zoo MobileNetV2 FP32/INT8） | `remote_deps.file`，只给 `//tools/device` 用，不进 APK |
| 新 Rust crate | 在 `crate.from_cargo` 登记，源码目标加进 `bazel/lint/BUILD.bazel` 的 `_RUST_2024_TARGETS` |

bindgen 照现有写法：`cargo_build_script` + `@crates//:bindgen` + `//bazel/toolchains/ndk:{clang,libclang_files,libclang_runtime_files}`。宿主参照 `runtime/audio/native/BUILD.bazel`，客体参照 `guest/graphics/egl/BUILD.bazel`（加 `@linux_arm64_gnu_sysroot//:sysroot`）。不引入新工具链，`no_duplicate_deps` 不受影响。

---

## 6. 实施步骤与验收

### 6.1 Phase 1：主干 + NNAPI/CPU

每步一个提交，每步结束时 `bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release` 通过。

| 步骤 | 内容 | 本步验证 |
| --- | --- | --- |
| 1 | 新增 `inference.proto` 并在 `contracts/proto/BUILD.bazel` 登记 | `//contracts/proto:all_protos` 是 glob，Go（`runtime/core/sentry/api`）与 `devtools/cli` 的生成会自动带上它，确认两者照常构建 |
| 2 | `Endpoint` 移到共享 crate，socket 名参数化，音频改用 | 音频行为不变：`audio_host_test` 通过，真机播放正常 |
| 3 | §5.3 的依赖与 AAR 抽取规则；`libonnxruntime.so` 的 `android_elf_audit` | 审计通过 |
| 4 | `runtime/inference/native`：只接 ORT 标准构建；协议解析单测（越界偏移、缺封印、未知枚举） | 宿主单测通过 |
| 5 | `runtime/inference/android`，接入 `app/BUILD.bazel` | APK 审计通过，`RoleFactory` 服务文件含 `InferenceRole` |
| 6 | `guest/inference/`：协议 crate、EP、CLI、payload，接入 `mnt_erofs` | 客体 ELF 检查通过 |
| 7 | 引擎标签与挂载，`runtime.go` 单测 | Go 单测通过 |
| 8 | `//tools/device` 新增 `inference` 子命令：推送测试模型，在容器内对比客体 CPU EP 与 `AslNpu` 的输出，取回结果 | 模拟器跑通 |
| 9 | 正式文档：新增 `docs/subsystems/inference/overview.md`，在 `docs/guide/running.md` 加标签与 §4.2 用法；写 `runtime/inference/AGENTS.md` 并登记到根 `AGENTS.md` | — |

Phase 1 验收：
- **模拟器**：`asl-inference-info` 显示后端为空，`get_ep_devices()` 里没有 `AslNpu`，推理走客体 CPU。
- **麒麟 980 真机（Release APK）**：
  - NNAPI 后端生效。FP32 模型与客体 CPU EP 的最大绝对误差 ≤ 1e-3，INT8 模型 top-1 一致。
  - 连续 500 轮“加载 → 推理 10 次 → 卸载”，FD 净增长为 0，PSS 回到基线 ±5%。
  - 推理中对客体进程 `SIGKILL`，宿主 1 s 内释放该连接的资源。
  - 杀掉 Worker 后，客体 EP 自动恢复。
  - 空闲 30 s 后释放 `OrtEnv`。

### 6.2 Phase 2：高通 QNN（需用户确认许可，需高通真机）

内容：打包 §5.2 的 Phase 2 部分；实现 `libcdsprpc.so` 判定、Skel 落盘、`ADSP_LIBRARY_PATH` 与 EPContext 缓存（§2.3、§2.4）。

验收：
- 量化 MobileNetV2 与一个 Transformer 类模型在 HTP 上跑通，精度标准同 Phase 1。
- 冷编译和缓存命中分别计时。
- QNN 初始化失败时报告无后端，客体回落 CPU。

### 6.3 Phase 3（可选）

- **x86_64 客体**：给 xta64 中的 x86_64 ORT 编一份同样的 EP，协议不变。

### 6.4 真机测量口径

遵守 `docs/testing/performance.md` 与 `docs/testing/validation.md`：只用真机 Release APK 出性能结论；至少 3 轮交替取中位数；首轮冷编译单列；先报绝对耗时再报倍数；原始样本放 `tests/build/reports/inference-<ts>/`。

| 维度 | 口径 |
| --- | --- |
| 端到端分段 | 客体拷入 arena 并发送；宿主收包；宿主 `OrtApi::Run`（`host_run_ns`）；宿主拷出与客体拷回；标明未归因部分 |
| 三方对照 | 同一模型、同一输入：A 客体 CPU EP；B 经插件 EP 的宿主 NPU；C 原生 Android 进程直接用同一宿主 ORT 配置（衡量代理开销）。记录冷启、稳态中位数与 P95、分进程 CPU% |
| 覆盖率影响 | NNAPI 只接部分节点时，整图转发相对 A 是快是慢（§1） |
| 内存 | 加载前后客体与 Worker 的 PSS（§4.1 的多份权重成本） |
