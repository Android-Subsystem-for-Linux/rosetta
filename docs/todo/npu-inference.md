# Linux 客体通用 NPU 推理（Agent 执行计划）

本文件属于 `docs/todo/`，写给接手实施的代理。完成或放弃后按仓库约定删除。

## 0. 先读这里

**目标**：Linux 容器里的普通 ONNX Runtime 程序经一个标准接口用上手机 NPU。宿主没有可用 NPU 或未安装对应厂商包时，程序照常在客体 CPU 上运行，不报错、不需要配置。

**方案**：
1. 客体提供一个 ONNX Runtime 插件执行提供程序（plugin EP）`libasl.inference.ort.so`，经 `decorfs` host UDS（P2P D-Bus `dev.asl.Inference1` / `zbus 6.7.0`，与 `CodecRole`/`CameraRole`/`BluetoothRole`/`TpmRole`/`DisplayAgent1` 同构）把整张模型图交给宿主单例角色 `InferenceRole`；宿主拒绝或无后端时整图留在客体 CPU EP。
2. 宿主侧按 **“基础包 + 各厂商独立分包”** 拆分为 Dynamic Feature Split APK（`app/packaging.bzl`），**通过仓库现有 SPI（`ApkServiceLoader` + `@AutoService(InferenceBackendProvider::class)`）发现厂商包**，而不是用 JSON 或 `dlopen` 扫包：
   - **基础包 `split_inference`**（纯 MIT / GPL-3.0）：含 `InferenceRole`、`libasl.inference.so`、基础 `com.microsoft.onnxruntime:onnxruntime-android:1.32.0`（`libonnxruntime.so`，CPU/XNNPACK + NNAPI 遗留回退）与 `assets/features/inference.erofs`；不含任何厂商专有驱动或 Skel。
   - **厂商包（各自完全独立，互不依赖，不进 GPL-3.0 单体 APK）**：`split_inference_qnn`、`split_inference_neuropilot`（可扩展 `split_inference_<vendor>`）。每个厂商包仅含 1 个极小的 `@AutoService(InferenceBackendProvider::class)` Kotlin 类（负责读取自有资产、探测厂商系统库、调 `System.loadLibrary`）+ 该厂商原生库/资产。**`dlopen` 只在最后的 C ABI 边界由 ORT `RegisterExecutionProviderLibrary` / `OrtGetApiBase` 使用，不用于分包发现。**
3. `runtime/core/go/` 只在 `mountspec/paths.go` 与 `boot/resources.go` 登记 `features/inference.erofs` 按需懒挂载，不改 syscall、VFS 或 memfd 核心路径。

```mermaid
flowchart LR
    subgraph Guest["Linux 容器（--label dev.asl.inference=true）"]
        App["程序 + 官方 ORT ≥ 1.24"] --> Ep["libasl.inference.ort.so"]
        App --> Cpu["客体 CPU EP（回落）"]
    end
    Ep -->|"/mnt/asl/run/inference/server<br/>P2P D-Bus (zbus) + memfd FD"| Srv
    subgraph Base["base（< 2 KB 接口）"]
        Api["backend_api: InferenceBackendProvider"]
    end
    subgraph CoreSplit["split_inference（基础推理分包）"]
        Srv["InferenceRole / libasl.inference.so"] --> Ort["libonnxruntime.so<br/>（ORT 1.32.0，CPU/XNNPACK + NNAPI）"]
    end
    subgraph Vendors["各自独立的厂商分包（SPI 注册）"]
        Qnn["split_inference_qnn<br/>QnnBackendProvider + QNN EP + QnnHtp*.so + skel.tar.zst"]
        Np["split_inference_neuropilot<br/>NeuroPilotBackendProvider + NeuroPilot EP + op_capability"]
    end
    Qnn -.->|"@AutoService"| Api
    Np -.->|"@AutoService"| Api
    Srv -->|"ApkServiceLoader 发现"| Api
    Ort -->|"RegisterExecutionProviderLibrary"| Qnn
    Ort -->|"RegisterExecutionProviderLibrary"| Np
    Ort -->|"无匹配厂商包时尽力而为"| Nnapi["NNAPI（Android 15 起弃用）"]
```

**已核查的许可证结论**（主仓 `//:LICENSE` 为 `GPL-3.0-only`）：

| 组件 | 许可证（已核实来源） | 结论与约束 |
| --- | --- | --- |
| `com.microsoft.onnxruntime:onnxruntime-android:1.32.0` | **MIT**（Maven POM） | 可直接随 `split_inference` 与单体包分发，兼容 GPL-3.0 |
| `com.qualcomm.qti:onnxruntime-android-qnn:2.9.0` | **MIT**（Maven POM） | 可直接随 `split_inference_qnn` 分发，兼容 GPL-3.0 |
| `com.qualcomm.qti:qnn-runtime:2.53.0` | **Qualcomm AI Stack License**（AAR 内 `LICENSE.pdf` 原文，147 KB；POM 链接为同系 `AI Model Hub License` v1） | **允许随应用集成并分发**：第 1(iv) 条明确允许仅以目标码形式随应用分发/再许可（禁止独立分发 SDK）；须保留 `LICENSE.pdf` 与 `NOTICE.txt`（§2(b)）、禁逆向（§2(a)）、遵守禁止/高风险 AI 用途条款（§2(d)(e)）与 EAR 出口管制（§10(f)）；§10(h)(d) 明确不构成开源贡献。因此 **`split_inference_qnn` 不得合入 GPL-3.0 单体包**，仅作独立可选专有附加分包分发（仅由 MIT 的 `libonnxruntime_providers_qnn.so` 加载，不链入任何 GPL-3.0 `.so`） |
| `onnxruntime/onnxruntime-ep-neuropilot` v0.4.0（源码与 `libonnxruntime_providers_neuropilot.so`） | **MIT**（仓库 `LICENSE`） | 允许随 `split_inference_neuropilot` 分发（Release tar 包内未附 `LICENSE`，打包时从源码 tag `v0.4.0` 抽取） |
| `libneuron_op_capability.so`（v0.4.0 Release 闭源预编译库） | **无独立授权文件**（README 标明 closed-source，两个 v0.4.0 tar 包内均无 `LICENSE`/`NOTICE`） | **唯一真实的版权阻塞项**：本地开发/测试可从 GitHub Releases 拉取；**公开发布含该 `.so` 的 `split_inference_neuropilot` 前，须向 `onnxruntime/onnxruntime-ep-neuropilot` 维护者/联发科取得书面二进制再分发许可**（开 issue 索取 `LICENSE`/`NOTICE`） |

**从哪开始**：按 §6.1 做 Phase 1（基础包 `split_inference` + NNAPI/CPU 回退），每步一个独立提交。

**设备**：共享真机 `ERLDU19614006718` 是麒麟 980（API 29，NNAPI 1.1 NPU 驱动 `ipuadaptor`），只能验证 NNAPI 路径；用前先看 `/proc/loadavg`。正确性验证用模拟器 `Pixel_9a_2`（API 36）。Phase 2a 需要骁龙 8 Gen 1 或更新真机，Phase 2b 需要带 NeuroPilot / Neuron 运行库的联发科天玑真机，目前均无。

---

## 1. 组成、分包与流程

