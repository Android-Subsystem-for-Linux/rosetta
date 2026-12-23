# Linux 客体通用 NPU 推理（Agent 执行计划）

本文件属于 `docs/todo/`，写给接手实施的代理。完成或放弃后按仓库约定删除。

## 0. 先读这里

**目标**：Linux 容器里的普通 ONNX Runtime 程序经一个标准接口用上手机 NPU。厂商覆盖尽力而为；宿主没有可用 NPU 或未安装对应厂商包时，程序照常在客体 CPU 上运行，不报错、不需要配置。

**方案**：
1. 客体提供一个 ONNX Runtime 插件执行提供程序（plugin EP）`libasl.inference.ort.so`，经 `decorfs` host UDS（P2P D-Bus `dev.asl.Inference1` / `zbus`，与 `CodecRole`/`CameraRole`/`BluetoothRole`/`TpmRole`/`DisplayAgent1` 同构）把整张模型图交给宿主按需共享单例角色 `InferenceRole`；宿主拒绝或无后端时整图留在客体 CPU EP。
2. 宿主侧按 **“基础包 + 厂商包”** 拆分为多个 Dynamic Feature Split APK（`app/packaging.bzl`）：
   - **基础包 `split_inference`**：仅含 `InferenceRole`、`libasl.inference.so`、基础 `com.microsoft.onnxruntime:onnxruntime-android:1.32.0`（`libonnxruntime.so`，CPU/XNNPACK + NNAPI 遗留回退）与客体 `inference.erofs`；不含任何厂商专有驱动或 Skel。
   - **厂商包（按厂商各自独立）`split_inference_qnn`、`split_inference_neuropilot`（可扩展 `split_inference_<vendor>`）**：每个厂商独占一个独立的纯原生库 + 驱动资产 + 描述符 `assets/inference/vendors/<vendor>.json` 分包（无 Kotlin/DEX 代码，厂商包之间互不依赖、零共用资产），用户/分发端只需安装 `split_inference` 加本机 SoC 对应的那一个厂商包（或仅装 `split_inference`），通过 ORT plugin EP 机制直接挂入基础包的同一份 `libonnxruntime.so`。
3. `runtime/core/go/` 只在 `mountspec/paths.go` 与 `boot/resources.go` 登记 `features/inference.erofs` 按需懒挂载，不改 syscall、VFS 或 memfd 核心路径。

```mermaid
flowchart LR
    subgraph Guest["Linux 容器（--label dev.asl.inference=true）"]
        App["程序 + 官方 ORT ≥ 1.24"] --> Ep["libasl.inference.ort.so"]
        App --> Cpu["客体 CPU EP（回落）"]
    end
    Ep -->|"/mnt/asl/run/inference/server<br/>P2P D-Bus (zbus) + memfd FD"| Srv
    subgraph Base["split_inference（基础推理分包）"]
        Srv["InferenceRole / libasl.inference.so"] --> Ort["libonnxruntime.so<br/>（ORT 1.32.0，CPU/XNNPACK + NNAPI）"]
    end
    subgraph Vendors["可选厂商分包（纯原生库 + 驱动资产）"]
        Qnn["split_inference_qnn<br/>QNN EP + QnnHtp*.so + skel.tar.zst"]
        Np["split_inference_neuropilot<br/>libonnxruntime_providers_neuropilot.so<br/>+ libneuron_op_capability.so"]
    end
    Ort -->|"按 splitSourceDirs 发现并动态注册"| Qnn
    Ort -->|"按 splitSourceDirs 发现并动态注册"| Np
    Ort -->|"无匹配厂商包时尽力而为"| Nnapi["NNAPI（Android 15 起弃用）"]
```

**从哪开始**：按 §6.1 的顺序做 Phase 1（基础包 `split_inference` + NNAPI/CPU 回退），每一步是一个独立提交。

**需要用户确认的事项**：
- Phase 2a（QNN）开工前：QNN 运行库与插件/AAR 能否随 `split_inference_qnn` 分发。`com.qualcomm.qti:qnn-runtime` 与 `com.microsoft.onnxruntime:onnxruntime-android-qnn` 的 POM 许可证涉及 Qualcomm 专有条款（以 AAR 内 `LICENSE.pdf` / `NOTICE.txt` 为准）。
- Phase 2b（NeuroPilot）开工前：`onnxruntime/onnxruntime-ep-neuropilot` 源码是 MIT 许可，但其依赖的闭源算子能力探测库 `libneuron_op_capability.so`（来自 GitHub Releases）的再分发条款须确认；同时确认目标联发科机型固件是否通过 `public.libraries` 向普通 App 暴露 `libneuronusdk_adapter*.mtk.so`。

**设备**：共享真机 `ERLDU19614006718` 是麒麟 980（API 29，NNAPI 1.1 NPU 驱动 `ipuadaptor`），只能验证 NNAPI 路径；用前先看 `/proc/loadavg`。正确性验证用模拟器 `Pixel_9a_2`（API 36）。Phase 2a 需要一台骁龙 8 Gen 1 或更新的真机，Phase 2b 需要一台带 NeuroPilot / Neuron 运行库的联发科天玑（Dimensity）真机，目前均无。

---

## 1. 组成、分包与流程

| 组件 | 位置 | 归属分包 | 职责 |
| --- | --- | --- | --- |
| 协议 | `contracts/dbus/src/inference.rs` | 编译期共享 | 单源 P2P D-Bus 契约 `dev.asl.Inference1`（`/dev/asl/Inference`），经 `zbus` 自动生成 `InferenceProxy` 与内省 XML（§3） |
| 宿主原生服务 | `runtime/inference/rust/` → `libasl.inference.so` | `split_inference` | 基于 `//framework/dbus`（`P2pDbusServer`、`AuthMode::Anonymous`）监听 socket、扫分包选后端、`dlopen` 基础 ORT 与厂商 plugin EP、执行会话 |
| 宿主 Kotlin 角色 | `runtime/inference/kotlin/`（包 `com.github.asl.sys.inference`） | `split_inference` | `InferenceRole`（`SharedSingleton`，30 s 空闲退出）、`InferenceDriver`、`InferenceControl` |
| 厂商描述符与许可 | `runtime/inference/assets/vendors/{qnn,neuropilot}.json` | 各厂商分包 | 声明后端类型、探测库、EP 动态库与 options、可选 Skel 资产路径 |
| 厂商原生库封装/审计桩 | `bindings/qnn/`（2a）、`bindings/neuropilot/`（2b） | 各厂商分包 | 第三方 `.so` 审计、`libcdsprpc.so` 与 `libneuronusdk_adapter*.mtk.so` 审计桩 |
| 客体插件 EP | `guest/inference/` → `/mnt/asl/opt/inference/lib/libasl.inference.ort.so` | `split_inference`（`features/inference.erofs`） | 向客体 ORT 报告虚拟 NPU、整图认领、转发执行 |
| 客体诊断 CLI | `/mnt/asl/opt/inference/bin/asl-inference-info` | `split_inference`（`features/inference.erofs`） | 打印连接状态、SoC、后端、已安装厂商包与宿主 ORT 版本 |
| 路径常量与懒挂载 | `runtime/core/go/mountspec/paths.go`、`runtime/core/go/sentry/pkg/sentry/boot/resources.go` | `base` | 登记 `InferenceRunMount` 与 `features/inference.erofs` 按需懒挂载 |
| 引擎标签与挂载 | `runtime/engine/go/runtime.go` | `base` | 标签 `dev.asl.inference=true` 时创建 `<dataDir>/run/inference` 并只读挂载到 `/mnt/asl/run/inference` |
| 分包与 manifest 聚合 | `app/packaging.bzl`、`app/BUILD.bazel` | 构建编排 | 登记 `inference`、`inference_qnn`、`inference_neuropilot` 三个 split；`base` 仅聚合 `<uses-native-library android:required="false"/>` |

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
    E->>H: attach_memory(空 memfd)，写入模型与权重，load_model
    H-->>E: (model_id, backend) / dev.asl.Error.ENOTSUP
    E-->>O: 认领全部节点 / 不认领
    O->>E: Compute(inputs)
    E->>H: run（张量在共享 arena）
    H-->>E: (outputs, host_run_ns, required_bytes)
