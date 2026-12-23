# Linux 客体通用 NPU 推理 — KServe v2 / Triton 兼容服务（Agent 执行计划）

本文件属于 `docs/todo/`，写给接手实施的代理。完成或放弃后按仓库约定删除。

## 0. 先读这里

**目标**：对齐业界标准推理服务协议 **KServe v2（Open Inference Protocol，NVIDIA Triton 兼容）**。Linux 容器直接使用**原版未修改的 `tritonclient`**（Python / C++ / Go / Java；Phase 1.5 可选加 HTTP/REST `curl`）调用宿主 `InferenceRole` 托管的官方 ONNX Runtime 与各厂商 NPU 后端。（本方案取代早期的 Plugin EP 与假 `libonnxruntime.so` 草案。）

**方案要点**：
1. **不移植 Triton Server C++ 本体**（庞大且无官方 Android 构建）；在宿主 `runtime/inference/rust/` 直接实现精简版 **`inference.GRPCInferenceService`**，底层执行交给宿主 `onnxruntime-android:1.32.0` + 独立 SPI 厂商分包。
   - **协议边界类比**：如同 `AudioRole` 对客体暴露标准 **PulseAudio 协议**、`DisplayRole` 暴露标准 **Wayland/Vulkan**，`InferenceRole` 对客体暴露标准 **KServe v2 gRPC**；宿主内部管理（`BossService` ↔ `InferenceRole`）仍走 `@BinderService`（`InferenceControl`）。
2. **宿主按“基础包 + 各厂商独立 SPI 分包”拆分**（`ApkServiceLoader` + 放入 `base` 的极薄 `backend_api`，专有厂商分包不进 GPL-3.0 单体包）。
3. **按容器严格隔离（`SHA-256(containerId)[:16]`，同 `DisplayRole`/`TpmRole`；拒绝 `--network container:<id>` 共享网络子容器）**：
   - Socket：`<dataDir>/run/inference/<hex16>/s/grpc.sock`（`chmod 0o666` 以兼容容器内非 root UID，`decorfs/vfs_socket.go:203` 校验 `MayWrite`；`bind,ro` 仅挂进该容器 `/mnt/asl/run/inference/`，由目录隔离保证归属；Android `sun_path` 约 78 B < 108 B）。
   - 模型仓库：`<dataDir>/run/inference/models/<hex16>/`（`bind,rw` 挂至 `/mnt/inference/models`，不在 `0555` `/mnt/asl` 骨架下）；宿主加载时将模型与外部权重读入宿主私有内存/目录后立即关闭容器可写 FD，**防止 `ftruncate(0)` 触发 `SIGBUS` 并消除常驻双份权重**。
   - 系统共享内存（`/dev/shm`）：**保持容器原生 `tmpfs` `/dev/shm` 不变**（`decorfs`、`boot/resources.go`、`core.erofs` 零改动；仅需在 `3rdparty/gvisor` 的 `tmpfs/regular_file.go` 改几行避免普通 `/dev/shm` 文件把默认哨兵 `F_SEAL_SEAL` 透传到宿主 `memfd`，并阻止含该特性的容器 checkpoint/restore；天然 `TMPFS_MAGIC`、纯内存零闪存回写、不影响同容器 Chrome/Python `multiprocessing`）。通用能力 **`dev.asl.Shm1` + `dev.asl.ShmSink1`**（`contracts/dbus/src/shm.rs`，`/dev/asl/Shm` 与 `/dev/asl/ShmSink`）与 Sentry 通用组件 `hostdev.ShmExporter`（`runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev/shm_exporter.go`）与推理业务彻底解耦；`InferenceRole` 仅作为第一个消费者，在 `<dataDir>/run/inference/<hex16>/dbus.sock`（`0o600`，**不挂入容器**，`sun_path` 约 76 B）复用 `//framework/dbus`（`AuthMode::External`）暴露 `dev.asl.Inference1`（`Attach()`）与 `dev.asl.ShmSink1`（`Deliver(req_id, fd)`）。Sentry 经 `hostdev.DialP2pDbus` 拨号后先 `shmExporter.ExportOn(conn)` 再调 `Attach()`；注册时 `InferenceRole` 反向调用 `dev.asl.Shm1.Lookup(req_id, key) -> ()`，Sentry 在 `O_NOFOLLOW` 打开并 `PrepareHostMemFD`/`dup` 后**同步出站调用 `ShmSink1.Deliver(req_id, dupFD)`**，返回后立即 `Close(dupFD)` + `DecRef`（规避 `godbus v5.2.4` `Export` 返回 `UnixFD` 的 UAF 与永久 FD 泄漏），`InferenceRole` 施加 `F_SEAL_SHRINK`（免疫跨容器 `SIGBUS`）后零拷贝 `mmap`（`Arc` 跨在途推理保活）。

```mermaid
flowchart LR
    subgraph Guest["Linux 容器（--label dev.asl.inference=true）"]
        Client["原版 tritonclient（Python/C++/Go/Java）"]
        Models["/mnt/inference/models<br/>（读写 bind 宿主隔离目录）"]
        Shm["/dev/shm<br/>（原生 tmpfs，零改 decorfs；<br/>gVisor 仅修默认 F_SEAL_SEAL 透传）"]
        Client -->|"写入模型 / 调 RepositoryModelLoad"| Models
        Client -->|"shm_open('/key') / mmap"| Shm
    end
    Client -->|"unix:///mnt/asl/run/inference/grpc.sock<br/>KServe v2 gRPC（tonic）"| Srv
    subgraph Base["base（< 2 KB 接口）"]
        Api["backend_api: InferenceBackendProvider"]
    end
    subgraph CoreSplit["split_inference（基础推理分包，MIT/GPL-3.0）"]
        Srv["InferenceRole / libasl.inference.so<br/>KServe v2 gRPC Server + 路径安全校验"]
        Ort["libonnxruntime.so<br/>（ORT 1.32.0，CPU/XNNPACK + NNAPI）"]
        Srv --> Ort
    end
    subgraph SentryHost["Sentry（Go）"]
        Exporter["hostdev.ShmExporter<br/>（dev.asl.Shm1 + ShmSink1.Deliver）"]
    end
    subgraph Vendors["各自独立的厂商分包（SPI 注册，不进 GPL 单体包）"]
        Qnn["split_inference_qnn<br/>QnnBackendProvider + QNN EP 2.9.0 + qnn-runtime 2.53.0"]
        Np["split_inference_neuropilot<br/>NeuroPilotBackendProvider + v0.4.0 双 .so"]
    end
    Qnn -.->|"@AutoService"| Api
    Np -.->|"@AutoService"| Api
    Srv -->|"ApkServiceLoader 发现"| Api
    Srv -.->|"读入私有内存"| Models
    Srv <-->|"dbus.sock（P2P D-Bus，SCM_RIGHTS）<br/>Lookup / Deliver(memfd)"| Exporter
    Exporter -->|"O_NOFOLLOW + PrepareHostMemFD"| Shm
    Ort -->|"RegisterExecutionProviderLibrary"| Qnn
    Ort -->|"RegisterExecutionProviderLibrary"| Np
```

**已核查的许可证结论**（主仓 `//:LICENSE` 为 `GPL-3.0-only`）：

