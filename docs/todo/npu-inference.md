# Linux 客体通用 NPU 推理计划（ONNX Runtime 插件 EP 主路线，Agent 上下文）

本文件属于 `docs/todo/`，写给接手实施的代理：记录已定方向、已核实的仓库与上游事实、宿主与客体实现规范、依赖治理和分阶段验收。实施完成或放弃后按仓库约定删除。

目标：Linux 容器里的普通推理程序经一个标准接口用上手机 NPU。所有厂商尽力而为；拿不到 NPU 时，程序照常在客体 CPU 上运行，不报错、不需要用户配置。

---

## 0. 已定结论

### 0.1 路线决策

| 决策项 | 结论 | 放弃的方案及原因 |
| --- | --- | --- |
| 1. 客体接口 | **ONNX Runtime 插件执行提供程序（plugin EP）`libasl_ort_ep.so`**。容器照常使用官方 ORT（`pip install onnxruntime`，或任意 ≥ 1.24 的官方 C/C++/C#/Java 包与 Rust `ort` 等绑定），经 ORT 官方 API `RegisterExecutionProviderLibrary` 按绝对路径注册，再用 `add_provider_for_devices` 或 `PREFER_NPU` 选择策略启用。 | **LiteRT C ABI 代理（上一版主路线）**：Linux 上 LiteRT 用户少；LiteRT C++ SDK 经 180 项函数表 `kLiteRtRuntimeBuiltin` 调运行时，代理要复刻这张表和 443 个导出符号的语义；官方 Python wheel 把运行时静态链进 `libpywrap_litert_common.so`，替换 `libLiteRt.so` 无效，还得另做 Python 包。ORT 插件 EP 只需实现 `OrtEpFactory`/`OrtEp`/`OrtNodeComputeInfo` 三张回调表，按 `ORT_API_VERSION` 向后兼容，官方 wheel 不动。 |
| 2. 转发粒度 | **整图转发**：客体 EP 在 `GetCapability` 时把整张图序列化为 ONNX `ModelProto` 交给宿主加载。宿主加载成功就把全部节点融合为一个节点认领，NPU 与 CPU 之间的划分由宿主 ORT 自己完成；宿主拒绝（无 NPU 后端、算子或 opset 不支持）时不认领任何节点，整图留在客体 CPU EP。 | 按节点跨边界划分：每个分区边界一次 IPC 往返，客体还得复刻宿主 EP 的算子能力表。 |
| 3. 宿主后端 | **宿主使用官方 ORT Android 预编译库，Worker 启动时按 SoC 二选一加载**：高通（`libcdsprpc.so` 可加载）用 `onnxruntime-android-qnn` 构建（QNN HTP + CPU EP）；其余用 `onnxruntime-android` 构建（NNAPI + XNNPACK + CPU EP）。两份 `libonnxruntime.so` 的 SONAME 相同，同一进程只加载一份。 | 源码编译 ORT：CMake 构建，违反单一构建与外部依赖单一来源门禁。宿主改用 LiteRT 执行 ONNX：ONNX→TFLite 转换只能离线在 Python/TensorFlow 环境做，手机上不可行。 |
| 4. 厂商库分发 | **全部打进 APK**（用户决定），厂商覆盖尽力而为（见 §2）。高通 Hexagon `Skel` 库是 ELF32 Hexagon，APK 审计要求 `lib/` 下全是 ELF64，所以它们作为 `ZIP_STORED` 资产随包，首次使用时落盘到 `<filesDir>/inference/qnn/<qnn 版本>/`，由 `ADSP_LIBRARY_PATH` 指给 FastRPC。 | 运行时联网下载：上一版写的“官方 per-SoC 插件归档 URL”不存在；LiteRT 插件本身每个不到 1 MB，体积大头是 QNN 运行库，而用户要求全厂商内置。 |
| 5. 宿客体通道 | 沿用 `decorfs` host UDS：`AF_UNIX SOCK_SEQPACKET` + `SCM_RIGHTS`（`memfd`），控制面 `contracts/proto/rosetta/inference/inference.proto`。gVisor Sentry 零改动。 | 新增 `/dev/asl-npu` 字符设备：多一套 Sentry 驱动与 `ioctl`，内部仍要再转一道 socket。 |
| 6. 宿主进程 | **独立常驻 Worker `InferenceRole`**（`RoleKey("inference")`、`retainSelf = true`，与 `AudioRole` 同型）。NPU 驱动崩溃或 LMK 只杀这个 Worker；客体 EP 断线后自动重连并重新加载（§6.1）。 | 按容器派生 Worker：多进程同时占 HTP 上下文，同一模型重复编译。 |
| 7. 容器接入 | 显式标签 `--label dev.rosetta.inference=true`（与 `dev.rosetta.audio=true` 对称），引擎只读 bind 挂载 socket 目录。**不注入任何环境变量**：插件按固定绝对路径 `/mnt/asl/opt/inference/lib/libasl_ort_ep.so` 注册，socket 路径固定为 `/mnt/asl/run/inference/server`。 | 注入 `LD_LIBRARY_PATH`/`PYTHONPATH` 让同名代理库顶替官方库：只对 C ABI 代理路线有意义，还影响容器里所有程序。 |
| 8. LiteRT | **降为 §9 Phase 3 的可选第二表面**：只服务已有 `.tflite` 模型，以及联发科/Google Tensor NPU 的一等支持；复用同一 Role、通道与生命周期。**开工前需用户确认。** | — |

### 0.2 上一版（LiteRT 主路线）中已撤回的说法

实施时不要沿用下列内容：