```

厂商覆盖与分包映射：

| SoC | 所需分包 | 宿主后端路线 | 级别 |
| --- | --- | --- | --- |
| 高通骁龙（HTP v68–v81） | `split_inference` + `split_inference_qnn` | 优先 plugin EP（`com.qualcomm.qti:onnxruntime-android-qnn` + `qnn-runtime`）复用基础包 `libonnxruntime.so`；若版本/ABI 不兼容则回退为一体化 AAR（`com.microsoft.onnxruntime:onnxruntime-android-qnn`） | 一等支持（Phase 2a） |
| 联发科天玑（Dimensity）/ Genio NeuroPilot | `split_inference` + `split_inference_neuropilot` | 官方 plugin EP [`onnxruntime/onnxruntime-ep-neuropilot`](https://github.com/onnxruntime/onnxruntime-ep-neuropilot)（`libonnxruntime_providers_neuropilot.so` + `libneuron_op_capability.so`），复用基础包 `libonnxruntime.so`，调用设备侧 `libneuronusdk_adapter*.mtk.so` | 一等/次优先支持（Phase 2b） |
| Google Tensor、三星 Exynos、华为麒麟等 | 仅 `split_inference` | 基础包 ORT 1.32.0 内置 NNAPI EP（禁用 `nnapi-reference`）。**注意**：Google 自 Android 15 起弃用 NNAPI，新设备驱动维护停滞且易回落慢路径，仅作兼容兜底；未来若有官方 ORT plugin EP，按同一 `split_inference_<vendor>` 模式接入 | 尽力而为/遗留回退（Phase 1） |
| 无 NPU、模拟器、或无匹配厂商包且无非参考 NNAPI 设备 | 仅 `split_inference` | 无后端 | 客体 EP 不报告设备，全在客体 CPU |

QNN / NeuroPilot / NNAPI 不接的算子均由宿主基础包 ORT CPU/XNNPACK EP 执行。Phase 1 与 Phase 2 实测 NPU 覆盖率低的模型，如果整图转发比客体 CPU 慢，再加覆盖率门槛。

---

## 2. 宿主（`runtime/inference/`）与分包设计

### 2.1 目录（遵守 `//bazel/lint:repo_layout_test`）

`bazel/lint/repo_layout_rules.json` 要求 `runtime/<module>/` 下的二级目录只能是标准语言名（`kotlin`/`rust`/`go`/`assets` 等），因此不得在 `runtime/inference/` 下建 `android/`、`native/`、`qnn/` 或 `neuropilot/`；第三方厂商 `.so` 审计与桩库归 `bindings/`：

```text
runtime/inference/
├── AGENTS.md                         # 模块约定（配 CLAUDE.md 软链），登记到根 AGENTS.md 表格
├── assets/
│   ├── vendors/
│   │   ├── qnn.json                  # Phase 2a：随 split_inference_qnn 打包
│   │   └── neuropilot.json           # Phase 2b：随 split_inference_neuropilot 打包
│   └── licenses/                     # ORT 及各厂商许可，按所属分包分开登记
├── kotlin/
│   ├── BUILD.bazel                   # 照 runtime/codec/kotlin/BUILD.bazel
│   ├── consumer-rules.pro            # 照抄音频/编解码的 JNA/UniFFI 规则
│   └── src/main/kotlin/com/github/asl/sys/inference/
│       ├── InferenceRole.kt          # SingletonRoleFactory(KEY, idleTimeout = 30.seconds)
│       ├── InferenceDriver.kt        # SingletonContainerDriver(id = "inference", allowSubcontainer = true)
│       ├── InferenceControl.kt       # @BinderService：socketPath()、caps()
│       └── InferenceSession.kt       # 原生服务句柄 + 传入 sourceDir/splitSourceDirs
└── rust/
    ├── BUILD.bazel                   # rust_shared_library + cargo_build_script + android_elf_audit + uniffi_kotlin_bindings
    ├── Cargo.toml / build.rs / uniffi.toml
    └── src/
        ├── lib.rs                    # UniFFI 导出 InferenceServer（open / caps / is_idle / next_idle_changed / shutdown）
        ├── ort.rs                    # OrtApi / Plugin EP API 安全封装
        ├── vendor.rs                 # 扫描 APK/分包 zip 内 assets/inference/vendors/*.json 与库路径定位
        ├── backend.rs                # 后端探测、加载基础 ORT、注册厂商 plugin EP、Skel 解压落盘
        ├── server.rs                 # P2pDbusServer + ClientHandler（空闲变更通知）
        └── connection.rs             # 每连接的 InferenceService 实现（memory 表、model 表、请求分派）

bindings/
├── qnn/                              # Phase 2a：qnn-runtime / ORT-QNN AAR 抽取、16KB/API29 审计、libcdsprpc.so 桩
└── neuropilot/                       # Phase 2b：onnxruntime-ep-neuropilot 构建、libneuron_op_capability.so 审计、libneuronusdk_adapter*.mtk.so 桩
```