| 组件 | 许可证（已核实来源） | 结论与约束 |
| --- | --- | --- |
| `triton-inference-server/common`（`grpc_service.proto`、`model_config.proto`） | **BSD-3-Clause**（仓库 `LICENSE`） | 可拉取生成 Rust gRPC 服务端代码，保留版权声明 |
| `com.microsoft.onnxruntime:onnxruntime-android:1.32.0` | **MIT**（Maven POM） | 可随 `split_inference` 及单体包分发，兼容 GPL-3.0 |
| `ort` / `ort-sys` `2.0.0-rc.15`（Rust crate） | **MIT OR Apache-2.0**（`Cargo.toml`） | `default-features = false`、`load-dynamic`、`api-31`（`edition = "2024"`、`rust-version = "1.92"`，兼容仓库 `1.100.1`），兼容 GPL-3.0 |
| `com.qualcomm.qti:onnxruntime-android-qnn:2.9.0` | **MIT**（Maven POM） | 可随 `split_inference_qnn` 分发，兼容 GPL-3.0 |
| `com.qualcomm.qti:qnn-runtime:2.53.0` | **Qualcomm AI Stack License**（AAR 内 `LICENSE.pdf` 原文，147 KB） | **允许随应用分发**：第 1(iv) 条允许仅以目标码随应用集成并分发/再许可（禁独立分发 SDK）；须保留 `LICENSE.pdf` + `NOTICE.txt`（§2(b)）、禁逆向（§2(a)）、遵守禁止/高风险 AI 用途条款（§2(d)(e)）与 EAR 出口管制（§10(f)）；§10(h)(d) 声明不构成开源贡献。**`split_inference_qnn` 不得合入 GPL-3.0 单体包** |
| `onnxruntime/onnxruntime-ep-neuropilot` v0.4.0（源码与 `libonnxruntime_providers_neuropilot.so`） | **MIT**（仓库 `LICENSE`） | 可随 `split_inference_neuropilot` 分发（Release tar 包未附 `LICENSE`，从 tag `v0.4.0` 抽取） |
| `libneuron_op_capability.so`（v0.4.0 预编译能力库） | 随官方预编译发布包及 Google `com.google.ai.edge.litert:litert-npu-runtime-mediatek` 分发 | 隔离于可选 `split_inference_neuropilot`（`include_in_monolithic = False`，不合入 GPL-3.0 单体包），同包附带 `MIT-LICENSE.txt` |

**设备**：共享真机 `ERLDU19614006718` 是麒麟 980（API 29，NNAPI 1.1 `ipuadaptor`），可验证 NNAPI + CPU；用前先看 `/proc/loadavg`。正确性验证用模拟器 `Pixel_9a_2`（API 36）。Phase 2a 需骁龙 8 Gen 1 或更新真机，Phase 2b 需带 NeuroPilot 运行库的联发科天玑真机，目前均无。

---

## 1. 组成与分包

| 组件 | 位置 | 归属分包 | 职责 |
| --- | --- | --- | --- |
| 协议定义 | 上游 `triton-inference-server/common`（`remote_deps.archive` 固定 commit）的 `protobuf/{grpc_service,model_config}.proto`（仅前者 import 后者，无其他 import） | 编译期共享 | 经 `tonic-prost-build` + `//bazel/rules:protoc` 生成 Rust gRPC 代码与描述符集（供 `config.pbtxt` 解析） |
| 后端 SPI 契约 | `runtime/inference/kotlin/api/`（`//runtime/inference/kotlin/api:backend_api`） | `base`（入 `app/base/BUILD.bazel` `_APP_BASE_CODE_DEPS`） | 极薄纯 Kotlin 接口 `InferenceBackendProvider`（照 `driver_api`，`< 2 KB`） |
| 宿主原生服务 | `runtime/inference/rust/` → `libasl.inference.so` | `split_inference` | 按容器监听 KServe v2 gRPC（`tonic`）与宿主内部 P2P D-Bus（`//framework/dbus` + `zbus`，`dbus.sock`），反向调用 `Lookup` 收 `Deliver` 来的 `memfd` 并零拷贝 `mmap` |
| 宿主 Kotlin 角色 | `runtime/inference/kotlin/core/`（`//runtime/inference/kotlin/core`，`com.github.asl.sys.inference`） | `split_inference` | `InferenceRole`（`SharedSingleton`，`idleTimeout = null`）、`InferenceDriver`（`allowSubcontainer = false` + `onSingletonReady` + `onContainerRemoved`）、`InferenceControl` |
| 高通厂商包 | `runtime/inference/kotlin/qnn/` + `bindings/qnn/` | `split_inference_qnn`（`include_in_monolithic = False`） | `QnnBackendProvider` + `onnxruntime-android-qnn:2.9.0` + `qnn-runtime:2.53.0` |
| 联发科厂商包 | `runtime/inference/kotlin/neuropilot/` + `bindings/neuropilot/` | `split_inference_neuropilot`（`include_in_monolithic = False`） | `NeuroPilotBackendProvider` + 预编译 v0.4.0 双 `.so` |
| `ContainerDriver` 钩子 | `runtime/core/kotlin/.../{ContainerDriver,ContainerDriverRegistry,SentryRole}.kt` + `EmployeeHost`/`EmployeeTree`/`EngineContainerHost` | `base` | 给 `ContainerDriver` 增 `suspend fun onSingletonReady(...) = Unit`（`interface`）；补 `peekSingleton`（供同步 `onContainerRemoved` 不误拉起）；更新 `planAll` 全部调用方与测试 |
| 路径常量 | `runtime/core/go/mountspec/paths.go` | `base` | 新增 `InferenceRunMount = RunMountPath + "/inference"`、`InferenceModelsMount = "/mnt/inference/models"` |
| 缺包检测登记 | `runtime/core/kotlin/.../ContainerDriverRegistry.kt` | `base` | `DEFAULT_FEATURE_ANNOTATIONS` 登记 `dev.asl.inference` |
| 引擎标签与挂载 | `runtime/engine/go/runtime.go` | `base` | `dev.asl.inference=true` 时创建 2 个按容器目录、配置挂载并透传 `dev.asl.inference.socket`（拒绝子容器；不改 `/dev/shm`） |
| 通用 shm P2P 契约 | `contracts/dbus/src/shm.rs` | 编译期共享 | 独立于业务的通用单源契约 **`dev.asl.Shm1`**（`/dev/asl/Shm`，`Lookup(req_id: u64, key: &str) -> ()`）与 **`dev.asl.ShmSink1`**（`/dev/asl/ShmSink`，`Deliver(req_id: u64, fd: zbus::OwnedFd) -> ()`），复用 `dev.asl.Error.*` |
| 推理 P2P 契约 | `contracts/dbus/src/inference.rs` | 编译期共享 | 单源定义 `dev.asl.Inference1`（`Attach()`），用于连接就绪握手（零私有小协议） |
| Sentry 通用 shm 导出与接线 | `runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev/shm_exporter.go` + `pkg/sentry/boot/{kernel,devices,container}.go` + `boot/BUILD.bazel` | `base` | `hostdev.ShmExporter` 封装单段校验、`O_NOFOLLOW`、`tmpfs.PrepareHostMemFD`/`HostMemFD`/`dup` + 出站同步 `ShmSink1.Deliver` + `Close`/`DecRef`；`boot` 在 `r.Stage()` 有 `r.RootMountNamespace()` 后拨号 `dbus.sock`（含重连），在 `kernelDeviceSet.close` 关闭，并阻止 checkpoint/restore |
| `tmpfs` seal 修复 | `3rdparty/gvisor/pkg/sentry/fsimpl/tmpfs/regular_file.go` | `base`（子模块英文提交） | `prepareHostMemFD` 对非 `memfd_create` 的普通 `tmpfs` 文件不透传默认哨兵 `F_SEAL_SEAL`（`regular_file.go:142-147,1284-1293`），使宿主消费方可安全施加 `F_SEAL_SHRINK` |
| 分包与 manifest | `app/packaging.bzl`、`app/base/BUILD.bazel`、`app/BUILD.bazel`、`strings.xml` | 构建编排 | 登记 3 个分包；`base` 按厂商独立聚合 `<uses-native-library android:required="false"/>` |

厂商覆盖与后端路由：

| SoC | 所需分包 | 宿主执行后端 | 级别 |
| --- | --- | --- | --- |
| 高通骁龙（HTP v68–v85） | `split_inference` + `split_inference_qnn` | `com.qualcomm.qti:onnxruntime-android-qnn:2.9.0` + `qnn-runtime:2.53.0`（复用基础包 `libonnxruntime.so`） | 一等支持（Phase 2a） |
| 联发科天玑 / Genio NeuroPilot | `split_inference` + `split_inference_neuropilot` | `onnxruntime-ep-neuropilot` v0.4.0（EP 名 `NeuroPilotExecutionProvider`），运行期调用 `libneuronusdk_adapter.mtk.so` | 一等支持（Phase 2b，已落地） |
| Google Tensor、三星 Exynos、华为麒麟等 | 仅 `split_inference` | ORT 1.32.0 内置 NNAPI EP（禁用 `nnapi-reference`；Android 15 起弃用，仅兼容兜底） | 尽力而为（Phase 1） |
| 无 NPU、模拟器、或算子不支持 | 仅 `split_inference` | **宿主基础包 ORT CPU/XNNPACK EP**（始终可用） | 始终可用（Phase 1） |