| 上一版写法 | 核实结果 |
| --- | --- |
| “LiteRT 2.2+ 稳定 C ABI” | 2.2.0 只是开始给 `libLiteRt.so` 等模块记录 ABI 版本；2.4.0 把 Dispatch/CompilerPlugin 改成版本化接口表（对树外后端是破坏性变更）并收窄了导出符号。C++ SDK 不直接调 C 函数，而是经 `LiteRtRuntimeCApiStruct`（`litert/c/internal/litert_runtime_c_api.h`，`LITERT_RUNTIME_ABI_VERSION "1.7.0"`，180 项函数指针）。 |
| “header-only LiteRT C++ API” | C++ SDK（`litert_cc_sdk`）是头文件加 wrapper 源码，经 `litert::internal::RuntimeProxy` 调函数表。 |
| “`ai-edge-litert` wheel 自带 `$ORIGIN` `libLiteRt.so` 无法被覆盖” | wheel（2.4.1 aarch64）确实带 `libLiteRt.so`，但 Python 扩展只依赖 `libpywrap_litert_common.so`（13 MB，零个未定义 `LiteRt*` 符号，运行时静态在内），根本不经过 `libLiteRt.so`。 |
| “厂商 NPU 插件 40–100+ MB，绝不打入 APK” | LiteRT 插件（`libLiteRtDispatch_*`、`libLiteRtCompilerPlugin_*`）每个 0.2–1 MB；体积来自高通 QNN 运行库（§7.3）。 |
| `LiteRtIsFullyAccelerated` | 实际名 `LiteRtCompiledModelIsFullyAccelerated`。 |
| “6 组核心 RPC” | 当时列出的是 7 种请求。 |
| 协议预留 `BACKING_EXTERNAL_AHB`、`external_handle`、`has_acquire_fence` 等阶段三字段，`protocol_version` 字段 | 违反仓库“无消费者字段不提交、不做向后兼容”规则；宿主与客体出自同一 APK，无需版本协商。 |
| `SO_PEERCRED` 校验同 App UID | 连接方永远是同 UID 的 Sentry 进程，校验恒真。 |
| 多容器按 SHA-256 共享只读权重 | 宿主 memfd 只带 `F_SEAL_SHRINK|F_SEAL_GROW`，客体加载后仍能改内容，共享会让一个容器改坏另一个容器的结果。第一期不跨连接共享会话，SHA-256 只作编译缓存键。 |
| 内存配额 `min(avail*35%, 1.5 GiB)`、后端并发信号量、`Dormant` 15–25 MB | 没有测量依据，删除；先测再定。 |
| LiteRT `#11250` | 属实：同一目录有多个 `libLiteRtDispatch_*.so` 时只加载第一个（`litert/runtime/dispatch/litert_dispatch.cc`），编译插件同类问题是 `#12362`。只影响 Phase 3。 |

---

## 1. 已核实事实

### 1.1 仓库（HEAD `c4eecb19`）

- `runtime/core/sentry/pkg/sentry/fsimpl/decorfs/vfs_socket.go` 支持 host UDS 的 `SOCK_STREAM`/`SOCK_DGRAM`/`SOCK_SEQPACKET`；`runtime/core/sentry/pkg/engine/runtime.go` 默认给所有容器设 `dev.gvisor.flag.host-uds=open`。
- `decorfs/scm_sender.go` 的 `hostRightsExporter` 把客体 memfd（tmpfs 提升出的宿主 memfd）、eventfd、管道和实现 `HostFD() int` 的文件经 `SCM_RIGHTS` 发给宿主。
- **memfd 提升会拷贝已有内容**：`3rdparty/gvisor/pkg/sentry/fsimpl/tmpfs/regular_file.go` 的 `prepareHostMemFD` 在第一次发送时新建宿主 memfd，用 `copyDataToHostFDLocked` 把现有数据整份拷过去，之后客体映射直接落在宿主 memfd 上。所以客体必须**先 `ftruncate` 并发送空 memfd（`AttachMemory`），再写入内容**；先写后发会多一次全量拷贝，峰值内存翻倍。
- 封印：提升时（1259 行）与提升后 `AddSeals`（1139–1141 行）只把 `F_SEAL_SHRINK|F_SEAL_GROW` 转给宿主，不转 `F_SEAL_WRITE`。宿主映射前检查这两个封印，防止客体截断导致 `SIGBUS`。
- 音频参照：`AudioRole`（`runtime/audio/android/src/main/kotlin/com/github/rosetta/sys/audio/AudioRole.kt`）是独立常驻 Worker，`retainSelf = true`，`@AutoService(RoleFactory::class)` 注册；`Endpoint::reserve`（`runtime/audio/native/src/endpoint.rs`）对固定目录持 flock、保留目录 inode、只重建 socket 文件，当前硬编码 socket 名 `native`；引擎 `configureAudio` 建 `<dataDir>/files/audio`（0700）与 `.../audio/pulse`（0755），以 `bind,ro` 挂到 `/mnt/asl/run/pulse`。
- bindgen：`cargo_build_script` + `@crates//:bindgen` + `//bazel/toolchains/ndk:{clang,libclang_files,libclang_runtime_files}`。宿主例子 `runtime/audio/native/BUILD.bazel`，客体例子 `guest/graphics/egl/BUILD.bazel`（加 `@linux_arm64_gnu_sysroot//:sysroot`）。
- prost：宿主 `runtime/display/native` 与客体 `guest/graphics/agent` 共用 `contracts/proto/rosetta/display/agent.proto`，`prost-build` + `//bazel/rules:protoc`。新 `.proto` 要加进 `contracts/proto/BUILD.bazel` 的 `exports_files`；buf lint 为 `STANDARD`，已豁免 `ENUM_VALUE_PREFIX` 与 `ENUM_ZERO_VALUE_SUFFIX`。
- `//bazel/lint:no_handwritten_c_ffi` 只禁止手写 `extern "C" { ... }` 导入块；`#[unsafe(no_mangle)] pub extern "C" fn` 导出不受影响。新 Rust 源码目标要加入 `bazel/lint/BUILD.bazel` 的 `_RUST_2024_TARGETS`。
- `bazel/rules/apk_audit.py` 要求 APK 内全部 `lib/*.so` 为 ELF64、`PT_LOAD` 对齐 ≥ 16 KB、`ZIP_STORED`。`bazel/rules/elf_audit.py`（`android_elf_audit`）检查 16 KB 对齐、无 `DF_STATIC_TLS` 和 API 29 符号闭包，不检查 SONAME。
- `remote_deps.file`/`remote_deps.archive`（`bazel/rules/remote_deps.bzl`）把 SHA-256 写进 `MODULE.bazel.lock` 的 facts。`bazel/rules/aar_prefab.bzl` 已有从 AAR 抽取内容的规则可参照。
- 客体 ELF 检查（`guest/graphics/pack_bundle.py`）：glibc 符号版本上限 `GLIBC_2.38`。
- 共享真机 `ERLDU19614006718`：华为 YAL-AL10，麒麟 980，API 29；`ro.soc.manufacturer`/`ro.soc.model` 为空（API 31 才有），`ro.board.platform=kirin980`；有 NNAPI 1.0/1.1 HAL `ipuadaptor`（NPU）与 `/vendor/lib64/libOpenCL.so`。**手头没有高通、联发科或 Tensor 真机。** 用设备前按共享规则先看 `/proc/loadavg`。