依赖方向：
- `runtime/inference/kotlin` 只依赖 `//framework/{foundation/kotlin,binder/runtime,process/runtime}`、`//contracts/parcel/process` 与 `//runtime/core/kotlin:driver_api`，不依赖 `//runtime/core/kotlin` 完整实现或 `//app`。
- `bindings/{qnn,neuropilot}` 不依赖 `//framework` 及以上层。
- `runtime/inference/rust` 复用 `//framework/dbus`（`P2pDbusServer`、`AuthMode::Anonymous`）与 `//contracts/dbus`（`asl_dbus_contracts::inference`）；不再手写 socket 帧协议或引入 `prost`。
- `guest/inference/` 直接依赖 `//contracts/dbus:asl_dbus_contracts`（`InferenceProxy`）与 `zbus`（与 `guest/graphics/agent/` 同构，允许 `guest → contracts`）；不依赖 `//framework/dbus`。
- `runtime/audio/rust/src/endpoint.rs` 的 `Endpoint::reserve` 当前硬编码文件名 `"native"`；将其文件名参数化并迁至 `framework/foundation/rust/core/`（避免新建单文件 crate），音频与推理共用，用于在 `P2pDbusServer::start` 前持有目录 `flock` 并固定目录 inode。

### 2.2 Split APK 发现与无代码厂商分包

仓库现有 `pack_feature_split`（`bazel/rules/apk_pack.bzl`）采用扁平模型：所有 `FEATURE_SPLITS` 都直接基于 `base`（`base_deps = ["//app/base:app_base_lib"]`），不支持 split-to-split DEX 依赖。因此厂商分包采用 **“纯原生库 + 驱动资产 + JSON 描述符”**（`hasCode = false`）方案：

- **零 `base` 代码污染与按厂商独立归属**：`base` 不含任何推理 Kotlin/Rust 代码与 `.so`。每个厂商独立维护一份纯 manifest-only `android_library`（照 `app/BUILD.bazel` 的 `audio_permissions_manifest` 等逐项拆分），仅向 `base` 聚合对应的 `<uses-native-library ... android:required="false" />`：
  - `qnn_native_libs_manifest`：`libcdsprpc.so`
  - `neuropilot_native_libs_manifest`：`libneuronusdk_adapter.mtk.so`、`libneuronusdk_adapter.8.mtk.so`
  （`pack_feature_split` 目前不自动合并 `feature_deps` 的 manifest，按厂商拆开的 manifest 片段聚合到 `base` 可同时覆盖单包与 Split APK/AAB，且 `required="false"` 不影响其他厂商设备安装。）
- **厂商包完全独立**：`split_inference_qnn`、`split_inference_neuropilot` 与后续 `split_inference_<vendor>` 之间零依赖、不打捆、不互含 `.so`/资产/许可；允许只装任意一个、全装（按 `priority` 选命中设备的那一个）或一个都不装。
- **构建规则最小改造**：`pack_feature_split`（`bazel/rules/apk_pack.bzl`）目前 `feature_deps` 为 `mandatory = True`，需放宽以支持无 Kotlin 代码的纯资源/原生库厂商分包（`hasCode="false"`，`apk_audit.py` 的 `check_feature_split_manifest` 已识别该属性）。
- **运行期发现**：`InferenceRole` 将 `listOf(appInfo.sourceDir) + appInfo.splitSourceDirs.orEmpty()` 传入 Rust（与 `ApkServiceLoader` 同源，同时兼容单包 `rosetta-{debug,release}.apk` 与分包 APK/AAB）。Rust 用 zip 读取各 APK 内的 `assets/inference/vendors/*.json`，记录所属 APK 路径与描述字段：
  - `vendor`：`"qnn"` / `"neuropilot"`
  - `priority`：探测优先级（默认 `qnn` > `neuropilot`）
  - `probe_libs`：设备上须能 `dlopen` 的宿主/厂商库（如 `["libcdsprpc.so"]` 或 `["libneuronusdk_adapter.8.mtk.so", "libneuronusdk_adapter.mtk.so"]`）
  - `ep_lib`：厂商分包内 `lib/arm64-v8a/` 下的 plugin EP 文件名（如 `libonnxruntime_providers_neuropilot.so`）
  - `ep_name`：注册给 `RegisterExecutionProviderLibrary` / `get_ep_devices` 的名称
  - `extra_libs`：须提前按完整路径 `dlopen` 预热的伴随 `.so`（如 `libneuron_op_capability.so`）
  - `skel_asset` / `skel_version`：可选固实归档资产路径与落盘版本目录（仅 QNN）
  - `alt_ort_lib`：可选独立 ORT 构建文件名（仅 QNN 一体化 AAR 回退路线时使用）
- **动态加载路径**：分包内 `.so` 均为 `ZIP_STORED` 且 16 KB 对齐；Rust 优先按 `<apk_path>!/lib/arm64-v8a/<name>.so` 传给 `dlopen`（API 23+ 支持，避免分包热装时 linker 搜索路径未刷新），并在 API 29 与 API 36 真机确认。
- **未来扩展**：仅当某厂商确实需要 Kotlin 运行时钩子（权限/系统服务）时，再扩展 `pack_feature_split` 与 `dex_r8.bzl` 支持 split-to-split 依赖与 `InferenceBackendProvider` SPI，当前不提前引入空抽象。

### 2.3 生命周期

复用 `CodecRole` 同款 `RoleLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = 30.seconds)`（`retainSelf = true`），不再在 Rust 内自建 Dormant/IdleGrace 计时器：

| 状态 | 触发 | 行为 |
| --- | --- | --- |
| 按需启动 | 首个 `dev.asl.inference=true` 容器启动（或客体断线后重连触发 `ensureSingleton("inference")`） | 探测已安装厂商包与设备库（不提前加载 ORT），`Endpoint::reserve` 持目录锁后由 `P2pDbusServer::start(..., AuthMode::Anonymous, INFERENCE_OBJECT_PATH, ...)` 监听 `<dataDir>/run/inference/server` |
| Active | 首个 `load_model` | `dlopen` 基础 `libonnxruntime.so`（及选中的厂商 plugin EP），创建 `OrtEnv` 与会话 |
| 空闲回收 | 全部连接断开且无活跃模型，经 `environment.notifyIdleStateChanged()` 触发 30 s 计时到期 | 直接关闭并退出 `InferenceRole` Employee，彻底归还 ORT / FastRPC / Neuron 进程级内存 |

- 连接断开时立即释放该连接的会话、映射与 FD。
- 不做内存配额与淘汰；内存压力由独立 Employee 进程隔离承担，进程被杀后客体 EP 重连重载（§4.1）。

### 2.4 后端选择与 ORT 加载（`backend.rs`）