---

## 2. 宿主（`runtime/inference/`）与按容器隔离设计

### 2.1 目录（遵守 `//bazel/lint:repo_layout_test`）

```text
runtime/inference/
├── AGENTS.md                                    # 模块约定（配 CLAUDE.md 软链），登记根 AGENTS.md
├── assets/licenses/                             # ORT MIT LICENSE + triton-common BSD-3-Clause LICENSE
├── kotlin/
│   ├── api/                                     # //runtime/inference/kotlin/api:backend_api（入 app/base _APP_BASE_CODE_DEPS）
│   │   ├── BUILD.bazel                          # 照 runtime/core/kotlin:driver_api
│   │   ├── backend-api-consumer-rules.pro       # R8 保留 InferenceBackendProvider 接口
│   │   └── src/main/kotlin/com/github/asl/sys/inference/backend/
│   │       └── InferenceBackendProvider.kt      # SPI 接口与 PreparedBackend 返回值
│   ├── core/                                    # //runtime/inference/kotlin/core（随 split_inference）
│   │   ├── BUILD.bazel                          # 照 runtime/codec/kotlin/BUILD.bazel（用 uniffi_android_library）
│   │   └── src/main/kotlin/com/github/asl/sys/inference/
│   │       ├── InferenceRole.kt                 # SingletonRoleFactory(KEY)，idleTimeout = null，isIdle 仅看 boundContainers
│   │       ├── InferenceDriver.kt               # SingletonContainerDriver(id = "inference", allowSubcontainer = false)
│   │       ├── InferenceControl.kt              # @BinderService：caps()、bindContainer(containerId)、unbindContainer(containerId)
│   │       ├── InferencePaths.kt                # 统一推导 <dataDir>/run/inference/{<hex16>/s/grpc.sock,<hex16>/dbus.sock,models/<hex16>}
│   │       └── InferenceSession.kt              # ApkServiceLoader 发现厂商后端 + 原生服务句柄
│   ├── qnn/                                     # //runtime/inference/kotlin/qnn（随 split_inference_qnn）
│   └── neuropilot/                              # //runtime/inference/kotlin/neuropilot（随 split_inference_neuropilot）
└── rust/
    ├── BUILD.bazel                              # rust_shared_library + cargo_build_script(tonic) + android_elf_audit + uniffi_kotlin_bindings
    ├── Cargo.toml / build.rs / uniffi.toml
    └── src/
        ├── lib.rs                               # UniFFI 导出 InferenceServer（open / bind_container / unbind_container / is_idle / caps / shutdown）
        ├── backend.rs                           # 基于 ort 2.0.0-rc.15（load-dynamic）：init_from、register_ep_library、ep::NNAPI 与 CPU/XNNPACK
        ├── repo.rs                              # 模型仓解析（prost-reflect 解 config.pbtxt + 自动从 ONNX 推断）、私有拷贝防 SIGBUS
        ├── shm.rs                               # P2P D-Bus (dbus.sock)：ShmProxy::lookup + ShmSink1::deliver 接 memfd、F_SEAL_SHRINK、零拷贝 mmap（Arc 保活）
        └── grpc_service.rs                      # 实现 inference.GRPCInferenceService（tonic UDS listener per container）

bindings/
├── qnn/                                         # Phase 2a：AAR JNI 抽取、16KB/API29 审计、libcdsprpc.so 审计桩、skel.tar.zst（-19 --long=25）
└── neuropilot/                                  # Phase 2b：v0.4.0 预编译双 .so 审计（无需 libneuronusdk_adapter 桩）
```

依赖纪律：
- `backend_api` 仅依赖 Kotlin 标准库（`< 2 KB`）；`qnn`/`neuropilot` 仅依赖 `backend_api` 与已在 `base` 的 `auto_service_annotations`，彼此零依赖。
- `runtime/inference/rust` **不链接 `libmimalloc.so`**；引入纯 Rust **`ort = "2.0.0-rc.15"`**（`default-features = false`、`features = ["std", "load-dynamic", "api-31", "nnapi", "xnnpack"]`——`ort-sys/build/main.rs:25-33` 在 `disable-linking` 下直接 `return`，**零联网、零 `bindgen`、零 C 头文件下载**；`src/lib.rs:104,156-160` 校验 `minor >= 31`，可直接加载 `libonnxruntime.so` `1.32.0` 无需降级；内置 `ort::init_from`、`Environment::register_ep_library`、`ort::ep::NNAPI`、`TensorRefMut::from_raw`），以及 `tonic 0.14` + `tonic-prost-build 0.14` + `hyper` + `prost-reflect`（与 `Cargo.lock` 现有 `prost = 0.14.6` / `tokio = 1.54.2` 对齐；`dep_policy.py` 仅禁 `protoc-bin-vendored`/`buf`/`cmake`），并复用仓库已有的 `//framework/dbus`（`P2pDbusServer`、`AuthMode::External`）、`zbus = "=6.7.0"`（`tokio`/`p2p`/`service`/`proxy`）与 `//contracts/dbus:asl_dbus_contracts`。
- 需扩充 `tools/rust-build-support`（或给 `runtime/inference/rust` 写专用 `build.rs`），支持 `tonic_prost_build` + descriptor set 输出（供 `prost-reflect` 解 `config.pbtxt`）+ `@protobuf//:protoc`。
- 新增 Rust crate 登记到根 `Cargo.toml`、`bazel/toolchains/rust/rust.MODULE.bazel`（`crate.from_cargo`）与 `bazel/lint/BUILD.bazel`（`_RUST_2024_TARGETS`）。

### 2.2 多容器绑定与生命周期（定死单一无竞态方案）

- **单例宿主 + 按容器独立 UDS listener**：`InferenceRole` 为 `RoleLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = null)`（`retainSelf = true`），避免多容器重复初始化 ORT/QNN/Skel。
- **`isIdle` 与 `trim()` 语义**：`Role.isIdle` 默认 `false`（`EmployeeService.kt:205-209` 仅在 `isIdle == true` 时才在 `trim()` 退出）。重写 `isIdle` 为 **`boundContainers.isEmpty()`**——绝不在仍有活跃容器 listener 时被 `trim()` 杀掉；`trim()` 到来时即便 `isIdle == false`，也主动通知 Rust 释放空闲的 `OrtEnv` 与无在途推理的模型会话。
- **启动前同步绑定（零竞态，不用 `inotify`）**：
  - 在 `//runtime/core/kotlin:driver_api` 的 `ContainerDriver`（`interface`，`ContainerDriver.kt:9`）增加极简默认空实现：`suspend fun onSingletonReady(endpoint: IBinder, containerId: String) = Unit`。
  - `ContainerDriverRegistry.planAll` 返回 `(driver, plan)` 配对（同步更新 `SentryRole.prepareSubcontainer`（`SentryRole.kt:198`）与 `ContainerDriverRegistryTest.kt:49,77,82,93,103,139`）；`SentryRole.executeDriverPlans` 对 `DriverPlan.SharedSingleton` 拿到 `ensureSingleton(factory.key)` 返回的 `SpawnedEmployee.endpoint` 后，在 `boot(...)` **之前**同步调用 `driver.onSingletonReady(spawned.endpoint, containerId)`。
  - `InferenceDriver.onSingletonReady` 经 `InferenceControl.bindContainer(containerId)` 同时创建 `<dataDir>/run/inference/<hex16>/s/grpc.sock`（**`chmod 0o666`**，匹配 `framework/dbus/src/server.rs:29,44`，因 `decorfs/vfs_socket.go:203` 校验 `MayWrite` 且需兼容容器非 root UID）与 `<dataDir>/run/inference/<hex16>/dbus.sock`（`chmod 0o600`，宿主内部给 Sentry 用）并启动 `tonic` + `zbus` listener，容器一启动即可直连。