### 1.2 上游（2026-12 核实）

- **ORT**：最新 1.32.0（2026-11-13）；PyPI `onnxruntime` 1.32.0 有 `manylinux_2_28_aarch64` wheel。插件 EP 的 `RegisterExecutionProviderLibrary` 自 1.22 起提供；`OrtEpApi::CreateHardwareDevice`（插件创建虚拟 NPU 设备，供 `PREFER_NPU` 选择）自 1.24 起提供；图访问 `Graph_*`/`Node_*`/`ValueInfo_GetInitializerValue` 与 `AddExternalInitializersFromFilesInMemory` 都在 C API 中。OrtGraph→ONNX proto 的参考实现是 ORT 仓库 `include/onnxruntime/core/providers/utils/ort_graph_to_proto.h`（C++）。Python 用法范例见 ORT 仓库 `plugin-ep-cuda/python/onnxruntime_ep_cuda/README.md`。
- **ORT Android（Maven Central）**：
  - `com.microsoft.onnxruntime:onnxruntime-android:1.32.0`：arm64 `libonnxruntime.so` 36.3 MB，含 CPU/XNNPACK/NNAPI/WebGPU EP，minSdk 24，`PT_LOAD` 对齐 0x4000，`DT_NEEDED` 只有 libc/libm/libdl/liblog/libandroid。
  - `com.microsoft.onnxruntime:onnxruntime-android-qnn:1.29.0`（最新）：arm64 `libonnxruntime.so` 24.0 MB，含 CPU/QNN EP、不含 NNAPI，对齐 0x4000；POM 依赖 `com.qualcomm.qti:qnn-runtime:2.42.0`。
  - 两个 AAR 都带 `headers/`（`onnxruntime_c_api.h`、`onnxruntime_ep_c_api.h` 等）。
- **QNN 运行库** `com.qualcomm.qti:qnn-runtime:2.42.0`（63 MB 压缩，189 MB 解压，Maven Central 最新已到 2.53.0，但必须与 ORT-QNN 1.29.0 POM 一致用 2.42.0）：`libQnnHtp.so` 2.6 MB、`libQnnHtpPrepare.so` 83.7 MB（设备端编译必需）、`libQnnSystem.so` 2.7 MB、`libQnnHtpV{68,69,73,75,79,81}Stub.so` 各 0.6–0.7 MB、`libQnnHtpV{68,69,73,75,79,81}Skel.so` 9.1–17.1 MB（ELF32 Hexagon）。另有 `libQnnDsp*`/`libQnnGpu.so`，本计划不用。AArch64 库都按 16 KB 对齐；`Stub` 库 `DT_NEEDED` 含 vendor 库 `libcdsprpc.so`。POM 许可证名为 “Qualcomm AI Hub Model License”，AAR 内附 `LICENSE.pdf` 与 `NOTICE.txt`。
- **NNAPI**：Android 15 起官方标为弃用，但仍随系统提供；新机的厂商驱动可能缺失或覆盖面小，这正是“尽力而为”的部分。
- **LiteRT**（只在 Phase 3 用）：最新 2.4.2。GCS 有按版本固定的单文件预编译 `https://storage.googleapis.com/litert/binaries/<ver>/android_arm64/`（`libLiteRt.so`、`libLiteRtClGlAccelerator.so`、`libLiteRtDispatch_{Qualcomm,MediaTek,GoogleTensor}.so`、`libLiteRtCompilerPlugin_{Qualcomm,MediaTek,google_tensor}.so`）；`binaries/latest/` 不固定，不能用。Maven `com.google.ai.edge.litert:{litert,litert-gpu,litert-npu-runtime-qualcomm,litert-npu-runtime-mediatek,litert-npu-runtime-google-tensor}`，NPU 包只含插件和 `<uses-native-library>` 声明（联发科声明 24 个 `*.mtk.so`）。Google Tensor 只支持 AOT 预编译模型。

---

## 2. 厂商覆盖（尽力而为）