| 组件 | 位置 | 归属分包 | 职责 |
| --- | --- | --- | --- |
| 协议 | `contracts/dbus/src/inference.rs` | 编译期共享 | 单源 P2P D-Bus 契约 `dev.asl.Inference1`（`/dev/asl/Inference`），自动生成 `InferenceProxy` 与内省 XML（§3） |
| 后端 SPI 契约 | `runtime/inference/kotlin/api/`（`//runtime/inference/kotlin:backend_api`） | `base` | 极薄纯 Kotlin 接口 `InferenceBackendProvider`（照 `//runtime/core/kotlin:driver_api`，无 ORT/厂商依赖、无 `.so`） |
| 宿主原生服务 | `runtime/inference/rust/` → `libasl.inference.so` | `split_inference` | 基于 `//framework/dbus`（`P2pDbusServer`、`AuthMode::Anonymous`）监听 socket、加载基础 ORT、注册已准备好的 plugin EP、执行会话 |
| 宿主 Kotlin 角色 | `runtime/inference/kotlin/core/`（包 `com.github.asl.sys.inference`） | `split_inference` | `InferenceRole`（`idleTimeout = null`，与 `AudioRole` 同型）、`InferenceDriver`、`InferenceControl`、`ApkServiceLoader` 发现后端 |
| 高通厂商包 | `runtime/inference/kotlin/qnn/` + `bindings/qnn/` | `split_inference_qnn`（不进单体包） | `QnnBackendProvider`（解压 Skel、`ADSP_LIBRARY_PATH`、`System.loadLibrary`）、`onnxruntime-android-qnn:2.9.0` + `qnn-runtime:2.53.0` |
| 联发科厂商包 | `runtime/inference/kotlin/neuropilot/` + `bindings/neuropilot/` | `split_inference_neuropilot`（不进单体包） | `NeuroPilotBackendProvider`（探测 `libneuronusdk_adapter.mtk.so`、`System.loadLibrary` 预热）、预编译 v0.4.0 两个 `.so` |
| 客体插件 EP | `guest/inference/` → `/mnt/asl/opt/inference/lib/libasl.inference.ort.so` | `split_inference`（`features/inference.erofs`） | 向客体 ORT 报告虚拟 NPU、整图认领、转发执行 |
| 客体诊断 CLI | `/mnt/asl/opt/inference/bin/asl-inference-info` | `split_inference`（`features/inference.erofs`） | 打印连接状态、SoC、后端、已安装厂商包与宿主 ORT 版本 |
| 路径常量与懒挂载 | `runtime/core/go/mountspec/paths.go`、`runtime/core/go/sentry/pkg/sentry/boot/resources.go` | `base` | 登记 `InferenceRunMount` 与 `features/inference.erofs` 按需懒挂载 |
| 缺包检测登记 | `runtime/core/kotlin/.../ContainerDriverRegistry.kt` | `base` | 在 `DEFAULT_FEATURE_ANNOTATIONS` 登记 `dev.asl.inference` |
| 引擎标签与挂载 | `runtime/engine/go/runtime.go` | `base` | 标签 `dev.asl.inference=true` 时创建 `<dataDir>/run/inference`（`Chmod 0o755`）并只读挂至 `/mnt/asl/run/inference` |
| 分包与 manifest | `app/packaging.bzl`、`app/BUILD.bazel`、`app/base/src/main/res/values{,-zh}/strings.xml` | 构建编排 | 登记 3 个分包；`base` 按厂商独立聚合 `<uses-native-library android:required="false"/>` |

一次会话的流程：

```mermaid
sequenceDiagram
    participant O as 客体 ORT
    participant E as libasl.inference.ort.so
    participant H as InferenceRole
    O->>E: GetSupportedDevices
    E->>H: query_caps
    H-->>E: (backends, soc, ort_version, npu_devices, installed_vendors)
    E-->>O: 虚拟 NPU 设备 / 无设备
    O->>E: GetCapability(graph)
    E->>H: attach_memory(空 memfd，已 ftruncate+封印)，写入，load_model
    H-->>E: (model_id, backend) / dev.asl.Error.ENOTSUP
    E-->>O: 认领全部节点 / 不认领
    O->>E: Compute(inputs)
    E->>H: run(model, input_mem, output_mem, ...)
    H-->>E: (outputs, host_run_ns, required_bytes)
```

厂商覆盖与分包映射：