- **`docker stop`、`docker rm` 与宿主重启恢复**：
  - `EmployeeHost`/`EmployeeTree`/`EngineContainerHost` 当前无 `peekSingleton`：新增仅查询不拉起的 `peekSingleton(key): IBinder?`。`ContainerDriver.onContainerRemoved`（`ContainerDriver.kt:24`）是同步 `fun`，会在**任意容器**被 `docker rm` 时对所有驱动调用。因此 `InferenceDriver.onContainerRemoved` **先检查 `<hex16>`/`models/<hex16>` 是否存在**（不存在直接返回，绝不为无关容器误拉起 `InferenceRole`）；若 `peekSingleton` 返回已存活句柄则异步派发 `unbindContainer(containerId)`，并删掉 `<hex16>`（含 `s/grpc.sock` 与 `dbus.sock`）和 `models/<hex16>`。
  - **`taskRuntime.Delete`（`runtime/engine/go/runtime.go:596-599`，`docker stop`）**：照 `display`/`tpm` 移除 `<hex16>` socket 目录，但**绝不删除 `models/<hex16>`**（确保 `docker stop && docker start` 不丢模型；重启时 `onSingletonReady` 重建 socket）；同时通知已存活的 `InferenceRole` 卸载对应会话与 shm 映射。
  - **宿主 `InferenceRole` 被 LMK 重启时重连**：Sentry 侧 `dbus.sock` 客户端复用 `vtpm`/`v4l2`/`bluetooth` 的退避重连循环（断开后重拨、`ExportOn`、重调 `Attach()`）。
- **进程内空闲释放**：所有容器均无活跃模型与在途推理时，Rust 内部计时 30 s 释放 `OrtEnv` 与后端句柄归还大头内存，保留各容器 listener。
- **并发与热重载安全**：模型会话与 shm 注册项全部用 `Arc` 持有；`RepositoryModelUnload`、热重载替换旧版本与 `SystemSharedMemoryUnregister` 仅从容器映射表中摘除，真正的 `OrtSession` 析构与资源释放推迟到最后一条在途 `ModelInfer` 返回后（零 UAF / `SIGSEGV`）。

### 2.3 SPI 厂商发现、QNN Skel 与后端选择

- 复用 `ApkServiceLoader` + `@AutoService(InferenceBackendProvider::class)`；`app/BUILD.bazel` 按厂商拆出 `qnn_native_libs_manifest`（`libcdsprpc.so`）与 `neuropilot_native_libs_manifest`（`libneuronusdk_adapter.mtk.so`），均以 `exports_manifest = 1` 合入 `_APP_BASE_PACK_DEPS`，`<uses-native-library android:required="false"/>` 置于 `<application>` 内。
- 各厂商 `prepare(context)` 在自身 `PathClassLoader` 完成硬件库探测、资产解压与原生库预加载：QNN 的 7 个 ELF32 Skel（原始 127.72 MiB）经 `@zstd//:zstd_cli -19 --long=25`（32 MiB 窗口，跨相邻架构去重实测压至 **16.90 MiB**；不复用 `SeekableZstdReader`——独立 8 MiB 帧为 26.38 MiB、默认 `-19` 8 MiB 窗口合并 tar 为 25.95 MiB，会白损约 9.4 MiB APK 体积）合并打包为 `assets/inference/qnn/skel.tar.zst`（`ZIP_STORED`）。运行时经 `framework/foundation` 通用 `ZstdTarExtractor`（基于 `//bindings/zstd` `StreamReader` + `ZSTD_d_windowLogMax = 25` + `tar` + `tempfile`）流式原子解压全部 7 个 Skel 至 `<noBackupFilesDir>/inference/qnn/2.53.0/`，再调 `Os.setenv("ADSP_LIBRARY_PATH", dir, true)`，完全交由 `libQnnHtp.so` 经 FastRPC 自动探测硬件并自选匹配 Stub/Skel（不做 SoC 型号硬编码或 `/vendor/lib/rfsa/adsp/` 文件名猜测）。
- **后端优先级**：QNN（`2.9.0` + `2.53.0`，HTP v68–v85，EPContext 缓存键含 `DeviceSocInfo.socModel()`，API 31+ 取非 `unknown` 的 `Build.SOC_MODEL`，否则回退 `Build.BOARD`/`Build.HARDWARE`）→ NeuroPilot v0.4.0（`NeuroPilotExecutionProvider`，支持 `NEURON_FLAG_USE_FP16` 等 15 个选项，默认空配置对齐官方 demo）→ NNAPI（`NNAPI_FLAG_CPU_DISABLED`）→ 宿主 CPU/XNNPACK（最终保底）。
- **防 `SIGBUS` 与 1× 稳态内存**：加载模型时将 `model.onnx` / 外部权重读入宿主私有缓冲（或拷贝到 `<codeCacheDir>/inference/staging/<hex16>/` 并校验后交由 ORT 编译），随即关闭容器可写 FD；QNN/NeuroPilot 编译入上下文后释放临时缓冲/暂存文件。

---

## 3. KServe v2 gRPC 协议子集、模型仓与 `/dev/shm`

### 3.1 `inference.GRPCInferenceService` 实现范围

每个 `<hex16>` listener 绑定自身 `container_ctx`：

| RPC | 阶段 | 行为与说明 |
| --- | --- | --- |
| `ServerLive` / `ServerReady` | 1 | 均返回 `true`（无 NPU 时宿主 CPU 仍可服务） |
| `ServerMetadata` | 1 | `name = "asl-inference"`、`version`、`extensions = ["model_repository", "model_configuration", "system_shared_memory"]`（不报未实装的 `classification` 或 `cuda_shared_memory`） |
| `ModelReady` | 1 | 按当前容器命名空间查询 |
| `ModelMetadata` | 1 | 返回输入/输出 `name`、`datatype`、`shape`（含 `-1`）与 `platform = "onnxruntime_onnx"` |
| `ModelConfig` | 1 | 返回 `config.pbtxt` 解析结果或从 ONNX 自动推断的 `ModelConfig` |
| `RepositoryIndex` | 1 | 列出 `<modelsDir>/<hex16>/` 下模型名、最新数字版本号与状态 |
| `RepositoryModelLoad` | 1 | 校验 `model_name`（禁任何 `/`、`\`、`..`、`\0`）→ 读入 `config.pbtxt`（可选）与 `<version>/model.onnx`（+ 同目录外部权重）到宿主私有内存 → 创建 ORT 会话（支持热重载）。`parameters` 为 `map<string, ModelRepositoryParameter>`（支持 `string_param` / `bool_param` 指定后端偏好如 `auto`/`cpu`/`qnn`/`neuropilot`/`nnapi` 与 `NEURON_FLAG_USE_FP16`） |
| `RepositoryModelUnload` | 1 | 从当前容器映射摘除（`Arc` 延迟释放至在途推理结束） |
| `ModelInfer` | 1 | 支持 **① `raw_input_contents` / `raw_output_contents`** 与 **② 共享内存参数**：精确键名 **`shared_memory_region`**（`string_param`）、**`shared_memory_byte_size`**（`int64_param`，必填）、**`shared_memory_offset`**（`int64_param`，可选默认 `0`）。当某输出走 shm 时，响应 `raw_output_contents` 不填该输出字节（若全部输出均走 shm 则 `raw_output_contents` 为空；允许输入/输出混合 raw 与 shm）。`InferTensorContents` 类型化字段（`fp32_contents`/`bytes_contents` 等）Phase 1 明确返回 `UNIMPLEMENTED`（`tritonclient` 默认二进制 raw/shm 模式不依赖它们） |
| `SystemSharedMemoryRegister` | 1 | 按 §3.3 校验 `key` 与 `(offset, byte_size)`（`byte_size > 0`）→ 经该容器的 P2P D-Bus 连接（`<hex16>/dbus.sock`）通过通用 `ShmProxy::lookup(req_id, key)` 触发 Sentry 出站同步调用 `ShmSink1.Deliver(req_id, dupFD)` 传入宿主 `memfd`（`SCM_RIGHTS`）→ 确保施加 `F_SEAL_SHRINK`（缺且被 `F_SEAL_SEAL` 阻断则返回 `FAILED_PRECONDITION`）→ 校验 `checked_add(offset, byte_size) <= fstat.st_size` 后零拷贝 `mmap`（`Arc` 保活） |
| `SystemSharedMemoryUnregister` | 1 | 从注册表摘除（`name` 为空清空该容器全部项；`Arc` 保护在途推理） |
| `SystemSharedMemoryStatus` | 1 | 列出当前容器已注册区域 |
| `ModelStreamInfer` | 1.5 | 面向流式/LLM 输出按需补齐 |
| `CudaSharedMemory*`、`ModelStatistics`、`TraceSetting`、`LogSettings` | 不支持 | 返回 gRPC `UNIMPLEMENTED` |

### 3.2 模型仓库约定

宿主目录 `<dataDir>/run/inference/models/<hex16>/`（父目录 `0o700`，叶子目录 `Chmod 0o777` 以兼容容器内非 root UID），容器挂载点 `/mnt/inference/models`（`bind,rw`）。布局对齐标准 Triton：
```text
/mnt/inference/models/
└── mobilenetv2/
    ├── config.pbtxt          # 可选；由 prost-reflect 按 descriptor set 解析 textproto
    └── 1/
        ├── model.onnx
        └── model.onnx_data   # 可选外部权重（随模型一同读入私有内存，防 SIGBUS）