1. **只加载一份基础 ORT 构建**：`split_inference` 提供 `com.microsoft.onnxruntime:onnxruntime-android:1.32.0` 的 `libonnxruntime.so`（`ORT_API_VERSION = 32`；ORT API 版本号对应 minor 版本号：`1.24 → 24`、`1.29 → 29`、`1.32 → 32`）。`libasl.inference.so` 对 ORT 不建 `DT_NEEDED`，只经 `dlopen` + `dlsym("OrtGetApiBase")` 取函数表，bindgen 头文件来自 `1.32.0` 的 `headers/`。
2. **高通 QNN（若已装 `split_inference_qnn` 且 `dlopen("libcdsprpc.so")` 成功）**：
   - 首选 plugin EP 路线：在基础 `OrtEnv` 上注册 `com.qualcomm.qti:onnxruntime-android-qnn` 的 plugin EP，加载 `libQnnHtp.so`（复用基础包 `libonnxruntime.so`，省去 24 MB 重复 ORT 核心）。
   - 回退路线（仅当 plugin EP AAR 与 `libonnxruntime.so` 1.32.0 不兼容时）：改用一体化 AAR `com.microsoft.onnxruntime:onnxruntime-android-qnn:1.29.0` 的 `libonnxruntime.so` 改名为 `libonnxruntime_qnn.so` 放进 `split_inference_qnn`。由于两份库 `SONAME` 同为 `libonnxruntime.so`，单进程只能二选一加载，且 Rust 须按 `GetApi(29)` 兼容路径调用（若走此路线需核实 `1.29.0` 对应的 `qnn-runtime` 版本）。
   - 初始化失败则记录日志并继续尝试下一候选项。
3. **联发科 NeuroPilot（若已装 `split_inference_neuropilot` 且 `dlopen` 命中 `libneuronusdk_adapter.8.mtk.so` 或 `libneuronusdk_adapter.mtk.so`）**：
   - `onnxruntime/onnxruntime-ep-neuropilot` 要求 ORT ≥ `1.24.1`（基础包 `1.32.0` 满足）。
   - 先按完整路径预热 `libneuron_op_capability.so`（`libonnxruntime_providers_neuropilot.so` 运行期会 `dlopen` 它做逐算子能力探测），再把 `libonnxruntime_providers_neuropilot.so` 交给基础 `OrtEnv` 的 `RegisterExecutionProviderLibrary`。
   - 会话附加对应 EP（上游仓库文档/生态标识为 `NeuronExecutionProvider`，具体 EP 注册名与 options 键如 `NEURON_FLAG_USE_FP16`、`NEURON_FLAG_MIN_GROUP_SIZE` 在 Phase 2b 固定 commit 后核实）。注意 NPU 偏重 FP16/量化执行，不支持的算子自动回落基础包 CPU/XNNPACK。
   - `onnxruntime-ep-neuropilot` 暴露了零拷贝接口 `NeuronEp_RegisterDmabuf`，Phase 2b 先走通用 memfd 路径，实测拷贝占比显著后再评估接入。
   - 初始化失败则继续尝试 NNAPI 回退。
4. **NNAPI 尽力而为回退**：若无可用厂商后端（或未安装对应厂商包），用 NDK `ANeuralNetworks_getDeviceCount` / `ANeuralNetworksDevice_getName` 枚举设备并排除 `nnapi-reference`。仍有设备则在同一基础 `libonnxruntime.so` 上启用 NNAPI EP 并设 `NNAPI_FLAG_CPU_DISABLED`（Google 自 Android 15 起弃用 NNAPI，但 ORT 1.32.0 仍保留 `OrtSessionOptionsAppendExecutionProvider_Nnapi`）；没有设备则报告无后端。
5. `ro.soc.manufacturer`、`ro.soc.model`、`ro.board.platform` 只写入 `query_caps` 返回的 `soc` 字段供诊断（API 29/30 无 `ro.soc.*`），不作后端判断依据。

### 2.5 QNN Skel 落盘与编译缓存（Phase 2a）

- Hexagon `libQnnHtpV<N>Skel.so`（v68/v69/v73/v75/v79/v81；此前对 `qnn-runtime:2.42.0` 实测 6 个原始共 85.4 MB，升级版本后重新统计）是 ELF32，不能放进 `lib/`（APK 审计要求 ELF64）。构建期用 `@zstd//:zstd_cli`（`-19`）打包为单个固实归档 `assets/inference/qnn/skel.tar.zst`（`split_inference_qnn` 内 `ZIP_STORED` 避免二次压缩）。
- 首次选中 QNN 时，经 `//bindings/zstd`（**注意**：当前 `bindings/zstd/src/lib.rs` 仅封装了无魔数单块字典压缩/解压，且底层 `zstd` 版本为 `1.6.0`、Android 构建为 `-DZSTD_MULTITHREAD=0`；Phase 2a 须先补充标准帧流式解压接口）解压到 `<filesDir>/inference/qnn/<qnn_version>/`：先写临时目录、`fsync`、`chmod 0444`，再 `rename` 发布。目录已存在就直接复用。
- 加载 QNN 前在 `InferenceRole` 进程内 `setenv("ADSP_LIBRARY_PATH", <该目录>)`，FastRPC 从这里加载 Skel。
- 编译缓存使用 ORT 会话配置 `ep.context_enable=1`、`ep.context_file_path=<codeCacheDir>/inference/epctx/<key>.onnx`，`key = SHA-256(模型 ‖ 权重 ‖ ORT 版本 ‖ QNN 版本 ‖ ro.soc.model)`；命中时直接加载缓存模型。容量上限待 Phase 2a 测量后定。

### 2.6 会话与执行

- `load_model`：确认两个 memfd 带 `F_SEAL_SHRINK|F_SEAL_GROW`（防客体截断引发 `SIGBUS`）后 `mmap(PROT_READ, MAP_SHARED)`；`CreateSessionFromArray(模型)`，权重经 `AddExternalInitializersFromFilesInMemory` 以 location `asl-weights` 引用映射区；映射保持到会话释放。
- `run`：输入用 `CreateTensorWithDataAsOrtValue` 直接包住 arena 映射；输出由宿主 ORT 分配，运行后拷进 arena 输出区，返回 `(outputs, host_run_ns, required_bytes)`。输出区容量不够时返回 `outputs = []` 与所需的 `required_bytes > 0`（不做错误字符串解析）；正常成功时 `required_bytes = 0`。
- 同一连接内请求串行；连接之间并行，阻塞调用放进 `spawn_blocking`。会话不跨连接共享：宿主 memfd 不带写封印，客体加载后仍能改内容。

---

## 3. 协议（`contracts/dbus/src/inference.rs`）

与现有 `CodecRole`、`CameraRole`、`BluetoothRole`、`TpmRole` 及客体 `DisplayAgent1` 保持一致，控制面统一采用无 `dbus-daemon` 的 **P2P D-Bus（`zbus 6.7.0`）**（不再新增 `inference.proto` / `prost` 或自研 `SOCK_SEQPACKET` 帧层）：