| SoC | 宿主路径 | 模型要求 | 状态 |
| --- | --- | --- | --- |
| 高通骁龙，HTP v68–v81 | ORT QNN 构建 + QNN HTP | QDQ 量化（INT8/INT16）效果最好，FP16 可用；设备端编译，结果写 EPContext 缓存 | 一等支持；需要高通真机验收（暂无设备） |
| 联发科天玑 | ORT 标准构建 + NNAPI | NNAPI 驱动支持的算子 | 尽力而为；一等支持要等 Phase 3 LiteRT |
| Google Tensor | ORT 标准构建 + NNAPI | 同上 | 尽力而为；LiteRT 也只支持 AOT 模型 |
| 三星 Exynos、华为麒麟及其他 | ORT 标准构建 + NNAPI | 同上 | 尽力而为；麒麟 980（NNAPI 1.1）是手头可测设备 |
| 无 NPU、模拟器、NNAPI 只有参考实现 | 宿主报告无后端 | — | 客体 EP 不注册设备，程序全在客体 CPU EP |

NNAPI 会话设 `NNAPI_FLAG_CPU_DISABLED`，不用 NNAPI 参考 CPU 实现；NNAPI 不接的节点由宿主 ORT CPU EP 执行。只要宿主有 NPU 后端就认领整图，部分节点落在宿主 CPU 上可以接受（宿主 CPU 是原生 ARM64）；Phase 1 测量 NPU 覆盖率低时整图转发是否比客体 CPU 慢，再决定是否加覆盖率门槛。

---

## 3. 架构总览

```mermaid
flowchart TB
    subgraph Guest["Linux 容器（--label dev.rosetta.inference=true）"]
        App["Python onnxruntime / C/C++ / Rust ort 程序"]
        Ort["官方 ORT ≥ 1.24（容器自带）"]
        Ep["/mnt/asl/opt/inference/lib/libasl_ort_ep.so<br/>Rust cdylib · 插件 EP · 整图认领"]
        Cpu["客体 ORT CPU EP（宿主拒绝时整图回落）"]
        Cli["/mnt/asl/opt/inference/bin/asl-inference-info"]
        App --> Ort
        Ort -->|"RegisterExecutionProviderLibrary"| Ep
        Ort --> Cpu
    end

    subgraph IPC["decorfs host UDS（Sentry 零改动）"]
        Sock["/mnt/asl/run/inference/server<br/>SOCK_SEQPACKET + SCM_RIGHTS(memfd)<br/>contracts/proto/rosetta/inference/inference.proto"]
    end

    subgraph Host["Android InferenceRole（独立常驻 Worker）"]
        Role["InferenceRole.kt · retainSelf=true"]
        Srv["librosetta_inference.so<br/>Rust · Tokio · bindgen ORT C API"]
        OrtStd["libonnxruntime.so（标准构建）<br/>NNAPI + XNNPACK + CPU"]
        OrtQnn["libonnxruntime_qnn.so（QNN 构建）<br/>QNN HTP + CPU"]
        Qnn["libQnnHtp/Prepare/System/Stub（lib/）<br/>Skel → filesDir（ADSP_LIBRARY_PATH）"]
        Role <-->|"UniFFI suspend"| Srv
        Srv -->|"非高通：dlopen"| OrtStd
        Srv -->|"高通：dlopen"| OrtQnn
        OrtQnn --> Qnn
    end

    Ep --> Sock --> Srv
    Cli --> Sock
```

会话建立与推理时序：

```mermaid
sequenceDiagram
    participant O as 客体 ORT
    participant E as libasl_ort_ep.so
    participant H as InferenceRole
    O->>E: GetSupportedDevices
    E->>H: QueryCaps
    H-->>E: Caps（后端列表，空表示无 NPU）
    E-->>O: 虚拟 NPU 设备（无后端时不返回设备）
    O->>E: GetCapability(graph)
    E->>E: OrtGraph → ModelProto，权重写入 weights memfd
    E->>H: AttachMemory(空 memfd) → 写入 → LoadModel
    H-->>E: ModelLoaded 或 UNSUPPORTED
    E-->>O: 认领全部节点 / 不认领
    O->>E: Compile → Compute(inputs)
    E->>H: Run（输入在 arena memfd）
    H-->>E: RunDone（输出偏移与形状）
    E-->>O: 输出张量
```

---

## 4. 宿主侧设计（`runtime/inference/`）

### 4.1 目录与模块边界

与 `runtime/audio/` 平行，单向依赖：`app -> runtime/inference`，`runtime/inference/android` 只依赖 `//framework/worker/runtime` 与 `//framework/binder/*`，不依赖 `//runtime/core/android` 与 `//app`。

```text
runtime/inference/
├── AGENTS.md                      # 模块约定（配 CLAUDE.md 软链），并在根 AGENTS.md 表格登记
├── android/                       # 包 com.github.rosetta.sys.inference
│   ├── BUILD.bazel                # kt_android_module + uniffi_android_library（照 runtime/audio/android）
│   ├── consumer-rules.pro         # 照抄音频的 JNA/UniFFI 保留规则
│   └── src/main/
│       ├── AndroidManifest.xml    # <uses-native-library android:name="libcdsprpc.so" android:required="false"/>
│       └── kotlin/com/github/rosetta/sys/inference/
│           ├── InferenceRole.kt   # @AutoService(RoleFactory::class)，RoleKey("inference")，retainSelf = true
│           ├── InferenceControl.kt# @BinderService：socketPath()、caps() 诊断
│           └── InferenceSession.kt# 挂在 Role 作用域上的原生服务句柄
└── native/
    ├── BUILD.bazel                # rust_shared_library + cargo_build_script(bindgen) + android_elf_audit
    ├── Cargo.toml
    ├── build.rs                   # bindgen：ORT C 头文件、NDK NeuralNetworks.h；prost：inference.proto
    ├── uniffi.toml
    └── src/
        ├── lib.rs                 # UniFFI 导出 InferenceServer（open / caps / shutdown）
        ├── ort.rs                 # OrtApi 安全封装：Env / SessionOptions / Session / Value
        ├── backend.rs             # SoC 探测、选择 ORT 构建、Skel 落盘、NNAPI 设备枚举
        ├── server.rs              # accept 循环、每连接一个任务、空闲计时
        ├── connection.rs          # 每连接状态：memory 表、model 表、请求分派
        └── wire.rs                # SEQPACKET 收发与 SCM_RIGHTS 解析
```