```
- 缺省 `config.pbtxt` 时自动从 ORT 会话输入/输出 `TypeInfo` 推断 `ModelConfig`（等价 Triton `--strict-model-config=false`）；未指定版本时取最大数字子目录。

### 3.3 `/dev/shm` 策略与强制安全校验

**Phase 1 终版方案：原生 `tmpfs` `/dev/shm` + `tmpfs.PrepareHostMemFD`（含 1 处小修）+ 通用 `dev.asl.Shm1` / `ShmSink1`**
- **保持容器原生 `tmpfs` `/dev/shm` 不动**：天然返回 `TMPFS_MAGIC (0x01021994)`、纯内存零闪存回写、零干扰同容器 Chrome/Python `multiprocessing` 与 `shm_unlink`；无需修改 `decorfs`、`boot/resources.go` 或 `core.erofs`。
- **`3rdparty/gvisor` 必做小修（英文提交，遵循 `3rdparty/AGENTS.md`）**：
  - `3rdparty/gvisor/pkg/sentry/fsimpl/tmpfs/regular_file.go:142-147` 给所有普通 `tmpfs` 文件默认置哨兵 `seals: linux.F_SEAL_SEAL`（仅 `NewMemfd(..., allowSeals=true)` 清零），`prepareHostMemFD`（L1284-1293）会原样透传，导致宿主收到的每个 `/dev/shm` `memfd` 都带 `F_SEAL_SEAL` 而缺 `F_SEAL_SHRINK`（100% 注册失败）。修复：在 `prepareHostMemFD` 中对普通 `tmpfs` 文件（非 `memfd_create`）不把默认的 `F_SEAL_SEAL` 透传到宿主 `memfd`（gVisor 侧 `rf.seals` 保持不变）。
  - `tmpfs/save_restore.go:85-92` `regularFile.beforeSave()` 在文件已晋升为 `hostMemfd` 后会直接 `panic`，`fscheckpoint.go:70-73` 返回错误：在 `boot/devices.go:250-286` 的 `validateNonCheckpointableDevices` 中登记 `dev.asl.inference`。
- **通用契约与组件（零业务耦合、零新增私有小协议、零多余常驻 socket、规避 `godbus v5.2.4` FD 缺陷）**：
  - `contracts/dbus/src/shm.rs` 独立定义通用 **`dev.asl.Shm1`**（`/dev/asl/Shm`，`Lookup(req_id: u64, key: &str) -> ()`）与 **`dev.asl.ShmSink1`**（`/dev/asl/ShmSink`，`Deliver(req_id: u64, fd: zbus::OwnedFd) -> ()`），均不带无实效的 `writable: bool`（真实读写约束由 `memfd` seal 与调用方 `mmap` 保护标志保证）。
  - **为什么不用 `Lookup(key) -> OwnedFd` 直接返回值**：`godbus/dbus/v5@v5.2.4` 的 `conn.Export` 会在 `m.Call` 返回**后**才调 `WriteMsgUnix`（`export.go:193-211`），若在 `Lookup` 内 `defer file.DecRef(ctx)` 会引发真实 UAF/`EBADF` 竞态；若改用 `dup` 后返回 `dbus.UnixFD(dupFD)`，`transport_unix.go:258-287` 发送后**永不关闭 `fds`**，每次调用永久泄漏 1 个 FD。改为出站同步调用 `ShmSink1.Deliver(req_id, dbus.UnixFD(dupFD))`：`outputHandler.sendAndIfClosed`（`conn.go:823-835`）在调用者 goroutine 同步执行 `WriteMsgUnix` 并等待对端接收完成，随后 `defer unix.Close(dupFD)` + `defer file.DecRef(ctx)`，零 UAF、零泄漏、零 fork `godbus`，且 `Lookup` 同步返回 `dev.asl.Error.*`（如 `ENOENT`/`ELOOP`/`EISDIR`）。
  - `runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev/shm_exporter.go` 实现无状态的 `hostdev.ShmExporter`（`pkg/roles/sentry/` 不能直接导入 `extensions/internal/`，由已导入 `hostdev` 的 `pkg/sentry/boot/` 接线；因 `installDevices` 在 `boot/kernel.go:373` 早于 `r` 创建（L390）与 `r.rootMount` 挂载（`r.Stage()`，`boot/container.go:161`），须晚绑定 `r.RootMountNamespace()`（`boot/subcontainer.go:198`）或在 `Runtime.Stage`/`Start` 发起拨号，并在 `kernelDeviceSet.close`（`boot/devices.go:168-185`）关闭 `*dbus.Conn`）。
  - `InferenceRole`（第一个消费者，复用 `//framework/dbus` 的 `P2pDbusServer`、`AuthMode::External`、`zbus 6.7.0`）按容器监听 `<dataDir>/run/inference/<hex16>/dbus.sock`（`0o600`，位于 `<hex16>/s/` 外，对容器不可见），暴露 `dev.asl.Inference1`（`Attach()`）与 `dev.asl.ShmSink1`（`Deliver`）。`zbus` 连接须确保 `Lookup` 请求与 `ShmSink1.Deliver` 回调并发派发不互相阻塞。
  - 仅当容器启用 `dev.asl.inference=true` 时，Sentry 调用 [hostdev.DialP2pDbus](../../runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev/p2p_dbus.go) 拨号 `<hex16>/dbus.sock`（`conn.handler` 默认支持 `Export`，未调 `Hello()` 接受任意 `FieldDestination`；`zbus 6.7.0` `SocketReader` 亦支持 `.p2p()` 服务端收反向响应），先调 `shmExporter.ExportOn(conn)` 再调 `dev.asl.Inference1.Attach()`；未启用此类扩展的容器 0 额外 socket / goroutine。
  - Sentry 使用 `r.RootCreds`（含 `CAP_DAC_OVERRIDE`）在容器挂载命名空间以 `O_RDWR | O_NOFOLLOW` 打开 `/dev/shm/<key>`（确认普通文件；`/dev` 底层本身是 `tmpfs`），复用 `tmpfs.PrepareHostMemFD(file)`（`3rdparty/gvisor/pkg/sentry/fsimpl/tmpfs/regular_file.go:1221-1308`）与 `tmpfs.HostMemFD(file)`（参考 `scm_sender.go:104,155`）。
- **免疫 `SIGBUS` 与真零拷贝 `mmap`**：`InferenceRole` 收到 `memfd` 后检查 `F_GET_SEALS`，若未置 `F_SEAL_SHRINK` 则调用 `F_ADD_SEALS(F_SEAL_SHRINK)`（若客体或异常路径已先置 `F_SEAL_SEAL` 且不含 `F_SEAL_SHRINK`，则以 `FAILED_PRECONDITION` 拒绝注册）；随后按需求建立 `mmap(MAP_SHARED)`（普通 `/dev/shm` 文件不会自动带 `F_SEAL_WRITE`，`regular_file.go:1285-1287` 仅对 `memfd_create` 生效）。此后客体若恶意执行 `ftruncate(0)` 只会收到 `EPERM`，绝不会对宿主触发 `SIGBUS`。
- **首次导出拷贝语义**：`prepareHostMemFD` 在该 `tmpfs` 文件**首次**导出时执行 `InvalidateAll`（含 `translateGen` 重试）并将共享映射切换至同一宿主 `memfd`；若客体在注册前已写入数据（含 `MAP_SHARED` 写），首次导出会拷贝一次已有页，此后双方读写均为真零拷贝。若客体按 `shm_open` → `ftruncate` → `register` → 写入 顺序使用，则首次导出也为 **0 字节拷贝**。