- **传输与鉴权**：`AF_UNIX` `SOCK_STREAM`（`P2pDbusServer`），使用 **`AuthMode::Anonymous`**（`0o666` socket 权限，隔离边界由容器 bind mount 承担；与 `runtime/display/rust/server/src/kms/agent.rs` 服务 `asl-guest-agent` 的 `dev.asl.DisplayAgent1` 完全同型）。
- **对象与接口**：对象路径 `/dev/asl/Inference`（`INFERENCE_OBJECT_PATH`），接口名 `dev.asl.Inference1`（`INFERENCE_INTERFACE_NAME`）。
- **代码生成与内省**：照 `contracts/dbus/src/{agent,codec,tpm}.rs` 用 `define_service_interface!` + `#[zbus::interface(name = "dev.asl.Inference1", proxy(...))]` 单源定义；自动生成强类型 `InferenceProxy` 供 `guest/inference/` 直接调用，并在 `contracts/dbus/src/lib.rs` 的 `introspect_by_names` 登记 `"inference"` 以接入 `dbus_introspect` 与 `dbus_contracts_test`（如需 Go 客户端可经 `//bazel/rules:dbus_go.bzl` 自动生成）。
- **错误映射**：复用 `contracts/dbus/src/errno.rs` 的 `dev.asl.Error.<ERRNO_NAME>`（`asl_dbus_contracts::Result<T>`）：
  - `EINVAL`：未知后端枚举、越界偏移、缺封印、非法参数、`fds.len() != sizes.len()`
  - `ENOTSUP`：无 NPU 后端、算子或 opset 不支持（客体整图回落 CPU）
  - `EIO`：后端运行失败
  - 输出区不足不靠错误字符串传大小，而是通过 `Run` 返回值中的 `required_bytes > 0` 强类型带回（§2.6）。