`Endpoint::reserve` 是同一职责的第二个使用者：把它从 `runtime/audio/native/src/endpoint.rs` 移到共享 Rust crate（如 `framework/endpoint/`），socket 文件名改为参数，音频与推理共用；不复制一份。

命名：宿主侧 `InferenceRole`、`librosetta_inference.so`、宿主目录 `<filesDir>/inference/`、标签 `dev.rosetta.inference`；客体可见表面统一 `asl`：`/mnt/asl/run/inference/server`、`/mnt/asl/opt/inference/`、`libasl_ort_ep.so`、EP 名 `AslNpu`、设备厂商名 `ASL`、`asl-inference-info`。

### 4.2 生命周期

| 状态 | 进入条件 | 持有资源 |
| --- | --- | --- |
| Dormant | `bound()`：探测后端（不加载 ORT）、`Endpoint::reserve`、监听 `<filesDir>/inference/run/server` | socket、探测结果 |
| Active | 第一个 `LoadModel`：`dlopen` 选中的 ORT 构建，创建 `OrtEnv` | `OrtEnv`、各连接的会话与映射 |
| IdleGrace | 最后一个连接断开 | 同 Active，计时 30 s；期间有新 `LoadModel` 则回到 Active |
| Dormant | 30 s 到期 | 释放 `OrtEnv`；ORT 库保持映射（ORT 不支持干净卸载，代码页是文件页，常驻成本可忽略） |

- 目录 `<filesDir>/inference/run/` 永久保留并持 flock，Worker 重启只重建 `server` 文件，已运行容器的 bind 挂载不失效。
- 连接断开立即释放该连接的全部会话、映射与 FD。
- 不做内存配额和主动淘汰：会话属于客体连接，宿主不能单方面释放。内存压力由 Worker 进程隔离承担，Worker 被杀后客体 EP 重连并重新加载（§6.1）。

### 4.3 后端选择（`backend.rs`）

1. **高通**：`dlopen("libcdsprpc.so")` 成功即判为高通（需要 Manifest 的 `<uses-native-library>`）。用能力判断而不是平台名列表：API 29/30 没有 `ro.soc.*`，`ro.board.platform` 是代号，列表难维护。`ro.soc.manufacturer`/`ro.soc.model`/`ro.board.platform` 只写进 `Caps.soc` 供诊断。
   - 加载 `libonnxruntime_qnn.so`，QNN EP 选项 `backend_path=libQnnHtp.so`；`libQnnHtp.so` 按 SoC 自行加载对应的 `libQnnHtpV*Stub.so`。
   - QNN 后端初始化失败（如 HTP 低于 v68）时报告无后端。该构建没有 NNAPI，不再尝试其他路径。
2. **其他 SoC**：用 NDK `ANeuralNetworks_getDeviceCount`/`ANeuralNetworksDevice_getName`（API 29）枚举设备，排除 `nnapi-reference`；有剩余设备就加载 `libonnxruntime.so` 并对会话启用 NNAPI EP，否则报告无后端。
3. 同一 Worker 进程只加载一个 ORT 构建。两个构建 SONAME 都是 `libonnxruntime.so`，按不同文件名 `dlopen`；bionic 对按名加载的去重比较的是请求名，只加载一份时不冲突。`librosetta_inference.so` 不对 ORT 建 `DT_NEEDED`，只经 `dlsym("OrtGetApiBase")` 取函数表。
4. 宿主请求的 `ORT_API_VERSION` 取两个构建的较小者（1.29 → 29），bindgen 用 `onnxruntime-android-qnn:1.29.0` AAR 的 `headers/`。

### 4.4 QNN 落盘与编译缓存

- Skel 资产路径 `assets/inference/qnn/hexagon-v<N>/libQnnHtpV<N>Skel.so`；首次选中 QNN 时复制到 `<filesDir>/inference/qnn/2.42.0/`：写临时目录、`fsync`、`chmod 0444`、`rename` 发布。目录已存在即直接使用，不做运行时 SHA 校验（APK 已签名）。
- 加载 QNN 前在 Worker 进程内 `setenv("ADSP_LIBRARY_PATH", <该目录>)`（分号分隔列表）。这是宿主进程环境，不影响客体。
- EPContext 编译缓存用 ORT 标准会话配置：`ep.context_enable=1`、`ep.context_file_path=<codeCacheDir>/inference/epctx/<key>.onnx`。`key = SHA-256(ModelProto 字节 ‖ 权重字节 ‖ ORT 版本 ‖ QNN 版本 ‖ ro.soc.model)`。缓存命中直接加载缓存模型。`codeCacheDir` 在应用升级时由系统清空；第一期不做容量上限，Phase 2 测量后再定。

### 4.5 会话与执行