**强制安全校验**：
- **`model_name`**（严格单段目录名）：拒绝空串、任何 `/`、`\`、`..`、`.`、`\0`。
- **`key`**（兼容 POSIX `shm_open` 与原版 `tritonclient` 示例，如 `"/input_simple"`）：**允许并剥离至多一个前导 `/`**，再校验剩余部分非空、非 `.`/`..`、且不含 `/`、`\`、`\0`；Sentry 端再次校验单段名并带 `O_NOFOLLOW` + 普通文件检查。
- 模型仓路径逐级目录打开一律用 `openat` + `O_DIRECTORY | O_NOFOLLOW`，目标文件带 `O_NOFOLLOW`；校验 `canonicalize` 后仍严格在 `<modelsDir>/<hex16>/` 内。
- 偏移与尺寸：拒绝 `byte_size == 0`（`mmap(len=0)` 报 `EINVAL`）；`checked_add(offset, byte_size)` 且 `<= fstat.st_size`；`ModelInfer` 校验输入输出不越界、同 shm 区域输入输出不重叠、dtype × shape（拒绝负维与乘积溢出）等于 `shared_memory_byte_size` / `raw_input_contents.len()`。

### 3.4 客体使用示例（原版 `tritonclient`）

```python
import numpy as np
import tritonclient.grpc as grpcclient
import tritonclient.utils.shared_memory as shm

client = grpcclient.InferenceServerClient(url="unix:///mnt/asl/run/inference/grpc.sock")
assert client.is_server_live() and client.is_server_ready()
client.load_model("mobilenetv2")

# A. 标准 gRPC 直传
inp = grpcclient.InferInput("input", [1, 3, 224, 224], "FP32")
inp.set_data_from_numpy(np.zeros((1, 3, 224, 224), dtype=np.float32))
out = client.infer("mobilenetv2", inputs=[inp]).as_numpy("output")

# B. 系统共享内存（POSIX shm_open 便携键带前导 '/'；Step 5 核对外部 tritonclient 函数签名）
# shm_in = shm.create_shared_memory_region("in_region", "/mb_in", nbytes)
# client.register_system_shared_memory("in_region", "/mb_in", nbytes)
# inp.set_shared_memory("in_region", nbytes)
```

---

## 4. 引擎、分包打包与依赖

### 4.1 引擎与 `app/` 精确修改点

| 文件 | 改动 |
| --- | --- |
| `runtime/core/go/mountspec/paths.go` | 新增 `InferenceRunMount = RunMountPath + "/inference"`、`InferenceModelsMount = "/mnt/inference/models"`（无需改 `paths_test.go` 的 `TestImageNames`） |
| `runtime/core/kotlin/.../{ContainerDriver,ContainerDriverRegistry,SentryRole}.kt` + `EmployeeHost`/`EmployeeTree`/`EngineContainerHost` | `DEFAULT_FEATURE_ANNOTATIONS` 登记 `FeatureAnnotation("dev.asl.inference", "inference", booleanFlag = true)`；`ContainerDriver`（`interface`）增 `suspend fun onSingletonReady(endpoint: IBinder, containerId: String) = Unit`；`SentryRole.executeDriverPlans` 在 `boot()` 前调用；同步更新 `SentryRole.prepareSubcontainer`（L198）与 `ContainerDriverRegistryTest.kt`（L49,77,82,93,103,139）的 `planAll` 调用；补 `peekSingleton(key): IBinder?` |
| `runtime/engine/go/runtime.go` | 新增 `inferenceAnnotation = "dev.asl.inference"`、`inferenceSocketAnnotation = "dev.asl.inference.socket"` 与 `configureInference`（照 `configureDisplay`/`configureTpm` 调 `containerSocketDir`）：拒绝 `isSubcontainer == true`（`errdefs.ErrNotImplemented`）；父目录 `<dataDir>/run/inference/{,models}` 统一 `0o700`；创建并显式 `os.Chmod`：`<hex16>/s`（`0o755`）、`models/<hex16>`（`0o777`）。挂载 `/mnt/asl/run/inference`（`bind,ro`）与 `/mnt/inference/models`（`bind,rw`），**不触碰容器原有 `/dev/shm` `tmpfs`**，并向 Sentry 透传 `<hex16>/dbus.sock`；`taskRuntime.Delete`（L596-599）删 `<hex16>` socket 目录但保留 `models/<hex16>` |
| `contracts/dbus/src/{shm,inference}.rs` + `lib.rs` | `shm.rs` 独立定义通用 `dev.asl.Shm1`（`Lookup(req_id, key) -> ()`）与 `dev.asl.ShmSink1`（`Deliver(req_id, zbus::OwnedFd) -> ()`）；`inference.rs` 定义 `dev.asl.Inference1`（`Attach()`，经 `dbus-codegen-go` 生成 Go 客户端）；更新 `introspect_all_contracts_emit_valid_node_xml`（`lib.rs:86-112`） |
| `3rdparty/gvisor/pkg/sentry/fsimpl/tmpfs/regular_file.go` | `prepareHostMemFD`（L1284-1293）对非 `memfd_create` 的普通 `tmpfs` 文件不透传默认哨兵 `F_SEAL_SEAL`（L142-147），保留 gVisor 侧 `rf.seals` 不变（英文提交，遵循 `3rdparty/AGENTS.md`） |
| `runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev/{shm_exporter.go,BUILD.bazel}` + `pkg/sentry/boot/{kernel,devices,container}.go` + `boot/BUILD.bazel` | `hostdev/BUILD.bazel` 加 `@dev_gvisor_gvisor//pkg/sentry/fsimpl/tmpfs`（无环）；`boot/kernel.go:197-271` 增 `inferenceSocket`；`boot/BUILD.bazel` 的 `_BOOT_PLATFORM_DEPS` 加 `@com_github_godbus_dbus_v5//:dbus` 并加 `inference` 的 `dbus_go_bindings`；`boot/devices.go:250-286` `validateNonCheckpointableDevices` 拒绝 `dev.asl.inference` 的 checkpoint/restore；在 `r.Stage()` 后拿到 `r.RootMountNamespace()` 再拨号 `<hex16>/dbus.sock`（含重连），先 `ExportOn(conn)` 再调 `Attach()`，`kernelDeviceSet.close`（L168-185）关闭 `*dbus.Conn` |
| `app/packaging.bzl` | `FEATURE_SPLITS` 新增 `inference`（`include_in_monolithic = True`）、`inference_qnn` 与 `inference_neuropilot`（均 `include_in_monolithic = False`）。`_build_split_aggregates()` 仅当 `split.get("include_in_monolithic", True)` 时合入 `all_*` 聚合字典，但**始终保留**在 `forbidden_base_entries` 与 `aab_feature_required_entries` |
| `app/base/BUILD.bazel` | 将 `//runtime/inference/kotlin/api:backend_api` 加入 **`_APP_BASE_CODE_DEPS`**（确保 `pack_feature_split` 去重基准 `//app/base:app_base_lib` 包含它，避免分包类冲突）；更新 L204 注释中的 feature module 数量 |
| `app/BUILD.bazel` | `_FEATURE_PACK_DEPS` 仅加入 `//runtime/inference/kotlin/core`（**排除** `qnn`/`neuropilot`；且**无需**加入 `_FEATURE_RUNTIME_DEPS`，因为推理无 `service_fgs_types`）；`_RELEASE_R8_FEATURE_DEPS` 与分包/AAB 列表保留全部 3 个新 split；按 `audio_permissions_manifest` 模式新增 `exports_manifest = 1` 的 `qnn_native_libs_manifest` 与 `neuropilot_native_libs_manifest` 并加入 `_APP_BASE_PACK_DEPS`；更新 L237 的 split/AAB 数量注释 |
| `app/base/src/main/res/values{,-zh}/strings.xml` | 新增 `feature_inference{,_qnn,_neuropilot}_title` |