- **FD 传递与先发后写**：模型、权重和张量全部放在经 D-Bus `SCM_RIGHTS`（`zbus::OwnedFd`）传递的 memfd 里。Sentry 在第一次发送客体 memfd 时新建宿主 memfd 并把已有内容整份拷过去（`3rdparty/gvisor/pkg/sentry/fsimpl/tmpfs/regular_file.go` 的 `prepareHostMemFD`），之后客体映射直接落在宿主 memfd 上，因此**必须先发空 memfd 再写入**。
- **宿主与客体出自同一构建**：不做版本协商；后端枚举数值遇到未知值一律返回 `EINVAL`。`query_caps`、`load_model` 与 `run` 中的 `out_args` 均须在 `#[zbus::interface]` 上显式标注，以生成清晰的 D-Bus 内省 XML。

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
    /// 返回 `(backends, soc, ort_version, npu_devices, installed_vendors)`。
    /// `backends` 为空表示无可用 NPU；`installed_vendors` 如 `["qnn"]` / `["neuropilot"]`。
    async fn query_caps(
        &self,
    ) -> crate::Result<(Vec<u32>, String, String, Vec<String>, Vec<String>)>;

    /// `fds` 数量须与 `sizes` 一致，发送时内容为空；返回分配的 memory id 列表。
    async fn attach_memory(
        &self,
        sizes: Vec<u64>,
        fds: Vec<zbus::OwnedFd>,
    ) -> crate::Result<Vec<u32>>;

    async fn detach_memory(&self, id: u32) -> crate::Result<()>;

    /// `weights_memory == 0` 表示无外部权重（外部数据 location `"asl-weights"`）。
    /// 返回 `(model_id, backend_id)`。
    async fn load_model(
        &self,
        model_memory: u32,
        model_bytes: u64,
        weights_memory: u32,
        weights_bytes: u64,
    ) -> crate::Result<(u32, u32)>;

    async fn unload_model(&self, model: u32) -> crate::Result<()>;

    /// 返回 `(outputs, host_run_ns, required_bytes)`。
    /// `required_bytes > 0` 表示输出区不足，`outputs` 为空；`required_bytes == 0` 表示成功。
    async fn run(
        &self,
        model: u32,
        arena_memory: u32,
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
impl InferenceInterface { /* 委托至 self.svc()，并标注 #[zbus(out_args(...))] */ }
```

---

## 4. 客体（`guest/inference/` → `/mnt/asl/opt/inference/`）

### 4.1 插件 EP `libasl.inference.ort.so`

纯 Rust `cdylib`（命名遵循仓库 `libasl.<domain>[.<component>].so` 点分规范，与 `libasl.codec.vaapi.so` 同型）：edition 2024，`-Crelocation-model=pic`，平台 `//bazel/platforms:linux_arm64_gnu`，`DT_NEEDED` 只有 glibc。只导出 `CreateEpFactories` 与 `ReleaseEpFactory`，用 `#[unsafe(no_mangle)] pub extern "C" fn` 写（`//bazel/lint:no_handwritten_c_ffi` 只禁止手写 `extern "C" { ... }` 导入块）。不链接 `libonnxruntime.so`，全部调用经 ORT 传入的 `OrtApiBase`。

- **D-Bus 客户端**：照 `guest/graphics/agent/src/host_client.rs`，用 `zbus::connection::Builder::unix_stream(std_stream).p2p().auth_mechanism(AuthMechanism::Anonymous).build().await` 建连并包装为 `InferenceProxy`；因 `zbus` 契约代理为异步，EP 内部维护一个轻量的 `current_thread` Tokio runtime，在会话互斥锁下经 `block_on` 同步驱动（不给 `zbus` 额外开启 `blocking` feature）。
- **绑定**：bindgen 处理 `onnxruntime-linux-aarch64-1.24.4.tgz` 的 `include/onnxruntime_c_api.h` 与 `onnxruntime_ep_c_api.h`，请求 `GetApi(24)`（客体与宿主通过 P2P D-Bus 契约解耦，不共享内存 ABI）。客体 ORT 低于 1.24 时返回空，`CreateEpFactories` 返回错误，ORT 照常运行，只是没有这个 EP。
- **工厂**：EP 名 `AslNpu`，厂商 `ASL`。`GetSupportedDevices` 用短连接调 `query_caps`。`backends` 非空时用 `CreateHardwareDevice(OrtHardwareDeviceType_NPU, ...)` 建虚拟 NPU 设备（元数据写 `soc` 与后端名）并 `CreateEpDevice`；为空或 socket 不存在时不返回设备。
- **`CreateEp`**：每个 ORT 会话一个 `OrtEp` 实例，持有自己的懒连接和一把互斥锁，同一会话内的并发 `Run` 串行。
- **`GetCapability(graph)`**：
  1. 只处理顶层图，嵌套子图的调用不认领。图输入输出含字符串或非张量类型时不认领。
  2. 把 `OrtGraph` 序列化为 ONNX `ModelProto`，照 ORT 仓库的 `include/onnxruntime/core/providers/utils/ort_graph_to_proto.h` 用 Rust 重写。`onnx.proto` 取自固定版本的 ONNX 发布包，用 prost 生成（注意：仅客体序列化 ONNX 模型结构需要 `onnx.proto`，与控制面 IPC 无关）。初始化器数据（经 `ValueInfo_GetInitializerValue` 读取）写进 weights memfd，proto 里标为外部数据（location `asl-weights`，带 offset 和 length）。
  3. `attach_memory` 发送空 memfd，写入模型和权重，再调 `load_model`。成功就用 `EpGraphSupportInfo_AddNodesToFuse` 认领全部节点。失败不认领，经 ORT logger 记录宿主的错误信息，同一图只记一次。
  4. ORT 会对同一图多次调用 `GetCapability`，按图身份缓存已加载的 `model`。
- **`Compile`**：为融合节点生成 `OrtNodeComputeInfo`，绑定 `model` 与输出名顺序。
- **`Compute`**：按需扩大 arena（新 memfd 调 `attach_memory`，旧的调 `detach_memory`），拷入输入，调 `run`。若返回 `required_bytes > 0`，按 `required_bytes` 扩容并重试一次。最后用 `KernelContext_GetOutput` 按返回形状分配输出并拷回。
- **断线恢复**：遇到连接断开/I/O 错误就重连，用仍持有的 memfd 重新 `attach_memory` + `load_model`，重试当前 `run` 一次；仍失败返回 `ORT_EP_FAIL`。
- **已知成本**：客体 ORT 持有一份权重，weights memfd 是第二份，QNN/Neuron 编译结果是第三份。Phase 1 记录各模型的 PSS，再决定是否优化。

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

C/C++ 用 `OrtApi::RegisterExecutionProviderLibrary` + `SessionOptionsAppendExecutionProvider_V2`，或 `SessionOptionsSetEpSelectionPolicy(PREFER_NPU)`。所有非内置 EP 都这样注册，ORT 没有免代码注册的机制。

### 4.3 诊断 CLI 与打包

- `asl-inference-info` 与 EP 共用同一个轻量的客体连接辅助模块（复用 `asl_dbus_contracts::inference::InferenceProxy`），一行输出连接状态、SoC、后端、已安装厂商包、NPU 设备名与宿主 ORT 版本。
- 目标 `//guest/inference:inference_erofs`（照 `guest/codec/BUILD.bazel`，`erofs_layer` + `erofs_image(block_size = 16384)`），作为 `split_inference` 的 `assets/features/inference.erofs` 按需懒挂到 `/mnt/asl/opt/inference`：

```text
/mnt/asl/opt/inference/
├── bin/asl-inference-info
├── lib/libasl.inference.ort.so
└── licenses/ASL-GPL-3.0.txt
```

- 构建期 ELF 检查直接复用 `guest_elf_audit`（`//bazel/rules:elf_audit.bzl`）：AArch64 ELF64、glibc 符号版本 ≤ `GLIBC_2.38`、`forbid_static_tls`、`forbid_runpath`、`DT_NEEDED` 限制；若要断言 EP 动态导出仅包含 `CreateEpFactories` 与 `ReleaseEpFactory`，给 `guest_elf_audit` 增加导出符号集合检查（复用 `bazel/rules/elf_audit.py` 的 `read_exported_symbols`），不改动 `guest/graphics/pack_bundle.py`。

---

## 5. 引擎、Sentry、分包打包与依赖

### 5.1 引擎与 Sentry

| 文件 | 改动 |
| --- | --- |
| `runtime/core/go/mountspec/paths.go` | 新增 `InferenceRunMount = RunMountPath + "/inference"` |
| `runtime/core/go/sentry/pkg/sentry/boot/resources.go` | `knownFeatureImages` 与 `enabledFeatureImages` 增加 `{featureName: "inference", mountSubdir: "inference"}`（当 `spec.Annotations[inferenceAnnotation] == "true"` 时懒挂 `features/inference.erofs` 至 `/mnt/asl/opt/inference`） |
| `runtime/engine/go/runtime.go` | 新增 `inferenceAnnotation = "dev.asl.inference"` 与 `configureInference`，照 `configureAudio`：值只认 `true`/`false`；建 `<dataDir>/run/inference`（0755）；以 `bind,ro` 挂到 `/mnt/asl/run/inference`；更新 `sentrySpec` 注释。不注入环境变量，`exec.go` 不改 |
| `app/packaging.bzl` | `FEATURE_SPLITS` 新增 `inference`（Phase 1）、`inference_qnn`（Phase 2a）、`inference_neuropilot`（Phase 2b），按 §5.2 映射 `native_libs`、`stored_asset_files`、`compressed_asset_files`、`required_entries` |
| `app/BUILD.bazel` | 照 `audio_permissions_manifest` 等按厂商拆分纯 manifest-only `android_library`（`qnn_native_libs_manifest`、`neuropilot_native_libs_manifest`），仅聚合 `<uses-native-library android:required="false"/>` 到 `base`；`app/BUILD.bazel` 的分包与 AAB 审计会自动遍历 `FEATURE_SPLITS` |

### 5.2 分包内容与体积

APK 审计（`bazel/rules/apk_audit.py`）要求 `lib/` 下全是 ELF64、`PT_LOAD` 对齐 ≥ 16 KB、`ZIP_STORED`，EROFS 资产为 16 KB 块且 `ZIP_STORED`。

| 分包（Split APK） | APK 内路径 | 来源 | 阶段 |
| --- | --- | --- | --- |
| `split_inference`（基础包） | `lib/arm64-v8a/libasl.inference.so` | `//runtime/inference/rust`，共享 `base` 已有 `libc++_shared.so`、`libmimalloc.so`（2a 另共享 `libzstd.so`） | 1 |
| `split_inference`（基础包） | `lib/arm64-v8a/libonnxruntime.so` | `com.microsoft.onnxruntime:onnxruntime-android:1.32.0`（36.3 MB，CPU/XNNPACK + NNAPI） | 1 |
| `split_inference`（基础包） | `assets/features/inference.erofs` | `//guest/inference:inference_erofs`（`ZIP_STORED`，16 KB 块） | 1 |
| `split_inference`（基础包） | `assets/licenses/inference/onnxruntime-LICENSE.txt` | ORT `LICENSE`（`_COMPRESSED_ASSET_FILES`） | 1 |
| `split_inference_qnn`（高通包） | `lib/arm64-v8a/libQnnHtp.so`、`libQnnHtpPrepare.so`、`libQnnSystem.so`、`libQnnHtpV{68,69,73,75,79,81}Stub.so` | `com.qualcomm.qti:qnn-runtime`（Maven Central 截至 2026-12 最新为 `2.53.0`；开工前须核实与所选 ORT-QNN 的精确配对版本；此前 `2.42.0` 实测合计 92.9 MB） | 2a |
| `split_inference_qnn`（高通包） | QNN EP 库 | 首选 `com.qualcomm.qti:onnxruntime-android-qnn`（plugin EP，复用基础包 `libonnxruntime.so`）；若 ABI/版本不兼容则回退为 `com.microsoft.onnxruntime:onnxruntime-android-qnn:1.29.0` 改名 `libonnxruntime_qnn.so`（+24.0 MB） | 2a |
| `split_inference_qnn`（高通包） | `assets/inference/qnn/skel.tar.zst` | 6 个 ELF32 `libQnnHtpV<N>Skel.so`（`2.42.0` 原始 85.4 MB）经 `@zstd//:zstd_cli -19` 固实打包，`ZIP_STORED` | 2a |
| `split_inference_qnn`（高通包） | `assets/inference/vendors/qnn.json`、`assets/licenses/inference/qnn/*` | `runtime/inference/assets/vendors/qnn.json` 与 QNN `LICENSE.pdf`/`NOTICE.txt` | 2a |
| `split_inference_neuropilot`（联发科包） | `lib/arm64-v8a/libonnxruntime_providers_neuropilot.so` | 由 `onnxruntime/onnxruntime-ep-neuropilot` 针对 Android `arm64-v8a` 编译（MIT，复用基础包 `libonnxruntime.so`） | 2b |
| `split_inference_neuropilot`（联发科包） | `lib/arm64-v8a/libneuron_op_capability.so` | `onnxruntime/onnxruntime-ep-neuropilot` GitHub Releases 对应 `android-arm64-v8a` 闭源预编译库 | 2b |
| `split_inference_neuropilot`（联发科包） | `assets/inference/vendors/neuropilot.json`、`assets/licenses/inference/neuropilot/*` | `runtime/inference/assets/vendors/neuropilot.json` 与 MIT/闭源许可文本 | 2b |

- 每个 `.so` 都过 `android_elf_audit`（16 KB 对齐、无 `DF_STATIC_TLS`、API 29 符号闭包）。`QnnHtp*Stub.so` 依赖 vendor 库 `libcdsprpc.so`，`neuropilot` 依赖设备侧 `libneuronusdk_adapter*.mtk.so`，各自在 `bindings/{qnn,neuropilot}/` 提供只含所需导入符号的审计桩作 `extra_providers`（不打包）。
- 体积估算（`base` 零增量）：
  - `split_inference`（Phase 1）：约 **+37 MB**（`libonnxruntime.so` 需 `ZIP_STORED`）。
  - `split_inference_qnn`（Phase 2a）：插件 EP 路线约 **+93 MB `lib/`** + **~10–20 MB `skel.tar.zst`**（另加 plugin EP 库本身，以实测为准）；一体化 AAR 回退路线再多 **~24 MB** `libonnxruntime_qnn.so`（合计约 127–137 MB，受 16 KB 对齐与 `ZIP_STORED` 限制）。
  - `split_inference_neuropilot`（Phase 2b）：不打包设备侧 Neuron 运行库，仅含 EP 与 capability 探测库（以构建实测为准）。

### 5.3 依赖接入

| 依赖 | 方式 |
| --- | --- |
| Android ORT / QNN AAR | 在 **`bazel/overlays/remote_deps.MODULE.bazel`** 用 `remote_deps.file` 固定 Maven Central 版本化 URL（摘要进 `MODULE.bazel.lock`）。新增一条通用规则从 AAR 抽取 `jni/arm64-v8a/*.so` 与 `headers/`（参照 `bazel/rules/aar_prefab.bzl`，通用命名）。不走 `rules_jvm_external`，因为只用原生库，要逐个映射和审计 |
| `onnxruntime-ep-neuropilot` 源码 | `bazel/overlays/remote_deps.MODULE.bazel` 用 `remote_deps.archive` 固定 commit + Bazel overlay 构建。**遵守单源依赖铁律（`//bazel/lint:no_duplicate_deps`）**：禁止执行其 CMake `FetchContent` 拉取 `protobuf`/`ONNX`/`GSL`，统一复用仓库既有依赖源与 ORT `1.32.0` 头文件 |
| `libneuron_op_capability.so` | `remote_deps.file` 固定 GitHub Release `android-arm64-v8a` 产物 URL（SHA-256 锁定在 `MODULE.bazel.lock`） |
| 客体 ORT 头文件 | `remote_deps.archive`：GitHub release `v1.24.4` 的 `onnxruntime-linux-aarch64-1.24.4.tgz`，只用 `include/` |
| `onnx.proto` | `remote_deps.file`，固定 ONNX 发布版本（如与仓库其他目标共用，先核查单一来源） |
| 测试模型（如 ONNX Model Zoo MobileNetV2 FP32/INT8） | `remote_deps.file`，只给 **`//tests/device`** 用，不进 APK |
| 新 Rust crate | 在 **`bazel/toolchains/rust/rust.MODULE.bazel`** 的 `crate.from_cargo` 登记，源码目标加进 `bazel/lint/BUILD.bazel` 的 `_RUST_2024_TARGETS` |

bindgen 照现有写法：`cargo_build_script` + `@crates//:bindgen` + `//bazel/toolchains/ndk:{clang,libclang_files,libclang_runtime_files}`。宿主参照 `runtime/audio/rust/BUILD.bazel`，客体参照 `guest/graphics/egl/BUILD.bazel`（加 `@linux_arm64_gnu_sysroot//:sysroot`）。不引入新工具链。

---

## 6. 实施步骤与验收

### 6.1 Phase 1：基础包 `split_inference` + NNAPI/CPU

每步一个提交，每步结束时 `bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release` 通过。

| 步骤 | 内容 | 本步验证 |
| --- | --- | --- |
| 1 | 新增 `contracts/dbus/src/inference.rs`（`dev.asl.Inference1` / `/dev/asl/Inference`，含 `BACKEND_NEUROPILOT`、`installed_vendors`）并在 `contracts/dbus/src/lib.rs` 登记 `"inference"` | `//contracts/dbus:dbus_contracts_test` 与 `dbus_contracts_clippy_{host,android}_test` 通过 |
| 2 | 将 `runtime/audio/rust/src/endpoint.rs` 的 `Endpoint` 参数化文件名并迁至 `framework/foundation/rust/core/`，音频改用 | `audio_host_test` 通过，真机播放不变 |
| 3 | §5.3 的 Phase 1 依赖（`onnxruntime-android:1.32.0`、`onnxruntime-linux-aarch64-1.24.4`、`onnx.proto`、测试模型）与通用 AAR 抽取规则；`libonnxruntime.so` 过 `android_elf_audit` | 审计与 `no_duplicate_deps` 通过 |
| 4 | `runtime/inference/rust`：接入 `P2pDbusServer`（`AuthMode::Anonymous`）、加载基础 `libonnxruntime.so`、实现 `vendors/*.json` 扫描框架与 NNAPI 回退；契约与参数校验单测（越界偏移、缺封印、未知枚举、`fds/sizes` 不匹配、描述符校验） | 宿主单测通过（含内存 D-Bus 端到端环回） |
| 5 | `runtime/inference/kotlin` + `app/packaging.bzl` 注册 `split_inference` + `app/BUILD.bazel` 分包审计 | `base` 与 `split_inference` APK/AAB 审计通过，`assets/asl-services/inference/` 含 `RoleFactory` 与 `ContainerDriver` |
| 6 | `guest/inference/`：`InferenceProxy` 客体客户端、`libasl.inference.ort.so`、`asl-inference-info`、`inference_erofs` | `guest_elf_audit`（含导出符号集合检查）通过 |
| 7 | `mountspec/paths.go`、`boot/resources.go` 懒挂载、`runtime/engine/go/runtime.go` 标签与挂载 | Go 单测通过 |
| 8 | `//tests/device` 新增 `inference` 子命令：推送测试模型，在容器内对比客体 CPU EP 与 `AslNpu` 的输出，取回结果 | 模拟器跑通 |
| 9 | 正式文档：新增 `docs/subsystems/inference/overview.md`（顶部含 `对应代码：`），在 `docs/guide/running.md` 加 `dev.asl.inference` 与 §4.2 用法；写 `runtime/inference/AGENTS.md`（配 `CLAUDE.md` 软链）并登记根 `AGENTS.md` | `//bazel/lint:repo_layout_test` 通过 |

Phase 1 验收：
- **未装 `split_inference`（仅装 `base`）**：请求 `dev.asl.inference=true` 抛出 `FeatureNotInstalledException`；未请求时零影响。
- **模拟器（仅装 `split_inference`）**：`asl-inference-info` 显示后端为空且 `installed_vendors` 为空，`get_ep_devices()` 中无 `AslNpu`，推理走客体 CPU。
- **麒麟 980 真机（Release 分包 APK，仅装 `split_inference`）**：
  - NNAPI 后端生效（作为兼容兜底）。FP32 模型与客体 CPU EP 最大绝对误差 ≤ 1e-3，INT8 模型 top-1 一致。
  - 连续 500 轮“加载 → 推理 10 次 → 卸载”，FD 净增长为 0，PSS 回到基线 ±5%。
  - 推理中对客体进程 `SIGKILL`，宿主 1 s 内释放该连接资源。
  - 杀掉 `InferenceRole` Employee 后，客体 EP 自动重连恢复。
  - 断开全部连接且无活跃模型后 30 s，`InferenceRole` 自动退出。

### 6.2 Phase 2a：高通厂商分包 `split_inference_qnn`（需确认许可与高通真机）

内容：
- `//bindings/zstd` 补充标准帧流式解压接口（单测覆盖流式分块与损坏帧）。
- `pack_feature_split` 支持无 Kotlin/DEX 的纯原生库/资产 split（`hasCode = false`）。
- 新增 `bindings/qnn/`、`runtime/inference/assets/vendors/qnn.json`、`app/packaging.bzl` 注册 `split_inference_qnn`、`app/BUILD.bazel` 聚合 `libcdsprpc.so` 的 `<uses-native-library android:required="false"/>`。
- 实现 Skel 落盘、`ADSP_LIBRARY_PATH`、优先 plugin EP（不行再切换一体化 AAR 回退）与 EPContext 编译缓存（§2.4、§2.5）。

验收：
- 仅装 `split_inference` 不装 `split_inference_qnn` 时，不加载 QNN，按 NNAPI/CPU 回落。
- 同时安装两包后，`asl-inference-info` 显示 `BACKEND_QNN_HTP` 且 `installed_vendors` 含 `"qnn"`。
- 量化 MobileNetV2 与一个 Transformer 类模型在 HTP 上跑通，精度标准同 Phase 1；冷编译与缓存命中分别计时。
- QNN 初始化失败时降级到 NNAPI/无后端，客体回落 CPU。

### 6.3 Phase 2b：联发科厂商分包 `split_inference_neuropilot`（需确认闭源库许可与天玑真机）

内容：
- 新增 `bindings/neuropilot/`：以 Bazel overlay 编译 `onnxruntime/onnxruntime-ep-neuropilot`（禁 `FetchContent`，复用单源依赖），接入同架构 `libneuron_op_capability.so` 与 `libneuronusdk_adapter*.mtk.so` 审计桩。
- 新增 `runtime/inference/assets/vendors/neuropilot.json`、`app/packaging.bzl` 注册 `split_inference_neuropilot`、`app/BUILD.bazel` 聚合 `libneuronusdk_adapter.mtk.so` 与 `libneuronusdk_adapter.8.mtk.so` 的 `<uses-native-library android:required="false"/>`。
- `backend.rs` 支持预热伴随库 + `RegisterExecutionProviderLibrary` 注册 NeuroPilot EP 并配置 FP16/量化选项（§2.4）。

验收：
- 仅装 `split_inference` 不装 `split_inference_neuropilot` 时，按 NNAPI/CPU 回落。
- 天玑真机同时安装两包后，`asl-inference-info` 显示 `BACKEND_NEUROPILOT` 且 `installed_vendors` 含 `"neuropilot"`。
- FP16 与 INT8 模型跑通，INT8 top-1 与客体 CPU 一致，FP16 误差基线按实测记录。
- 固件未暴露 `libneuronusdk_adapter*.mtk.so` 或 EP 初始化失败时降级到 NNAPI/无后端，客体回落 CPU。
- 测量算子回落比例与延迟，评估是否需要覆盖率门槛及后续是否接入 `NeuronEp_RegisterDmabuf` 零拷贝。

### 6.4 Phase 3（可选）

- **x86_64 客体**：给 xta64 中的 x86_64 ORT 编一份同样的 `libasl.inference.ort.so`，协议与宿主分包不变。
- **更多厂商分包**：若三星 Exynos、Google Tensor 等推出官方 ORT plugin EP，沿用 `split_inference_<vendor>` + `vendors/<vendor>.json` 接入。

### 6.5 真机测量口径

遵守 `docs/testing/performance.md` 与 `docs/testing/validation.md`：只用真机 Release 分包 APK 出性能结论；按厂商后端（QNN / NeuroPilot / NNAPI）分别建档；至少 3 轮交替取中位数；首轮冷编译单列；先报绝对耗时再报倍数；原始样本放 `tests/build/reports/inference-<ts>/`。

| 维度 | 口径 |
| --- | --- |
| 端到端分段 | 客体拷入 arena 并发送；宿主收包；宿主 `OrtApi::Run`（`host_run_ns`）；宿主拷出与客体拷回；标明未归因部分 |
| 三方对照 | 同一模型、同一输入：A 客体 CPU EP；B 经插件 EP 的宿主 NPU；C 原生 Android 进程直接用同一宿主 ORT 配置（衡量代理开销）。记录冷启、稳态中位数与 P95、分进程 CPU% |
| 覆盖率影响 | 厂商 EP 或 NNAPI 只接部分节点时，整图转发相对 A 是快是慢（§1） |
| 内存与包体积 | 加载前后客体与 `InferenceRole` 的 PSS（§4.1 多份权重成本），以及 `base`、`split_inference`、各厂商分包的实际 APK 体积 |