- `LoadModel`：宿主检查两个 memfd 的 `F_SEAL_SHRINK|F_SEAL_GROW` 后 `mmap(PROT_READ, MAP_SHARED)`；`CreateSessionFromArray(ModelProto)`，权重经 `AddExternalInitializersFromFilesInMemory` 按固定 location 名 `asl-weights` 引用映射区（零拷贝）；映射保持到会话释放。图优化级别 `ORT_ENABLE_ALL`。
- `Run`：输入用 `CreateTensorWithDataAsOrtValue` 直接包住 arena 映射（零拷贝）；输出由宿主 ORT 分配，运行后按顺序拷进客体指定的 arena 输出区，返回每个输出的偏移、形状、类型。输出区不够时返回 `STATUS_RESOURCE_EXHAUSTED` 与所需字节数。
- 每个连接内请求串行处理；连接之间并行（阻塞调用放在 `spawn_blocking`）。NPU 争用交给驱动和 ORT，先不加调度层，Phase 2 测量多会话争用后再定。
- 第一期每个连接独立加载会话，不跨连接共享（见 §0.2）。

---

## 5. 协议（`contracts/proto/rosetta/inference/inference.proto`）

每条 `SOCK_SEQPACKET` 报文恰好一个 `Request` 或 `Response`，上限 64 KiB；模型、权重和张量数据全部放在经 `SCM_RIGHTS` 附带的 memfd 里。Rust 两侧都用 `prost-build` + `//bazel/rules:protoc` 生成（照 `agent.proto` 的接法）。宿主对未知枚举值、越界偏移、缺失封印一律返回 `STATUS_INVALID_ARGUMENT`。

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
  repeated Backend backends = 1;     // 空表示没有 NPU，客体 EP 不注册设备
  string soc = 2;                    // 诊断用，如 "QTI/SM8650"、"kirin980"
  string ort_version = 3;
  repeated string npu_devices = 4;   // NNAPI 设备名或 QNN HTP 架构，诊断用
}

message AttachMemory {
  repeated uint64 sizes = 1;         // 每个 memfd 的字节数；客体发送时内容为空，发送后再写
}

message MemoryAttached {
  repeated uint32 ids = 1;
}

message DetachMemory {
  uint32 id = 1;
}