### 4.2 分包内容与体积

| 分包 | APK 内路径 | 来源与实测状态 | 阶段 |
| --- | --- | --- | --- |
| `split_inference` | `lib/arm64-v8a/libasl.inference.so` | `//runtime/inference/rust`（含 `tonic` KServe v2 Server），仅共享 `libc++_shared.so`（不链 `libmimalloc.so`） | 1 |
| `split_inference` | `lib/arm64-v8a/libonnxruntime.so` | `com.microsoft.onnxruntime:onnxruntime-android:1.32.0`（AAR 59.3 MB；Step 1 核实 `DT_NEEDED` 与 API 29 闭包，不再需要拉取 C 头文件） | 1 |
| `split_inference` | `assets/licenses/inference/*` | ORT `LICENSE`（MIT）+ `triton-inference-server/common` `LICENSE`（BSD-3-Clause） | 1 |
| `split_inference_qnn` | `libonnxruntime_providers_qnn.so` | `com.qualcomm.qti:onnxruntime-android-qnn:2.9.0`（AAR 1.86 MB；解压 **4.92 MB**，`PT_LOAD 0x4000`，MIT） | 2a |
| `split_inference_qnn` | `libQnnHtp.so`、`libQnnHtpPrepare.so`、`libQnnSystem.so`、`libQnnHtpV{68,69,73,75,79,81,85}Stub.so` | `com.qualcomm.qti:qnn-runtime:2.53.0`（AAR 84.4 MB；排除 `Dsp`/`Gpu` 后 **101.92 MiB**，全 `PT_LOAD 0x4000`；仅 `Stub` 依赖 `libcdsprpc.so`） | 2a |
| `split_inference_qnn` | `assets/inference/qnn/skel.tar.zst` | 7 个 ELF32 Skel（原始 **127.72 MiB**）经 `@zstd//:zstd_cli -19 --long=25`（32 MiB 窗口）固实打包，实测 **16.90 MiB**（对比独立 8 MiB Seekable 帧 26.38 MiB 省 9.40 MiB），`ZIP_STORED` | 2a |
| `split_inference_qnn` | `assets/licenses/inference/qnn/{LICENSE.pdf,NOTICE.txt}` | 从 `qnn-runtime:2.53.0` AAR 提取（AI Stack License） | 2a |
| `split_inference_neuropilot` | `libonnxruntime_providers_neuropilot.so` + `libneuron_op_capability.so` | `onnxruntime-ep-neuropilot` v0.4.0 预编译包（**2.43 + 1.73 = 4.16 MB**，全 `PT_LOAD 0x4000`，无需 `libneuronusdk_adapter` 桩） | 2b |
| `split_inference_neuropilot` | `assets/licenses/inference/neuropilot/MIT-LICENSE.txt` | 从 tag `v0.4.0` 抽取 | 2b |

- `required_entries`：
  - `inference`：`assets/asl-services/inference/com.github.asl.process.RoleFactory`、`assets/asl-services/inference/com.github.asl.sys.core.ContainerDriver`
  - `inference_qnn`：`assets/asl-services/inference_qnn/com.github.asl.sys.inference.backend.InferenceBackendProvider`
  - `inference_neuropilot`：`assets/asl-services/inference_neuropilot/com.github.asl.sys.inference.backend.InferenceBackendProvider`

### 4.3 依赖接入

| 依赖 | 方式 |
| --- | --- |
| `triton-inference-server/common` | `bazel/overlays/remote_deps.MODULE.bazel` 用 `remote_deps.archive` 固定 release tag/commit，只取 `protobuf/{grpc_service,model_config}.proto` 与 `LICENSE` |
| Android ORT / QNN AAR | `remote_deps.file` 固定 Maven Central URL + **新增通用 AAR JNI 抽取规则**（抽取 `jni/arm64-v8a/*.so`、许可证与可选 `headers/`；不适用仅提 Prefab 静态库的 `aar_prefab.bzl`） |
| `onnxruntime-ep-neuropilot` v0.4.0 | `remote_deps.archive` 固定预编译 tar.gz + `remote_deps.file` 固定 tag `v0.4.0` 的 MIT `LICENSE` |
| Rust ORT、gRPC 与 textproto | 登记根 `Cargo.toml`、`bazel/toolchains/rust/rust.MODULE.bazel` 与 `bazel/lint/BUILD.bazel`（`_RUST_2024_TARGETS`）：`ort = "2.0.0-rc.15"`（`default-features = false`、`load-dynamic`/`api-31`/`nnapi`/`xnnpack`，离线零下载；直接加载 `1.32.0`）、`tonic 0.14`、`tonic-prost-build 0.14`、`hyper`、`prost-reflect`（匹配现有 `prost = 0.14.6` / `tokio = 1.54.2`），走 `//bazel/rules:protoc` |
| 测试模型与 `tritonclient[grpc]` | MobileNetV2 FP32/INT8 经 `remote_deps.file` 只给 `//tests/device` 用；**`tritonclient[grpc]` 经 Bazel 声明式拉入客体测试镜像/资产，禁止写入根 `uv.lock`**（`dep_policy.py:41-47` 禁用 `grpcio`/`grpcio-tools`） |

---

## 5. 实施步骤、验收与测量口径

### 5.1 Phase 1：基础包 `split_inference` + KServe v2 gRPC + `/dev/shm`（已落地）

> Phase 1（步骤 1–6）已实施、通过真机验证并合入 `main`（正式文档见 `docs/subsystems/inference/overview.md`）；后续待实施范围为 Phase 1.5 与 Phase 2a/2b。

每步一个提交，结束时 `bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release` 通过。

| 步骤 | 内容 | 本步验证 |
| --- | --- | --- |
| 1 | 固定 `triton-inference-server/common`、`onnxruntime-android:1.32.0`（核实 `DT_NEEDED` 与 API 29 闭包，无需拉取 C 头文件）与测试模型；新增通用 AAR JNI 抽取规则 | `android_elf_audit`、`no_duplicate_deps` 通过 |
| 2 | 新增 `contracts/dbus/src/{shm,inference}.rs`（登记 `lib.rs` 并更新 `introspect_all_contracts_emit_valid_node_xml`）并扩充 `tools/rust-build-support`（或专用 `build.rs`）支持 `tonic-prost-build` + descriptor set；`runtime/inference/rust` 基于 `ort 2.0.0-rc.15`（`load-dynamic`，`init_from` + `register_ep_library` + `ep::NNAPI` + `TensorRefMut::from_raw`，核实 30 s 空闲释放 `Environment`/`Session` 的重建语义）实现 KServe v2 gRPC、P2P D-Bus 服务端（`//framework/dbus` `AuthMode::External`，`dbus.sock` + `Attach` + `ShmSink1::deliver`）、`repo.rs`（`config.pbtxt` + 自动推断 + 私有拷贝防 `SIGBUS`）、`shm.rs`（`key` 剥离单个前导 `/` + `ShmProxy::lookup` 触发 `Deliver` 收 `memfd` + `F_SEAL_SHRINK` + 零拷贝 `mmap` + `Arc` 保活）、NNAPI + CPU/XNNPACK | 宿主单测通过（用短路径临时目录避开 macOS 104 B `sun_path` 上限；覆盖 `zbus` ↔ 模拟 `godbus` 双向 `Attach`/`Lookup`/`Deliver`、并发派发不死锁、热重载并发、`/key`、`byte_size == 0`、越界/符号链接逃逸、`F_SEAL_SHRINK` 阻断 `ftruncate(0)` 返回 `EPERM`） |
| 3 | `ContainerDriver.onSingletonReady` + `SentryRole` 同步绑定 + `planAll` 全部调用方/测试 + `peekSingleton` + `runtime/inference/kotlin/{api,core}` + `DEFAULT_FEATURE_ANNOTATIONS` + `app/packaging.bzl`（`include_in_monolithic`）+ `app/base/BUILD.bazel` + `app/BUILD.bazel` + `strings.xml` | 单体包与 `split_inference` APK/AAB 审计通过 |
| 4 | `3rdparty/gvisor` `tmpfs/regular_file.go` 修复默认 `F_SEAL_SEAL` 透传（独立英文提交）+ `mountspec/paths.go` + `runtime/engine/go/runtime.go`（`inferenceSocketAnnotation`、拒绝子容器、2 个目录、`taskRuntime.Delete` 保留 `models/<hex16>`）+ `hostdev/shm_exporter.go` + `boot/{kernel,devices,container}.go`（晚绑定 `RootMountNamespace`、禁 checkpoint/restore、重连循环与 `close` 清理） | Go 单测通过（覆盖普通 `/dev/shm` 文件晋升后无 `F_SEAL_SEAL`、可施加 `F_SEAL_SHRINK`、`O_NOFOLLOW`、单段校验、`dev.asl.Error.*` 映射、500 次 `Lookup`/`Deliver` FD 净增长为 0、无 UAF 竞态） |
| 5 | `//tests/device` 新增 `inference` 子命令：客体测试资产内置声明式拉取的原版 `tritonclient[grpc]`，跑 `raw_input_contents` 与 `/dev/shm`（含 `"/mb_in"` 便携键，覆盖“先注册后写”与“先写后注册”两种顺序）两条路径，测双容器隔离、逃逸防护与 `ftruncate(0)` | 模拟器跑通 |
| 6 | 正式文档：`docs/subsystems/inference/overview.md`（顶部 `对应代码：`）、`docs/guide/running.md` 加 `dev.asl.inference` 与 §3.4 用法、`runtime/inference/AGENTS.md`（配 `CLAUDE.md` 软链）登记根 `AGENTS.md` | `//bazel/lint:repo_layout_test` 通过 |