| SoC | 所需分包 | 宿主后端路线 | 级别 |
| --- | --- | --- | --- |
| 高通骁龙（HTP v68/v69/v73/v75/v79/v81/v85） | `split_inference` + `split_inference_qnn` | Plugin EP `com.qualcomm.qti:onnxruntime-android-qnn:2.9.0` + `com.qualcomm.qti:qnn-runtime:2.53.0`（官方测试组合：v2.9.0 + QAIRT v2.53.0 + ORT ≥ 1.24.1），直接复用基础包 `libonnxruntime.so`（旧 `com.microsoft.onnxruntime:onnxruntime-android-qnn:1.29.0` 上游已弃用，不采用） | 一等支持（Phase 2a） |
| 联发科天玑（Dimensity）/ Genio NeuroPilot | `split_inference` + `split_inference_neuropilot` | 官方预编译 plugin EP [`onnxruntime/onnxruntime-ep-neuropilot`](https://github.com/onnxruntime/onnxruntime-ep-neuropilot) v0.4.0（`libonnxruntime_providers_neuropilot.so` + `libneuron_op_capability.so`，EP 名 `NeuroPilotExecutionProvider`），复用基础包 `libonnxruntime.so`，运行期调用设备侧 `libneuronusdk_adapter.mtk.so` | 次优先支持（Phase 2b，公开发布待补闭源库许可） |
| Google Tensor、三星 Exynos、华为麒麟等 | 仅 `split_inference` | 基础包 ORT 1.32.0 内置 NNAPI EP（禁用 `nnapi-reference`）。Google 自 Android 15 起弃用 NNAPI，驱动维护停滞且易回落慢路径，仅作兼容兜底 | 尽力而为/遗留回退（Phase 1） |
| 无 NPU、模拟器、或无匹配厂商包且无非参考 NNAPI 设备 | 仅 `split_inference` | 无后端 | 客体 EP 不报告设备，全在客体 CPU |

未接管的算子均由宿主基础包 ORT CPU/XNNPACK EP 执行。实测 NPU 覆盖率低的模型若整图转发慢于客体 CPU，再加覆盖率门槛。

---

## 2. 宿主（`runtime/inference/`）与 SPI 分包设计

### 2.1 目录（遵守 `//bazel/lint:repo_layout_test`）

`bazel/lint/repo_layout_rules.json` 要求 `runtime/<module>/` 二级目录只能是标准语言名，且 `.kt` 须在 `src/{main,test,androidTest}/kotlin/` 下。目录照 `runtime/display/kotlin/{client,server}/` 组织：

```text
runtime/inference/
├── AGENTS.md                                    # 模块约定（配 CLAUDE.md 软链），登记到根 AGENTS.md
├── assets/licenses/                             # ORT MIT LICENSE（随 split_inference）
├── kotlin/
│   ├── api/                                     # //runtime/inference/kotlin:backend_api（进 base）
│   │   ├── BUILD.bazel                          # 照 runtime/core/kotlin:driver_api
│   │   ├── backend-api-consumer-rules.pro       # R8 保留 InferenceBackendProvider 接口
│   │   └── src/main/kotlin/com/github/asl/sys/inference/backend/
│   │       └── InferenceBackendProvider.kt      # SPI 接口与 PreparedBackend 返回值
│   ├── core/                                    # //runtime/inference/kotlin（随 split_inference）
│   │   ├── BUILD.bazel                          # 照 runtime/codec/kotlin/BUILD.bazel（不新建 consumer-rules.pro，JNA/UniFFI 规则已在 framework/foundation）
│   │   └── src/main/kotlin/com/github/asl/sys/inference/
│   │       ├── InferenceRole.kt                 # SingletonRoleFactory(KEY)，idleTimeout = null
│   │       ├── InferenceDriver.kt               # SingletonContainerDriver(id = "inference", allowSubcontainer = true)
│   │       ├── InferenceControl.kt              # @BinderService：socketPath()、caps()
│   │       └── InferenceSession.kt              # ApkServiceLoader 发现厂商后端 + 原生服务句柄
│   ├── qnn/                                     # //runtime/inference/kotlin/qnn（随 split_inference_qnn）
│   │   ├── BUILD.bazel                          # 只依赖 backend_api + auto_service_annotations + //bindings/zstd 等所需工具
│   │   └── src/main/kotlin/com/github/asl/sys/inference/qnn/
│   │       └── QnnBackendProvider.kt            # @AutoService(InferenceBackendProvider::class)
│   └── neuropilot/                              # //runtime/inference/kotlin/neuropilot（随 split_inference_neuropilot）
│       ├── BUILD.bazel                          # 只依赖 backend_api + auto_service_annotations
│       └── src/main/kotlin/com/github/asl/sys/inference/neuropilot/
│           └── NeuroPilotBackendProvider.kt     # @AutoService(InferenceBackendProvider::class)
└── rust/
    ├── BUILD.bazel                              # rust_shared_library + cargo_build_script + android_elf_audit + uniffi_kotlin_bindings
    ├── Cargo.toml / build.rs / uniffi.toml
    └── src/
        ├── lib.rs                               # UniFFI 导出 InferenceServer（open / caps / shutdown）
        ├── ort.rs                               # OrtApi / Plugin EP API 安全封装
        ├── backend.rs                           # 加载基础 ORT、挂入已准备的 plugin EP、NNAPI 回退
        ├── server.rs                            # P2pDbusServer + ClientHandler + 进程内 30 s 空闲释放 OrtEnv
        └── connection.rs                        # 每连接 InferenceService 实现（memory 表、model 表、校验）

bindings/
├── qnn/                                         # Phase 2a：qnn-runtime / ORT-QNN AAR 抽取、16KB/API29 审计、libcdsprpc.so 审计桩、skel.tar.zst
└── neuropilot/                                  # Phase 2b：v0.4.0 预编译两个 .so 审计（无需 libneuronusdk_adapter 桩）
```

依赖方向与约束：
- `backend_api` 仅依赖 Kotlin 标准库（零 `//framework`、零 `//runtime/core`、零 `.so`），合入 `base` 后字节码 < 2 KB，完全复刻 `driver_api` 模式，使 `split_inference` 与各厂商分包共享同一 SPI 类且避免 `dex_r8.bzl` `seen_feature_jars` 冲突。
- `qnn` / `neuropilot` Kotlin 模块**仅依赖 `backend_api` 与已在 `base` 的 `auto_service_annotations`**，不依赖 `split_inference`、不互相依赖。
- `runtime/inference/kotlin/core` 仅依赖 `backend_api`、`//framework/{foundation/kotlin,binder/runtime,process/runtime}`、`//contracts/parcel/process` 与 `//runtime/core/kotlin:driver_api`，不依赖 `//runtime/core/kotlin` 完整实现或 `//app`。
- `runtime/inference/rust` 复用 `//framework/dbus`（`P2pDbusServer`、`AuthMode::Anonymous`）与 `//contracts/dbus`（`asl_dbus_contracts::inference`）；**不链接 `libmimalloc.so`**（其他 6 个外挂角色均不链接它），也不迁移 `runtime/audio/rust/src/endpoint.rs`（`P2pDbusServer::start` 已自带 `create_dir_all` + `remove_file` + `bind` + `chmod 0666`，仓库其余 5 个 D-Bus 服务均不依赖 `Endpoint::reserve`）。
- `guest/inference/` 直接依赖 `//contracts/dbus:asl_dbus_contracts`（`InferenceProxy`）与 `zbus`，不依赖 `//framework/dbus`。
- 新增 Rust crate 须同步登记到根 `Cargo.toml` 的 `[workspace] members`、`bazel/toolchains/rust/rust.MODULE.bazel` 的 `crate.from_cargo` 与 `bazel/lint/BUILD.bazel` 的 `_RUST_2024_TARGETS`。

### 2.2 SPI 发现与库加载边界

- **分包发现统一用 `ApkServiceLoader`**：`InferenceSession` 经 `SplitServiceCache` / `ApkServiceLoader.load(context, InferenceBackendProvider::class.java)`（内部自动执行 `freshPackageContext` 处理热装分包）发现所有已安装的厂商提供者。`FeatureSplitPackerMain` 自动把各厂商的 `META-INF/services/` 迁至 `assets/asl-services/<split>/`，`pack_feature_split` 与 `dex_r8.bzl` **零改动**。
- **厂商包完全独立**：`split_inference_qnn` 与 `split_inference_neuropilot` 之间零依赖、不互含资产/许可；每个厂商在 `app/BUILD.bazel` 各自维护一份纯 manifest-only `android_library`（照 `audio_permissions_manifest`）：
  - `qnn_native_libs_manifest`：`<uses-native-library android:name="libcdsprpc.so" android:required="false" />`
  - `neuropilot_native_libs_manifest`：`<uses-native-library android:name="libneuronusdk_adapter.mtk.so" android:required="false" />`
  （`pack_feature_split` 不合并 `feature_deps` manifest，聚合到 `base` 可同时覆盖单包与分包，`required="false"` 不影响其他厂商安装。）
- **为什么仍会有 `System.loadLibrary` / `dlopen`**：SPI 负责发现与生命周期准备（Java/Kotlin 层）；而 `.so` 插件的加载本身属于 OS/C ABI 层。每个厂商分包都是普通 `hasCode = true` 分包，其 `InferenceBackendProvider.prepare(context)` 在自身 `PathClassLoader` 内完成：
  1. 探测设备上对应的硬件运行时库（例如 `libcdsprpc.so` 或 `libneuronusdk_adapter.mtk.so`）；
  2. 准备资产（例如 QNN 从 `freshPackageContext(context).assets` 读取 `inference/qnn/skel.tar.zst` 解压落盘并调 `Os.setenv("ADSP_LIBRARY_PATH", dir, true)`）；
  3. 调 `System.loadLibrary(...)` 预热自身与伴随 `.so`（如先 `System.loadLibrary("neuron_op_capability")` 再返回 `libonnxruntime_providers_neuropilot.so`），利用 Android `PathClassLoader` 托管 `extractNativeLibs="false"` 分包的 `nativeLibraryDirectories` 与 `DT_SONAME` 缓存，规避跨 `clns-X` namespace 裸 `dlopen("apk!/lib/...")` 失败风险；
  4. 返回 `PreparedBackend(backendId, epName, epLibraryPath, epOptions)` 交给 `libasl.inference.so`；Rust 最终仅在 `OrtEnv` 上调用 `RegisterExecutionProviderLibrary(ep_name, ep_library_path)`。

### 2.3 生命周期（修正 `idleTimeout` 与唤醒语义）

`inference` 走 `decorfs` host UDS，而非 Sentry 内核设备（`codec`/`camera`/`bluetooth` 能用 `idleTimeout = 60s` 是因为 `devices.go` 拦截设备访问并自动调用 `EnsureSingleton`）。`SentryRole` 仅在容器启动时调一次 `ensureSingleton("inference")`，因此**必须照 `AudioRole` 设为 `idleTimeout = null`（`retainSelf = true`）**：

| 状态 | 进入条件 | 持有资源与行为 |
| --- | --- | --- |
| Dormant | `bound()` 阶段启动 | `P2pDbusServer::start(..., AuthMode::Anonymous, INFERENCE_OBJECT_PATH, ...)` 监听 `<dataDir>/run/inference/server`；通过 `ApkServiceLoader` 探测候选厂商，不加载 ORT |
| Active | 首个 `load_model` | `dlopen` 基础 `libonnxruntime.so`（及首个 `prepare()` 成功的厂商 plugin EP），创建 `OrtEnv` 与会话 |
| IdleGrace | 最后一个连接断开且无活跃模型，Rust 内部计时 30 s | 期间有新 `load_model` 回到 Active |
| Dormant | 30 s 到期 | Rust 释放 `OrtEnv` 与后端句柄归还大头内存，**保留 socket 监听**；整进程仅在系统内存压力 `trim()` 时退出 |

- 连接断开时立即释放该连接的会话、映射与 FD。
- 不做内存配额与淘汰。**边界说明**：若 `InferenceRole` 被系统 `trim()` 或 OOM 杀死，在没有 Sentry UDS 连接拦截钩子的前提下，运行中容器无法自动拉起新进程，客体 EP 报错或回落 CPU；容器重启后会重新 `ensureSingleton("inference")`。（若后续确需运行中自动拉起，需单独在 Sentry `decorfs` 连接路径新增 `EnsureSingleton` 钩子。）

### 2.4 后端选择与 ORT 加载（`backend.rs`）

1. **基础 ORT（唯一一份）**：`split_inference` 提供 `com.microsoft.onnxruntime:onnxruntime-android:1.32.0` 的 `libonnxruntime.so`（`ORT_API_VERSION = 32`）。`libasl.inference.so` 对 ORT 不建 `DT_NEEDED`，只经 `dlopen` + `dlsym("OrtGetApiBase")` 取函数表，bindgen 头文件取自 `1.32.0` 的 `headers/`。
2. **高通 QNN（`QnnBackendProvider`，优先级 1）**：
   - `QnnBackendProvider.prepare()` 探测 `libcdsprpc.so`、确保 Skel 已解压并设置 `ADSP_LIBRARY_PATH`（§2.5）、预热 `libQnnSystem.so`/`libQnnHtp.so` 与 `libonnxruntime_providers_qnn.so`（`com.qualcomm.qti:onnxruntime-android-qnn:2.9.0`，MIT），返回给 Rust 注册到基础 `OrtEnv`。
   - 初始化失败则记录日志并继续尝试下一候选项。
3. **联发科 NeuroPilot（`NeuroPilotBackendProvider`，优先级 2）**：
   - `onnxruntime/onnxruntime-ep-neuropilot` v0.4.0 要求 ORT ≥ `1.24.1`（基础包 `1.32.0` 满足）。
   - `NeuroPilotBackendProvider.prepare()` 先探测 `libneuronusdk_adapter.mtk.so` 是否可用，再 `System.loadLibrary("neuron_op_capability")` 预热（`libonnxruntime_providers_neuropilot.so` 运行期按裸名 `dlopen` 它），最后返回 `ep_name = "NeuroPilotExecutionProvider"` 与 `libonnxruntime_providers_neuropilot.so`。
   - 真实源码 option 键为 `NEURON_FLAG_USE_FP16`、`NEURON_FLAG_USE_NCHW`、`NEURON_FLAG_CPU_DISABLED`、`NEURON_FLAG_CPU_ONLY`、`NEURON_FLAG_MDLA_ONLY`、`NEURON_FLAG_SKIP_CAPABILITY_PROBE`、`NEURON_FLAG_GRIDSAMPLE_ABS_GRID`（在 ORT session config 中对应 `ep.neuropilotexecutionprovider.<KEY>`）。
   - 零拷贝接口 `NeuronEp_RegisterDmabuf` 留作后续实测后评估；Phase 2b 先走通用 memfd 路径。
4. **NNAPI 尽力而为回退**：若无可用厂商后端，用 NDK `ANeuralNetworks_getDeviceCount` / `ANeuralNetworksDevice_getName` 枚举并排除 `nnapi-reference`。仍有设备则在同一基础 `libonnxruntime.so` 上启用 NNAPI EP 并设 `NNAPI_FLAG_CPU_DISABLED`（Android 15 起弃用，但 ORT 1.32.0 仍保留 `OrtSessionOptionsAppendExecutionProvider_Nnapi`）；否则报告无后端。
5. `ro.soc.manufacturer`、`ro.soc.model`、`ro.board.platform` 只写入诊断信息 `soc`（API 29/30 无 `ro.soc.*`），不作后端判断依据。

### 2.5 QNN Skel 落盘与编译缓存（Phase 2a）

- `com.qualcomm.qti:qnn-runtime:2.53.0` AAR 内 7 个 Hexagon `libQnnHtpV<N>Skel.so`（v68/v69/v73/v75/v79/v81/v85，原始共 **127.72 MiB**）是 ELF32，不能放进 `lib/`（APK 审计要求 ELF64）。构建期用 `@zstd//:zstd_cli -19` 打包为单个固实归档 `assets/inference/qnn/skel.tar.zst`（`split_inference_qnn` 内 `ZIP_STORED`）。
- 首次选中 QNN 时，经 `//bindings/zstd`（底层 `zstd 1.6.0`、Android 构建为 `-DZSTD_MULTITHREAD=0`；当前 `bindings/zstd/src/lib.rs` 仅导出无魔数单块字典压缩/解压，且顶部注释仍陈旧写作 `1.5.7`，Phase 2a 须补充标准帧流式解压接口）解压到 `<filesDir>/inference/qnn/2.53.0/`：写临时目录、`fsync`、`chmod 0444`，再 `rename` 发布。目录已存在直接复用。
- 加载 QNN 前在 `InferenceRole` 进程内 `setenv("ADSP_LIBRARY_PATH", <该目录>)`。
- 编译缓存使用 ORT 会话配置 `ep.context_enable=1`、`ep.context_file_path=<codeCacheDir>/inference/epctx/<key>.onnx`，`key = SHA-256(模型 ‖ 权重 ‖ ORT 版本 ‖ QNN 版本 ‖ soc_id)`（`soc_id` 在 API 31+ 取 `ro.soc.model`，API 29/30 回退 `ro.board.platform`）。全权重 SHA-256 的耗时计入冷启动测量；容量上限待实测后定。

### 2.6 会话与执行

- `load_model`：确认 `model_memory` 及（当 `weights_memory != 0` 时）`weights_memory` 均带 `F_SEAL_SHRINK|F_SEAL_GROW`（**不加 `F_SEAL_WRITE`**）且 `fstat.st_size >= size` 与 `attach_memory` 记录一致后，以 `mmap(PROT_READ, MAP_SHARED)` 映射（用 `Arc<Mmap>` 保活）；`CreateSessionFromArray(模型)`，权重经 `AddExternalInitializersFromFilesInMemory` 以 location `asl-weights` 引用映射区。
- `detach_memory`：从连接的 id 表移除，但已被活跃模型持有的 `Arc<Mmap>` 继续存活至 `unload_model` 或断连（POSIX unlink 语义，避免卸载竞态报错）。
- `run`：**输入与输出分离为 `input_memory` 与 `output_memory`**（扩容输出区时不必重新拷贝输入！）：
  - 宿主严格使用 `checked_add` 校验 `offset + bytes` 与 `output_offset + output_capacity` 不越界、输入与输出区间（同 memfd 时）不重叠、偏移 64 字节对齐、`shape` 无负维且乘积不溢出、`bytes` 与类型×元素数一致（零元素张量 `bytes == 0` 跳过拷贝并返空片）。
  - 若 `output_capacity` 不足，返回 `outputs = []` 与所需的 `required_bytes > 0`（注意：此路径仍执行完一次宿主 `OrtApi::Run`，客体扩容 `output_memory` 后重试一次会重跑推理）；成功时 `required_bytes = 0`。
- 同一连接内请求串行；连接之间并行，阻塞调用放进 `spawn_blocking`。会话不跨连接共享（memfd 不带写封印）。

---

## 3. 协议（`contracts/dbus/src/inference.rs`）

控制面统一采用无 `dbus-daemon` 的 **P2P D-Bus（`zbus 6.7.0`）**，与 `CodecRole`、`CameraRole`、`BluetoothRole`、`TpmRole` 及客体 `DisplayAgent1` 同构：

- **传输与鉴权**：`AF_UNIX` `SOCK_STREAM`（`P2pDbusServer`），**`AuthMode::Anonymous`**（`0o666`，隔离边界由容器 bind mount 承担；与 `runtime/display/rust/server/src/kms/agent.rs` 服务 `asl-guest-agent` 的 `dev.asl.DisplayAgent1` 完全同型）。
- **对象与接口**：`/dev/asl/Inference`（`INFERENCE_OBJECT_PATH`），`dev.asl.Inference1`（`INFERENCE_INTERFACE_NAME`）。
- **单源生成与内省**：用 `define_service_interface!` + `#[zbus::interface(name = "dev.asl.Inference1", proxy(...))]` 生成 `InferenceProxy`；在 `contracts/dbus/src/lib.rs` 的 `introspect_by_names` 登记 `"inference"`；**全部方法显式标注 `#[zbus(out_args(...))]`**。
- **错误映射**：复用 `contracts/dbus/src/errno.rs` 的 `dev.asl.Error.<ERRNO_NAME>`：`EINVAL`（未知后端值、越界/未对齐/重叠、缺封印、`fds.len() != sizes.len()`、零 id）、`ENOTSUP`（无 NPU 后端、算子或 opset 不支持，客体整图回落 CPU）、`EIO`（后端失败）。输出区不足走返回值 `required_bytes > 0`，不解析错误字符串。
- **memfd 正确时序（避开 `prepareHostMemFD` 全量拷贝与封印陷阱）**：`3rdparty/gvisor/pkg/sentry/fsimpl/tmpfs/regular_file.go:1244-1337` 在第一次发送客体 memfd 时创建宿主 memfd、`Ftruncate(size)`、仅拷贝已分配页，并施加 `F_SEAL_SHRINK|F_SEAL_GROW|F_SEAL_SEAL`。因此客体必须按以下严格顺序操作：
  1. `memfd_create(MFD_ALLOW_SEALING)`
  2. `ftruncate(size)`（保持稀疏，**不写入任何页**）
  3. `F_ADD_SEALS(F_SEAL_SHRINK | F_SEAL_GROW)`（**不加 `F_SEAL_WRITE`**）
  4. `attach_memory`（经 `zbus::OwnedFd` / `SCM_RIGHTS` 发送）
  5. `mmap(PROT_WRITE, MAP_SHARED)` 写入数据
  6. `load_model` / `run`
- **无版本协商**：宿客同次构建发布；`query_caps` 返回的 `backends` 为 **SPI 探测到的候选后端**（因为 `OrtEnv` 懒加载），若首调 `load_model` 时初始化失败并降级，`asl-inference-info` 与实际运行后端可能不同，诊断输出中明确标注 `probed` vs `active`。

```rust
pub const INFERENCE_OBJECT_PATH: &str = "/dev/asl/Inference";
pub const INFERENCE_INTERFACE_NAME: &str = "dev.asl.Inference1";

pub const BACKEND_QNN_HTP: u32 = 1;
pub const BACKEND_NNAPI: u32 = 2;
pub const BACKEND_NEUROPILOT: u32 = 3;

/// `(name, element_type, shape, offset, bytes)`
/// `element_type` 为 `ONNXTensorElementDataType` 数值（不支持字符串张量）；`offset` 64 字节对齐。
pub type TensorRefWire = (String, i32, Vec<i64>, u64, u64);

#[async_trait::async_trait]
pub trait InferenceService: Send + Sync + 'static {
    /// 返回 `(probed_backends, active_backend, soc, ort_version, npu_devices, installed_vendors)`。
    /// `probed_backends` 为空表示无可用 NPU；`active_backend == 0` 表示尚未初始化 `OrtEnv`。
    async fn query_caps(
        &self,
    ) -> crate::Result<(Vec<u32>, u32, String, String, Vec<String>, Vec<String>)>;

    /// `fds` 数量须与 `sizes` 一致，发送前已 `ftruncate + F_SEAL_SHRINK|F_SEAL_GROW` 且未写页。
    /// 返回的 memory id 从 1 开始、永不为 0。
    async fn attach_memory(
        &self,
        sizes: Vec<u64>,
        fds: Vec<zbus::OwnedFd>,
    ) -> crate::Result<Vec<u32>>;

    async fn detach_memory(&self, id: u32) -> crate::Result<()>;

    /// `weights_memory == 0` 表示无外部权重（location `"asl-weights"`）。返回 `(model_id, backend_id)`。
    async fn load_model(
        &self,
        model_memory: u32,
        model_bytes: u64,
        weights_memory: u32,
        weights_bytes: u64,
    ) -> crate::Result<(u32, u32)>;

    async fn unload_model(&self, model: u32) -> crate::Result<()>;

    /// 输入与输出可使用不同 memfd（扩容输出区时不必重拷输入）。
    /// 返回 `(outputs, host_run_ns, required_bytes)`：`required_bytes > 0` 表示输出区不足，`outputs` 为空。
    async fn run(
        &self,
        model: u32,
        input_memory: u32,
        output_memory: u32,
        inputs: Vec<TensorRefWire>,
        output_names: Vec<String>,
        output_offset: u64,
        output_capacity: u64,
    ) -> crate::Result<(Vec<TensorRefWire>, u64, u64)>;
}

crate::define_service_interface!(InferenceInterface => InferenceService);

#[zbus::interface(
    name = "dev.asl.Inference1",
    proxy(
        default_service = "dev.asl.Inference1",
        default_path = "/dev/asl/Inference",
        async_name = "InferenceProxy",
    )
)]
impl InferenceInterface { /* 委托至 self.svc()，全部方法标注 #[zbus(out_args(...))] */ }
```

---

## 4. 客体（`guest/inference/` → `/mnt/asl/opt/inference/`）

### 4.1 插件 EP `libasl.inference.ort.so`

纯 Rust `cdylib`（点分命名与 `libasl.codec.vaapi.so` 同型）：edition 2024，`-Crelocation-model=pic`，`linux_guest_opt_artifact(..., extra_rustc_flags = ["-Cpanic=abort"])`（参照 `guest/codec/BUILD.bazel:12`，避免引入 `libgcc_s.so.1`，且所有 `extern "C"` 导出函数内部用边界检查杜绝 panic 逃逸至用户 Python 进程），平台 `//bazel/platforms:linux_arm64_gnu`。仅导出 `CreateEpFactories` 与 `ReleaseEpFactory`（`#[unsafe(no_mangle)] pub extern "C" fn`；`no_handwritten_c_ffi` 仅禁 `extern "C" { ... }` 导入块）。不链接 `libonnxruntime.so`。

- **D-Bus 客户端与线程模型**：照 `guest/graphics/agent/src/host_client.rs` 用 `zbus::connection::Builder::unix_stream(std_stream).p2p().auth_mechanism(AuthMechanism::Anonymous).build().await` 包装为 `InferenceProxy`。每个 `OrtEp` 独占 **1 条专属 OS 工作线程**运行 `current_thread` Tokio runtime（照 `runtime/tpm/rust/src/session.rs` 的通道驱动模式，避免在用户已进入 Tokio 的线程上直接 `block_on` 触发 panic，并保持连接 EOF 及时响应）。
- **绑定**：bindgen 处理 `onnxruntime-linux-aarch64-1.24.4.tgz` 的 `include/onnxruntime_c_api.h` 与 `onnxruntime_ep_c_api.h`，请求 `GetApi(24)`。客体 ORT < 1.24 时返回错误，ORT 照常运行。
- **工厂**：EP 名 `AslNpu`，厂商 `ASL`。`GetSupportedDevices` 短连接调 `query_caps`；`probed_backends` 非空时创建虚拟 NPU 设备并 `CreateEpDevice`，为空或 socket 不存在时不返回设备。
- **`GetCapability(graph)`**：
  1. 仅处理顶层图；含字符串或非张量输入输出时不认领。
  2. 参照 ORT `include/onnxruntime/core/providers/utils/ort_graph_to_proto.h` 将 `OrtGraph` 序列化为 `ModelProto`（`onnx.proto` 仅客体使用，与控制面 IPC 无关，经 `@protobuf//:protoc` + `prost-build` 生成，禁用 `protoc-bin-vendored`）。初始化器数据写入已密封的 weights memfd（location `asl-weights`）。
  3. 调 `load_model` 成功则认领全部节点；失败不认领，同一图只记一次日志。
  4. **缓存与回收**：按图身份暂存已加载的 `model_id` 供 ORT 重复调用 `GetCapability` 复用；在 `Compile` 接管后移交 `OrtNodeComputeInfo`（由 `ReleaseNodeComputeInfos` 调 `unload_model` + `detach_memory`），在 `ReleaseEp` 时清理未进入 `Compile` 的全部暂存条目，防止泄漏宿主模型与 memfd。
- **`Compute`**：输入与输出分别维护 `input_mem` / `output_mem`。若 `run` 返回 `required_bytes > 0`，只需为 `output_mem` 分配新 memfd（`ftruncate + seal → attach_memory → detach_memory(old)`）并重试一次（不重拷输入）。最后经 `KernelContext_GetOutput` 拷出结果。
- **断线恢复**：遇断开/I/O 错误时重连，重新为仍持有的 `model_mem`、可选 `weights_mem`、`input_mem`、`output_mem` 调 `attach_memory`（`prepareHostMemFD` 会复用已提升的宿主 memfd），再 `load_model` 并刷新本地 `model_id`/各 `memory_id`，重试当前 `run` 一次；仍失败则返回 `ORT_EP_FAIL`。（仅在 `InferenceRole` 仍存活时生效，见 §2.3。）
- **已知成本**：客体 ORT 持有一份权重，weights memfd 是第二份，QNN/Neuron 编译结果是第三份。Phase 1 记录 PSS 再决定是否优化。

### 4.2 用户用法（写进正式文档）

```python
import onnxruntime as ort

ort.register_execution_provider_library("AslNpu", "/mnt/asl/opt/inference/lib/libasl.inference.ort.so")
devices = [d for d in ort.get_ep_devices() if d.ep_name == "AslNpu"]
opts = ort.SessionOptions()
if devices:
    opts.add_provider_for_devices(devices, {})
session = ort.InferenceSession("model.onnx", sess_options=opts)
```

C/C++ 用 `OrtApi::RegisterExecutionProviderLibrary` + `SessionOptionsAppendExecutionProvider_V2`，或 `SessionOptionsSetEpSelectionPolicy(PREFER_NPU)`。

### 4.3 诊断 CLI 与打包

- `asl-inference-info` 复用客体连接辅助模块（`InferenceProxy`），一行输出连接状态、SoC、`probed`/`active` 后端、已安装厂商包、NPU 设备名与宿主 ORT 版本。
- 目标 `//guest/inference:inference_erofs`（照 `guest/codec/BUILD.bazel`，`erofs_layer` + `erofs_image(block_size = 16384)`），打包为 `split_inference` 的 `assets/features/inference.erofs`：

```text
/mnt/asl/opt/inference/
├── bin/asl-inference-info
├── lib/libasl.inference.ort.so
└── licenses/ASL-GPL-3.0.txt
```

- 构建期 ELF 检查复用 `guest_elf_audit`（`//bazel/rules:elf_audit.bzl`）：显式设置 `forbid_static_tls = True`、`forbid_runpath = True`、`max_glibc_minor = 38`、`forbidden_needed_prefixes = ["libc++.so", "libc++abi.so", "libandroid", "liblog.so", "libgcc_s.so"]`（注：该规则无 `out` 参数和白名单属性）；另复用 `bazel/rules/elf_audit.py` 既有的 `read_exported_symbols` 补导出符号集合断言（仅 `CreateEpFactories` 与 `ReleaseEpFactory`）。

---

## 5. 引擎、Sentry、分包打包与依赖

### 5.1 引擎、Sentry 与 `app/`

| 文件 | 改动 |
| --- | --- |
| `runtime/core/go/mountspec/paths.go` 及 `paths_test.go` | 新增 `InferenceRunMount = RunMountPath + "/inference"` 并更新 `TestImageNames` |
| `runtime/core/go/sentry/pkg/sentry/boot/resources.go` | `knownFeatureImages` 与 `enabledFeatureImages` 增加 `{featureName: "inference", mountSubdir: "inference"}`（`dev.asl.inference == "true"` 时懒挂 `features/inference.erofs` 至 `/mnt/asl/opt/inference`） |
| `runtime/core/kotlin/.../ContainerDriverRegistry.kt` | `DEFAULT_FEATURE_ANNOTATIONS` 新增 `FeatureAnnotation("dev.asl.inference", "inference", booleanFlag = true)`（否则未装 `split_inference` 时 `planAll()` 会静默跳过，不会抛 `FeatureNotInstalledException`） |
| `runtime/engine/go/runtime.go` | 新增 `inferenceAnnotation = "dev.asl.inference"` 与 `configureInference`：值只认 `true`/`false`；建 `<dataDir>/run/inference` 并**显式 `os.Chmod(dir, 0o755)`**（防 `umask` 抹去 guest 遍历权限）；`bind,ro` 挂到 `/mnt/asl/run/inference`；更新 `sentrySpec` 注释 |
| `app/packaging.bzl` | `FEATURE_SPLITS` 新增 `inference`（Phase 1，允许进单体包）、`inference_qnn`（Phase 2a）、`inference_neuropilot`（Phase 2b）。**新增 `include_in_monolithic` 字段（默认 `True`；两个厂商包设为 `False`）**，避免将 ~130 MB+ 专有/未获授权厂商 `.so` 混入 `GPL-3.0-only` 的单体 `rosetta-{debug,release}.apk` |
| `app/BUILD.bazel` | 将 `//runtime/inference/kotlin:backend_api` 加入 `base`；将 `//runtime/inference/kotlin` 加入 `_FEATURE_RUNTIME_DEPS` 与 `_FEATURE_PACK_DEPS`（确保单体包有 `InferenceRole`/`InferenceDriver`）；按厂商拆出纯 manifest-only `qnn_native_libs_manifest` 与 `neuropilot_native_libs_manifest` 聚合 `<uses-native-library android:required="false"/>`；更新顶部 module 数量注释 |
| `app/base/src/main/res/values{,-zh}/strings.xml` | 新增 `feature_inference_title`、`feature_inference_qnn_title`、`feature_inference_neuropilot_title` |

### 5.2 分包内容与体积（已按最新实测数据校准）

APK 审计（`bazel/rules/apk_audit.py`）要求 `lib/` 下全是 ELF64、`PT_LOAD` 对齐 ≥ 16 KB、`ZIP_STORED`，EROFS 资产为 16 KB 块且 `ZIP_STORED`。

| 分包 | APK 内路径 | 来源与实测状态 | 阶段 |
| --- | --- | --- | --- |
| `split_inference` | `lib/arm64-v8a/libasl.inference.so` | `//runtime/inference/rust`，仅共享 `base` 已有 `libc++_shared.so`（不链 `libmimalloc.so`） | 1 |
| `split_inference` | `lib/arm64-v8a/libonnxruntime.so` | `com.microsoft.onnxruntime:onnxruntime-android:1.32.0`（AAR 59.3 MB；Phase 1 步骤 3 解包核实 `libonnxruntime.so` 实际大小、`DT_NEEDED` 与 API 29 符号闭包） | 1 |
| `split_inference` | `assets/features/inference.erofs` | `//guest/inference:inference_erofs`（`ZIP_STORED`，16 KB 块） | 1 |
| `split_inference` | `assets/licenses/inference/onnxruntime-LICENSE.txt` | ORT `LICENSE`（MIT） | 1 |
| `split_inference_qnn` | `lib/arm64-v8a/libonnxruntime_providers_qnn.so` | `com.qualcomm.qti:onnxruntime-android-qnn:2.9.0`（AAR 1.86 MB；解压 **4.92 MB**，`PT_LOAD 0x4000`，MIT） | 2a |
| `split_inference_qnn` | `lib/arm64-v8a/libQnnHtp.so`、`libQnnHtpPrepare.so`、`libQnnSystem.so`、`libQnnHtpV{68,69,73,75,79,81,85}Stub.so` | `com.qualcomm.qti:qnn-runtime:2.53.0`（AAR 84.4 MB；排除 `libQnnDsp*`/`libQnnGpu.so` 后 **101.92 MiB**，全部 `PT_LOAD 0x4000`） | 2a |
| `split_inference_qnn` | `assets/inference/qnn/skel.tar.zst` | 7 个 ELF32 `libQnnHtpV{68,69,73,75,79,81,85}Skel.so`（原始 **127.72 MiB**）经 `@zstd//:zstd_cli -19` 固实打包，`ZIP_STORED` | 2a |
| `split_inference_qnn` | `assets/licenses/inference/qnn/{LICENSE.pdf,NOTICE.txt}` | 从 `qnn-runtime:2.53.0` AAR 提取（0.14 + 0.12 MB，AI Stack License） | 2a |
| `split_inference_neuropilot` | `lib/arm64-v8a/libonnxruntime_providers_neuropilot.so` | `onnxruntime-ep-neuropilot` v0.4.0 预编译包（**2.43 MB**，`PT_LOAD 0x4000`，`NEEDED` 仅 `libdl/liblog/libz/libm/libc`，MIT） | 2b |
| `split_inference_neuropilot` | `lib/arm64-v8a/libneuron_op_capability.so` | 同上（**1.73 MB**，`PT_LOAD 0x4000`，`NEEDED` 仅 `liblog/libz/libm/libdl/libc`，闭源无许可文件） | 2b |
| `split_inference_neuropilot` | `assets/licenses/inference/neuropilot/MIT-LICENSE.txt` | 从 `onnxruntime-ep-neuropilot` tag `v0.4.0` 抽取（公开发布前需补闭源库许可） | 2b |

- **审计桩**：已实测 `qnn-runtime:2.53.0` 中 `libQnnHtp{,Prepare}.so` 与 `libQnnSystem.so` 不依赖 `libcdsprpc.so`，仅 `libQnnHtpV*Stub.so` `DT_NEEDED libcdsprpc.so`，因此 `bindings/qnn/` 只需 `libcdsprpc.so` 审计桩作 `extra_providers`。NeuroPilot 两个 `.so` 均不 `DT_NEEDED libneuronusdk_adapter.mtk.so`，**无需**审计桩。
- **分包 `required_entries`**：
  - `inference`：`assets/asl-services/inference/com.github.asl.process.RoleFactory`、`assets/asl-services/inference/com.github.asl.sys.core.ContainerDriver`
  - `inference_qnn`：`assets/asl-services/inference_qnn/com.github.asl.sys.inference.backend.InferenceBackendProvider`
  - `inference_neuropilot`：`assets/asl-services/inference_neuropilot/com.github.asl.sys.inference.backend.InferenceBackendProvider`
- **体积与隔离**：`base` 仅增加 `< 2 KB` 的 `backend_api`；`split_inference` 约 `+37–60 MB`（待 Phase 1 解包确认）；`split_inference_qnn` 仅 `lib/` 就约 `107 MiB` + `skel.tar.zst`（以实测为准）；`split_inference_neuropilot` 仅约 `4.2 MB`。两个厂商分包均不进 GPL-3.0 单体包。

### 5.3 依赖接入

| 依赖 | 方式 |
| --- | --- |
| Android ORT / QNN AAR | `bazel/overlays/remote_deps.MODULE.bazel` 用 `remote_deps.file` 固定 Maven Central URL（摘要进 `MODULE.bazel.lock`）。新增通用规则从 AAR 抽取 `jni/arm64-v8a/*.so`、`headers/` 与许可文本（参照 `bazel/rules/aar_prefab.bzl`） |
| `onnxruntime-ep-neuropilot` v0.4.0 | **直接采用官方预编译包**（避免向全仓引入目前不存在的 `ONNX` / `GSL` 构建 overlay）：`remote_deps.archive` 固定 `onnxruntime-ep-neuropilot-v0.4.0-android-arm64-v8a.tar.gz`，同时 `remote_deps.file` 固定 tag `v0.4.0` 的 MIT `LICENSE` |
| 客体 ORT 头文件 | `remote_deps.archive`：GitHub release `v1.24.4` 的 `onnxruntime-linux-aarch64-1.24.4.tgz`，只用 `include/` |
| `onnx.proto` | `remote_deps.file` 固定 ONNX 发布版本（已核查全仓目前无其他 `onnx` 依赖）；客体用 `//tools/rust-build-support:rust_build_support_prost` + `//bazel/rules:protoc`（禁 `protoc-bin-vendored`） |
| 测试模型（MobileNetV2 FP32/INT8） | `remote_deps.file`，只给 `//tests/device` 用，不进 APK |
| 新 Rust crate | 同步登记根 `Cargo.toml`、`bazel/toolchains/rust/rust.MODULE.bazel`（`crate.from_cargo`）与 `bazel/lint/BUILD.bazel`（`_RUST_2024_TARGETS`） |

bindgen：`cargo_build_script` + `@crates//:bindgen` + `//bazel/toolchains/ndk:{clang,libclang_files,libclang_runtime_files}`（宿主照 `runtime/audio/rust/BUILD.bazel`，客体照 `guest/graphics/egl/BUILD.bazel`）。

---

## 6. 实施步骤与验收

### 6.1 Phase 1：基础包 `split_inference` + NNAPI/CPU

每步一个提交，每步结束时 `bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release` 通过。

| 步骤 | 内容 | 本步验证 |
| --- | --- | --- |
| 1 | 新增 `contracts/dbus/src/inference.rs`（`dev.asl.Inference1`、`out_args`、独立 `input_memory`/`output_memory`）并在 `contracts/dbus/src/lib.rs` 登记 `"inference"` | `//contracts/dbus:dbus_contracts_test` 与 `dbus_contracts_clippy_{host,android}_test` 通过 |
| 2 | §5.3 的 Phase 1 依赖与通用 AAR 抽取规则；解包核实 `libonnxruntime.so` 的实际大小、`DT_NEEDED` 与 API 29 符号闭包，过 `android_elf_audit` | 审计与 `no_duplicate_deps` 通过 |
| 3 | `runtime/inference/kotlin/api`（`backend_api`）加入 `app/base`；`runtime/inference/rust` 实现 `P2pDbusServer`（`AuthMode::Anonymous`）、懒加载 ORT、30 s 空闲释 `OrtEnv` 与 NNAPI 回退；参数校验与内存 D-Bus 环回单测（越界/重叠/未对齐/缺封印/`shape` 溢出/零元素张量/`output_memory` 扩容/`detach_memory` 保活） | 宿主单测通过 |
| 4 | `runtime/inference/kotlin/core` + `ContainerDriverRegistry.DEFAULT_FEATURE_ANNOTATIONS` + `app/packaging.bzl`（含 `include_in_monolithic`）+ `app/BUILD.bazel` + `strings.xml` | 单体包与 `split_inference` APK/AAB 审计通过 |
| 5 | `guest/inference/`：专属 Tokio 线程驱动 `InferenceProxy`、`libasl.inference.ort.so`（`-Cpanic=abort`）、`asl-inference-info`、`inference_erofs` | `guest_elf_audit`（含 `read_exported_symbols` 导出集合检查）通过 |
| 6 | `mountspec/paths{,_test}.go`、`boot/resources.go` 懒挂载、`runtime/engine/go/runtime.go` 标签与挂载（显式 `Chmod 0o755`） | Go 单测通过 |
| 7 | `//tests/device` 新增 `inference` 子命令：推送测试模型，对比客体 CPU EP 与 `AslNpu` 输出 | 模拟器跑通 |
| 8 | 正式文档：`docs/subsystems/inference/overview.md`（顶部 `对应代码：`）、`docs/guide/running.md` 加 `dev.asl.inference` 与 §4.2 用法、`runtime/inference/AGENTS.md`（配 `CLAUDE.md` 软链）登记根 `AGENTS.md` | `//bazel/lint:repo_layout_test` 通过 |

Phase 1 验收：
- **未装 `split_inference`（仅装 `base`）**：请求 `dev.asl.inference=true` 抛出 `FeatureNotInstalledException`；未请求时零影响。
- **模拟器（仅装 `split_inference`）**：`asl-inference-info` 显示 `probed`/`active` 后端均为空、`installed_vendors` 为空，`get_ep_devices()` 无 `AslNpu`，推理走客体 CPU。
- **麒麟 980 真机（Release 分包 APK，仅装 `split_inference`）**：
  - NNAPI 后端生效（兼容兜底）；FP32 最大绝对误差 ≤ 1e-3，INT8 top-1 一致。
  - 连续 500 轮“加载 → 推理 10 次 → 卸载”，FD 净增长为 0，PSS 回到基线 ±5%。
  - 推理中对客体进程 `SIGKILL`，宿主 1 s 内释放该连接资源。
  - 空闲 30 s 后释放 `OrtEnv` 且 socket 保持监听，后续新连接可正常重新加载运行。

### 6.2 Phase 2a：高通独立厂商分包 `split_inference_qnn`（需高通真机）

内容：
- `//bindings/zstd` 补充标准帧流式解压接口（并顺便修正 `lib.rs` 顶部 `1.5.7` 旧注释），单测覆盖分块与损坏帧。
- 新增 `bindings/qnn/`（抽取 `onnxruntime-android-qnn:2.9.0` + `qnn-runtime:2.53.0` HTP 子集 + 7 个 Skel 打包 `skel.tar.zst` + `libcdsprpc.so` 审计桩）。
- 新增 `runtime/inference/kotlin/qnn/`（`QnnBackendProvider`）、`qnn_native_libs_manifest`、`app/packaging.bzl` 注册 `split_inference_qnn`（`include_in_monolithic = False`）。

验收：
- 仅装 `split_inference` 不装 `split_inference_qnn` 时，回落 NNAPI/CPU；同时安装后 `asl-inference-info` 显示 `installed_vendors` 含 `"qnn"` 且 `load_model` 命中 `BACKEND_QNN_HTP`。
- 量化 MobileNetV2 与一个 Transformer 类模型在 HTP 上跑通；冷编译（含权重 SHA-256）与缓存命中分别计时；`rosetta-release.apk` 单体包体积与许可证不受影响。
- QNN 初始化失败时降级 NNAPI / 无后端，客体回落 CPU。

### 6.3 Phase 2b：联发科独立厂商分包 `split_inference_neuropilot`（公开发布前需补闭源库许可；需天玑真机）

内容：
- 新增 `bindings/neuropilot/`（接入 v0.4.0 预编译双 `.so` 与 MIT `LICENSE`，无额外审计桩）。
- 新增 `runtime/inference/kotlin/neuropilot/`（`NeuroPilotBackendProvider`）、`neuropilot_native_libs_manifest`、`app/packaging.bzl` 注册 `split_inference_neuropilot`（`include_in_monolithic = False`）。
- 在 `onnxruntime/onnxruntime-ep-neuropilot` 提 issue 确认 `libneuron_op_capability.so` 再分发许可（获得书面授权前仅限本地开发/测试构建）。

验收：
- 仅装 `split_inference` 时回落 NNAPI/CPU；天玑真机同时安装后 `asl-inference-info` 显示 `installed_vendors` 含 `"neuropilot"` 且 `load_model` 命中 `BACKEND_NEUROPILOT`。
- FP16 与 INT8 模型跑通，INT8 top-1 与客体 CPU 一致，FP16 误差基线按实测记录。
- 固件未暴露 `libneuronusdk_adapter.mtk.so` 或 EP 初始化失败时降级 NNAPI / 无后端，客体回落 CPU。
- 测量算子回落比例与延迟，评估覆盖率门槛及后续是否接入 `NeuronEp_RegisterDmabuf` 零拷贝。

### 6.4 Phase 3（可选）

- **x86_64 客体**：给 xta64 中的 x86_64 ORT 编一份 `libasl.inference.ort.so`，协议与宿主分包不变。
- **更多厂商独立分包**：若三星 Exynos、Google Tensor 等推出官方 ORT plugin EP，沿用 `split_inference_<vendor>` + `InferenceBackendProvider` SPI 接入。

### 6.5 真机测量口径

遵守 `docs/testing/performance.md` 与 `docs/testing/validation.md`：只用真机 Release 分包 APK 出性能结论；按厂商后端分别建档；至少 3 轮交替取中位数；首轮冷编译（含 EPContext 权重 SHA-256）单列；先报绝对耗时再报倍数；原始样本放 `tests/build/reports/inference-<ts>/`。

| 维度 | 口径 |
| --- | --- |
| 端到端分段 | 客体拷入输入并发送；宿主收包；宿主 `OrtApi::Run`（`host_run_ns`）；宿主拷出与客体拷回；标明未归因部分 |
| 三方对照 | 同一模型、同一输入：A 客体 CPU EP；B 经插件 EP 的宿主 NPU；C 原生 Android 进程直接用同一宿主 ORT 配置。记录冷启、稳态中位数与 P95、分进程 CPU% |
| 覆盖率影响 | 厂商 EP 或 NNAPI 只接部分节点时，整图转发相对 A 是快是慢 |
| 内存与包体积 | 加载前后客体与 `InferenceRole` 的 PSS，以及 `base`、`split_inference`、各厂商分包的实际 APK 体积 |