message LoadModel {
  uint32 model_memory = 1;           // ModelProto 所在 memory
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

## 6. 客体侧设计（`guest/inference/` → `/mnt/asl/opt/inference/`）

### 6.1 插件 EP `libasl_ort_ep.so`

纯 Rust `cdylib`（edition 2024，`-Crelocation-model=pic`，平台 `//bazel/platforms:linux_arm64_gnu`，`DT_NEEDED` 只有 glibc），只导出 `CreateEpFactories` 与 `ReleaseEpFactory`。不链接 `libonnxruntime.so`：全部调用经 ORT 传入的 `OrtApiBase` 函数表。

- **绑定**：bindgen 处理 `onnxruntime-linux-aarch64-1.24.4.tgz`（`remote_deps.archive`，只用 `include/`）里的 `onnxruntime_c_api.h` 与 `onnxruntime_ep_c_api.h`。请求 `GetApi(24)`，返回空（客体 ORT < 1.24）时 `CreateEpFactories` 返回错误状态，ORT 照常运行、只是没有这个 EP。
- **工厂**：EP 名 `AslNpu`，厂商 `ASL`。`GetSupportedDevices` 用短连接发 `QueryCaps`；`backends` 非空时用 `CreateHardwareDevice(OrtHardwareDeviceType_NPU, ...)` 建一个虚拟 NPU 设备（元数据写 `soc` 与后端名）并 `CreateEpDevice`；为空或 socket 不存在时不返回设备。
- **`CreateEp`**：每个 ORT 会话一个 `OrtEp` 实例，持有自己的连接（懒连接）和一把互斥锁，同一会话的并发 `Run` 在 EP 内串行。
- **`GetCapability(graph)`**：
  1. 只处理顶层图；嵌套子图（控制流体）的调用不认领。
  2. 图输入输出含字符串或非张量类型时不认领。
  3. 把 OrtGraph 序列化为 ONNX `ModelProto`：节点、属性、值信息、opset 导入照 ORT 的 `ort_graph_to_proto.h` 用 Rust 重写；`onnx.proto` 从固定版本的 ONNX 发布包经 `remote_deps` 获取，prost 生成。初始化器的数据写进一个 weights memfd，proto 内标为外部数据（location `asl-weights` + offset/length）。
  4. 先 `AttachMemory`（发送空 memfd），再写入 proto 与权重，再 `LoadModel`。成功就用 `EpGraphSupportInfo_AddNodesToFuse` 认领全部节点；失败不认领，并经 ORT logger 记录宿主返回的 `message`（同一图只记一次）。
  5. ORT 可能对同一图多次调用 `GetCapability`：按图身份缓存已加载的 `model`。
- **`Compile`**：为融合节点生成 `OrtNodeComputeInfo`，绑定 `model` 句柄和输出名顺序。
- **`Compute`**：读输入张量，必要时扩大 arena（新 memfd，走 `AttachMemory`，旧的 `DetachMemory`），拷贝输入，发 `Run`；收到 `STATUS_RESOURCE_EXHAUSTED` 时按 `required_bytes` 扩容重试一次；用 `KernelContext_GetOutput` 按返回形状分配输出并拷回。
- **断线恢复**：`EPIPE`/`ECONNRESET` 时重连，用仍持有的同一批 memfd 重新 `AttachMemory` + `LoadModel`，再重试当前 `Run` 一次；仍失败返回 `ORT_EP_FAIL`。
- 已知成本：客体 ORT 自己仍持有一份权重，宿主 weights memfd 是第二份，QNN 编译结果是第三份。第一期接受，Phase 1 记录各模型的 PSS，再决定是否对外部数据模型走文件 FD 直通。

### 6.2 用户用法（写进正式文档）

```python
import onnxruntime as ort

ort.register_execution_provider_library("AslNpu", "/mnt/asl/opt/inference/lib/libasl_ort_ep.so")
devices = [d for d in ort.get_ep_devices() if d.ep_name == "AslNpu"]
opts = ort.SessionOptions()
if devices:
    opts.add_provider_for_devices(devices, {})
session = ort.InferenceSession("model.onnx", sess_options=opts)
```

也可用 `opts.set_provider_selection_policy(ort.OrtExecutionProviderDevicePolicy.PREFER_NPU)`（实施时按所用 ORT 版本核对 Python 名称）。C/C++ 用 `OrtApi::RegisterExecutionProviderLibrary` + `SessionOptionsAppendExecutionProvider_V2`。这是 ORT 对所有非内置 EP 的标准用法，没有免代码注册的机制。

### 6.3 诊断 CLI 与打包

- `asl-inference-info`：Rust 小程序，发 `QueryCaps` 后一行输出连接状态、SoC、后端列表、NPU 设备名与宿主 ORT 版本。与 EP 共用一个客体协议 crate（连接、收发、prost 类型）。
- 构建目标 `//guest/inference:payload`（`ErofsLayerInfo`），在 `app/BUILD.bazel` 的 `mnt_erofs` 中挂到 `opt/inference`：

```text
/mnt/asl/opt/inference/
├── bin/asl-inference-info
├── lib/libasl_ort_ep.so
└── licenses/ASL-GPL-3.0.txt
```

- 构建期检查复用 `guest/graphics/pack_bundle.py` 的逻辑（抽成共享函数，不复制）：AArch64 ELF64、glibc 符号版本 ≤ `GLIBC_2.38`、无 `DF_STATIC_TLS`、`DT_NEEDED` 只有 glibc、`libasl_ort_ep.so` 动态导出只有 `CreateEpFactories`/`ReleaseEpFactory`。

---

## 7. 引擎、打包与依赖

### 7.1 容器引擎改动

| 文件 | 改动 |
| --- | --- |
| `runtime/core/sentry/assets/resources.go` | 新增 `InferenceRunMount = RunMountPath + "/inference"` |
| `runtime/core/sentry/pkg/engine/runtime.go` | 新增 `inferenceAnnotation = "dev.rosetta.inference"` 与 `configureInference`（照 `configureAudio`）：非 `true`/`false` 报错；建 `<dataDir>/files/inference`（0700）与 `.../inference/run`（0755）；`bind,ro` 挂到 `/mnt/asl/run/inference`；更新 `sentrySpec` 注释。不注入环境变量，`exec.go` 不改。 |
| `app/BUILD.bazel` | `mnt_erofs.empty_dirs` 加 `"run/inference"`，`layers` 加 `"//guest/inference:payload": "opt/inference"`；`_NATIVE_LIBS`、`_STORED_ASSET_FILES` 与应用依赖按 §7.2 登记 `//runtime/inference/android` 及其原生库 |

### 7.2 APK 内容

| APK 路径 | 来源 | 审计 |
| --- | --- | --- |
| `lib/arm64-v8a/librosetta_inference.so` | `//runtime/inference/native` | `android_elf_audit`，共享 `libc++_shared.so` 与 `libmimalloc.so` |
| `lib/arm64-v8a/libonnxruntime.so` | `onnxruntime-android-1.32.0.aar` | `android_elf_audit` |
| `lib/arm64-v8a/libonnxruntime_qnn.so` | `onnxruntime-android-qnn-1.29.0.aar` 的 `libonnxruntime.so` 改文件名 | `android_elf_audit` |
| `lib/arm64-v8a/libQnnHtp.so`、`libQnnHtpPrepare.so`、`libQnnSystem.so` | `qnn-runtime-2.42.0.aar` | `android_elf_audit` |
| `lib/arm64-v8a/libQnnHtpV{68,69,73,75,79,81}Stub.so` | 同上 | `android_elf_audit`；`libcdsprpc.so` 不在 API 29 桩中，提供一个只含 Stub 导入符号的审计桩作 `extra_providers`（不打包） |
| `assets/inference/qnn/hexagon-v<N>/libQnnHtpV<N>Skel.so` | 同上 | `ZIP_STORED`；ELF32 Hexagon，不进 `lib/` |
| `assets/licenses/inference/` | ORT `LICENSE`、QNN `LICENSE.pdf`/`NOTICE.txt`、Rosetta GPL | `ZIP_STORED` |

依赖接入：三个 AAR 用 `remote_deps.file` 按 Maven Central 版本化 URL 固定（摘要进 `MODULE.bazel.lock`），新增通用规则从 AAR 抽取 `jni/arm64-v8a/*.so` 与 `headers/`（参照 `bazel/rules/aar_prefab.bzl`，按职责通用命名）。不走 `rules_jvm_external`：这些 AAR 只提供原生库，打包要逐个映射并审计。客体用的 `onnxruntime-linux-aarch64-1.24.4.tgz` 与 ONNX `onnx.proto` 用 `remote_deps.archive`/`remote_deps.file`。新 crate 在 `crate.from_cargo` 登记；不引入新工具链，`no_duplicate_deps` 不受影响。

### 7.3 体积（实测解压大小）

| 部分 | 大小 |
| --- | --- |
| ORT 标准构建 | 36.3 MB |
| ORT QNN 构建 | 24.0 MB |
| QNN AArch64 库（Htp 2.6 + HtpPrepare 83.7 + System 2.7 + 6 个 Stub ≈ 3.9） | ≈ 92.9 MB |
| 6 个 Hexagon Skel（v68–v81） | ≈ 85.3 MB |
| 合计 | **≈ 238 MB**（`.so` 与资产均 `ZIP_STORED`，APK 按此增长） |

体积是用户“全部内置”决定的直接成本，绝大部分来自高通。若用户之后要求缩小，首选改为在高通设备上按固定 SHA-256 从 Maven Central 下载 `qnn-runtime` AAR，其余不变。

### 7.4 许可证（需用户确认）

ORT 是 MIT，可再分发。QNN 运行库的 POM 写 “Qualcomm AI Hub Model License”，再分发条款以 AAR 内 `LICENSE.pdf` 为准；**合入 QNN 库前需用户确认可以随 APK 分发**。确认前 Phase 1 不打包 QNN。

---

## 8. 质量门禁

| 门禁 | 要求 |
| --- | --- |
| `bazel test --build_tests_only //...` | 全绿：`rustfmt_test`、Clippy `-Dwarnings`、`no_handwritten_c_ffi`（零豁免）、`no_duplicate_deps`、Kotlin/Detekt/ktlint/Android Lint、宿主单测 |
| `android_elf_audit` | §7.2 全部 AArch64 库 16 KB 对齐、无 `DF_STATIC_TLS`、API 29 符号闭包 |
| `//app:rosetta_{debug,release}_audit_test`、AAB 审计 | `zipalign -c -P 16 4`、全部 `.so` 与新资产 `ZIP_STORED`、`InferenceRole` 出现在 `META-INF/services/com.github.rosetta.worker.RoleFactory`、`mnt.erofs` 16 KiB |
| `bazel build //app:rosetta_debug //app:rosetta_release` | 通过 |
| 宿主单测 | 协议解析（越界偏移、缺封印、未知枚举）、Endpoint 共享 crate 行为不变 |

---

## 9. 分阶段计划与验收

### 9.1 里程碑

| 阶段 | 范围 | 验收 |
| --- | --- | --- |
| **Phase 1：主干 + NNAPI/CPU** | 1. `inference.proto`；2. `Endpoint` 抽成共享 crate，音频改用；3. `runtime/inference/{native,android}`，只接 ORT 标准构建（NNAPI + CPU）；4. `guest/inference/`（EP、协议 crate、CLI、payload）；5. 引擎标签与挂载；6. APK 打包与审计；7. `//tools/device` 新增 `inference` 子命令（推送测试模型、在容器内跑对照、取回结果），测试模型（如 ONNX Model Zoo 的 MobileNetV2 FP32 与 INT8）经 `remote_deps.file` 固定，不进 APK；8. 正式文档。 | 质量门禁全绿。模拟器（Pixel_9a_2，API 36）：无 NPU，`asl-inference-info` 显示空后端，`get_ep_devices()` 无 `AslNpu`，推理走客体 CPU。麒麟 980 真机：NNAPI 后端生效，输出与客体 CPU EP 对比 FP32 模型最大绝对误差 ≤ 1e-3、INT8 模型 top-1 一致；连续 500 轮“加载 → 推理 10 次 → 卸载”FD 净增长 0、PSS 回到基线 ±5%；推理中 `SIGKILL` 客体进程 1 s 内宿主释放连接资源；杀掉 Worker 后客体 EP 自动恢复；空闲 30 s 后释放 `OrtEnv`。 |
| **Phase 2：高通 QNN** | 用户确认 QNN 许可后：打包 ORT QNN 构建与 QNN 库，`libcdsprpc.so` 判定、Skel 落盘、`ADSP_LIBRARY_PATH`、EPContext 缓存。 | 需要一台骁龙 8 Gen 1 及以后（HTP v69+）的真机，**当前没有**。量化 MobileNetV2 与一个 Transformer 类模型在 HTP 上跑通，精度同 Phase 1 标准；冷编译与缓存命中分别计时；QNN 初始化失败时报告无后端、客体回落 CPU。 |
| **Phase 3（可选，开工前需用户确认）** | a. LiteRT 第二表面：宿主加 LiteRT 后端（Maven `litert`、`litert-gpu`、`litert-npu-runtime-*`，每个厂商的 Dispatch/CompilerPlugin 落到独立目录，规避 `#11250`/`#12362`），客体提供 LiteRT C++ SDK 可用的运行时函数表与 Python 包，覆盖联发科与 Google Tensor 一等 NPU。b. x86_64 客体：为 xta64 中的 x86_64 ORT 构建同一个 EP 的 x86_64 版本，协议不变。 | 另行写验收。 |

### 9.2 真机测量口径

遵守 `docs/testing/performance.md` 与 `docs/testing/validation.md`：只用真机 Release APK 下性能结论，至少 3 轮交替取中位数，首轮冷编译单列，先报绝对耗时再报倍数，原始样本放 `tests/build/reports/inference-<ts>/`。

| 维度 | 口径 |
| --- | --- |
| 端到端分段 | 客体拷入 arena + 发送；宿主收包；宿主 `OrtApi::Run`（`host_run_ns`）；宿主拷出 + 客体拷回；标明未归因部分 |
| 三方对照 | 同一模型同一输入：A 客体 ORT CPU EP；B 宿主 NPU（经插件 EP）；C 原生 Android 进程直接跑同一宿主 ORT 配置（衡量代理开销）。记录冷启、稳态中位数与 P95、分进程 CPU% |
| 覆盖率影响 | NNAPI 只接部分节点时，整图转发相对 A 的快慢；据此决定是否加覆盖率门槛（§2） |
| 内存 | 加载前后客体与 Worker 的 PSS，确认 §6.1 的多份权重成本 |