Phase 1 验收：
- 未装 `split_inference` 时请求 `dev.asl.inference=true` 抛出 `FeatureNotInstalledException`；所有容器均保持原生 `tmpfs` `/dev/shm` 不变（未带标签容器不拨号 `dbus.sock`）；`--network container:<id>` 子容器被 `errdefs.ErrNotImplemented` 拒绝。
- **模拟器（`split_inference`）**：原版 `tritonclient.grpc` 经 `unix:///mnt/asl/run/inference/grpc.sock` 在 `BACKEND_CPU`（XNNPACK）上跑通 `raw` 与 `/dev/shm`（含前导 `/` 键），MobileNetV2 FP32/INT8 精度误差 ≤ 1e-5。
- **隔离与抗崩溃**：双容器 A/B 并发使用**同名模型与同名 shm key** 互不串扰或覆盖；`../` 与符号链接逃逸被 `INVALID_ARGUMENT` 拒绝；容器在注册 shm 后执行 `ftruncate(0)` 返回 `EPERM`、在加载模型后执行 `ftruncate(0)` 不影响宿主，**均绝不触发 `SIGBUS` 打崩单例 `InferenceRole`**。
- **麒麟 980 真机（Release 分包 APK）**：命中 `BACKEND_NNAPI`，FP32 最大绝对误差 ≤ 1e-3、INT8 top-1 一致；连续 500 轮“加载 → 推理 10 次 → 卸载”FD 净增长为 0、PSS 回到基线 ±5%；空闲 30 s 释放 `OrtEnv` 且 listener 存活；`docker stop && docker start` 保留模型仓；`docker rm` 后 `<hex16>`（含 `s/grpc.sock` 与 `dbus.sock`）和 `models/<hex16>` 清理干净。
- 实测验证同容器 Python `multiprocessing` / `shm_unlink` 在原生 `tmpfs` `/dev/shm` 下正常工作。

### 5.2 Phase 1.5（按实测触发）

- **HTTP/REST v2（`http.sock`）**：如需 `curl` / `tritonclient.http` 直连，复用同一 handler 挂 HTTP v2 端点。
- **`ModelStreamInfer`**：面向 LLM / 流式语音。

### 5.3 Phase 2a / 2b：独立厂商分包

- **Phase 2a（`split_inference_qnn`，已落地；HTP 硬件推理待骁龙 8 Gen 1+ 真机补测）**：已完成 `//bindings/zstd` 标准流式解压（`StreamDecompressor`/`StreamReader`，支持 `ZSTD_d_windowLogMax = 25`）、`framework/foundation` 通用 `ZstdTarExtractor`（基于共享 `fd_slice` + `tar` + `tempfile`）与 `DeviceSocInfo`、`//bazel/rules:{vendor_stub,zstd_tar}.bzl`、`runtime/inference/kotlin/api` `VendorBackendSupport`（`AtomicFile` `.ready` + Split-safe 预加载）、`runtime/inference/rust/src/ep_cache.rs`（插件 EP `ep_name` 注册、选项前缀、单 NPU 选择、一次性 `Relu` 硬件探针防静默 CPU 回退与 `xxh3` EPContext 缓存）、`bindings/qnn/`（`2.9.0` + `2.53.0` 11 个 `.so` + 18 符号 `libcdsprpc.so` 审计桩 + 16.90 MiB `skel.tar.zst`）、`runtime/inference/kotlin/qnn/`（对齐高通官方，无硬编码 SoC 猜测，一次性原子解压全部 7 个 Skel 并由 `libQnnHtp.so` 经 FastRPC 自动匹配）及 `split_inference_qnn` 打包（`include_in_monolithic = False` + 单体包禁止条目门禁）。已在 SM4375（骁龙 4 Gen 1，`holi` Hexagon v66 cDSP，无 HTP v68+ 硬件）上实测通过联合安装、SPI 发现、7 Skel 原子解包、EP 注册（`devices=["NPU:Qualcomm"]`）及探针检出 `QNN_BACKEND_ERROR_CANNOT_INITIALIZE` 后回退 `BACKEND_NNAPI` / `BACKEND_CPU` 全套 E2E；真机 `BACKEND_QNN` HTP 加速与 EPContext 命中耗时待在骁龙 8 Gen 1 及以上（HTP v68+）设备补测。
- **Phase 2b（`split_inference_neuropilot`，已落地；硬件加速待天玑真机补测）**：已按官方 `onnxruntime-ep-neuropilot` v0.4.0 预编译双 `.so` 落地 `bindings/neuropilot/`（16 KB / API 29 ELF 与导出符号审计 + MIT `LICENSE`）、`runtime/inference/kotlin/neuropilot/`（`NeuroPilotBackendProvider`：`tryLoadSystemLibrary("neuronusdk_adapter.mtk")`、预加载 `libneuron_op_capability.so`、仅在 `TMPDIR` 缺失或为空时补设 `context.cacheDir`、`options = emptyMap()` 对齐官方 demo 并复用标准 ORT EPContext 缓存）、`neuropilot_native_libs_manifest`、`app/packaging.bzl`（`include_in_monolithic = False`）及 `tests/device` 分包安装接线，同时将 `runtime/inference/rust/src/ep_cache.rs` 探针升级为 4 节点量化 QDQ `UINT8` `MatMul`（含常量权重，同时覆盖高通 HTP v68–v85 及 NeuroPilot 默认选项与 `compute_light_min_nodes = 16` 门槛）。已在 SM4375 真机验证三包（`inference` + `inference_qnn` + `inference_neuropilot`）联合安装、SPI 发现与缺失 `libneuronusdk_adapter.mtk.so` 时平稳跳过；天玑真机 `BACKEND_NEUROPILOT` 实测待有设备后补测。

### 5.4 真机测量口径

遵守 `docs/testing/performance.md` 与 `docs/testing/validation.md`：只用真机 Release 分包 APK；按后端分别建档；至少 3 轮交替取中位数；冷编译（含 EPContext 权重 SHA-256）单列；先报绝对耗时再报倍数；原始样本放 `tests/build/reports/inference-<ts>/`。

| 维度 | 口径 |
| --- | --- |
| 端到端分段 | 客户端组包/写 shm；gRPC 往返；`memfd` 导出（区分先注册后写 vs 先写后注册）、零拷贝 `mmap` 与 `OrtApi::Run`；输出写回；标明未归因部分 |
| 路径对照 | A `raw_input_contents` gRPC 直传；B `/dev/shm`；C 原生 Android 进程直调同配置 ORT |
| 内存与分包体积 | `memfd` 驻留内存、小/中/大模型冷启峰值与稳态 PSS；各分包实际 APK 体积 |
