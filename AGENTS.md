# 仓库协作约定

本文件约束在这个仓库里工作的人与自动化代理，`CLAUDE.md` 是指向它的符号链接。架构背景见 [docs/architecture/overview.md](docs/architecture/overview.md)。

约定分两层：本文件是全仓库共同的规则；模块规则放在模块目录自己的 `AGENTS.md`（同样配 `CLAUDE.md` 链接），修改该目录时与本文件一起遵守。

| 文件 | 范围 |
|---|---|
| [framework/AGENTS.md](framework/AGENTS.md) | 跨语言基础框架：`framework/foundation/{go,kotlin,rust/{core,jni}}/`、`framework/container/{go,kotlin}/`、`framework/{binder,hilt,startup,process,gobind,grpcjsb,decorfs,netstack,dbus,media,ndk}/` |
| [bindings/AGENTS.md](bindings/AGENTS.md) | 外部第三方原生库独立共享库封装与 Prefab 桥接（`bindings/{adrenotools,bhook,bluez,game-activity,libtpms,libyuv,mimalloc,neuropilot,oboe,onnxruntime,pulseaudio,qnn,sqlite,zstd}/`） |
| [runtime/sentry/AGENTS.md](runtime/sentry/AGENTS.md) | 容器内核域：`platform/asl` 执行平台、资源、VFS 缓存与内存、Go（`runtime/sentry/go/`，`libasl.sentry.so`）与 Kotlin（`runtime/sentry/kotlin/`，`SentryService`） |
| [runtime/executor/AGENTS.md](runtime/executor/AGENTS.md) | DBT 执行端域：Rust 执行端（`runtime/executor/rust/`，Cargo crate `shim`，`libasl.executor.so`、DBT 持久缓存）与 Kotlin（`runtime/executor/kotlin/`，`ExecutorService`） |
| [runtime/engine/AGENTS.md](runtime/engine/AGENTS.md) | 可选容器引擎域（`runtime/engine/{go,kotlin}/`，`libasl.engine.so`、`EngineService`、`dockerd` + embedded `containerd` + BuildKit、扁平网桥与 `dev.asl.*` 能力装配） |
| [runtime/graphics/AGENTS.md](runtime/graphics/AGENTS.md) | 宿主图形服务（`runtime/graphics/{kotlin,rust}/server/`）、显示客户端层（`runtime/graphics/{kotlin,rust}/client/`）与客体图形栈（`guest/graphics/`） |
| [runtime/audio/AGENTS.md](runtime/audio/AGENTS.md) | 宿主音频扩展、嵌入式 PulseAudio、Oboe 输出/采集（`runtime/audio/{kotlin,rust,assets}/`）与 Guest 音频配置（`guest/audio/`） |
| [runtime/bluetooth/AGENTS.md](runtime/bluetooth/AGENTS.md) | 宿主蓝牙虚拟化扩展（`runtime/bluetooth/{kotlin,rust}/`，`libasl.bluetooth.so`、`BluetoothService`、`ScanArbiter`、Nordic BLE GATT、RFCOMM/L2CAP CoC 与 BLE Peripheral） |
| [runtime/camera/AGENTS.md](runtime/camera/AGENTS.md) | 宿主摄像头采集扩展（`runtime/camera/{kotlin,rust}/`，`CameraService`、CameraX 1.7.0、`/dev/video0..N` 与 CPU/AHB 零拷贝） |
| [runtime/codec/AGENTS.md](runtime/codec/AGENTS.md) | 宿主硬件视频编解码扩展（`runtime/codec/{kotlin,rust}/`，`CodecService`、Java `MediaCodec` 解码、Rust NDK `AMediaCodec` 编码与 `guest/codec/vaapi/`） |
| [runtime/inference/AGENTS.md](runtime/inference/AGENTS.md) | 宿主加速推理扩展（`runtime/inference/{kotlin/{api,core,neuropilot,qnn},rust}/`，`libasl.inference.so`、`InferenceService`、KServe v2 gRPC、通用 `dev.asl.Shm1` 零拷贝、`split_inference`、`split_inference_qnn`、`split_inference_neuropilot` 与客体上下文指南 `guest/inference/`） |
| [runtime/tpm/AGENTS.md](runtime/tpm/AGENTS.md) | 宿主虚拟 TPM 2.0 服务（`runtime/tpm/{kotlin,rust}/`）与 Sentry `/dev/tpm*` 桥接 |
| [guest/xta64/AGENTS.md](guest/xta64/AGENTS.md) | x86/x64 兼容层（`xta64` = X86/X64 to A64）与 Box64/Box32（`guest/xta64/`） |
| [devtools/AGENTS.md](devtools/AGENTS.md) | 宿主共享层（`devtools/python/common/`）、宿主 CLI（`devtools/python/cli/`，Cosmopolitan Python + `uv` Fat APE）、Android 侧 CLI 接入（`devtools/kotlin/`，`:supervisor` 进程 `DevToolsProvider`）与宿主测试 |
| [app/webui/AGENTS.md](app/webui/AGENTS.md) | 宿主原生管理界面（`app/webui/{go,kotlin,ts}`）：独立 `:webui` `LifecycleService`、`gobind` `libasl.webui.so`、`assets/webui/` 压缩资产与合入的 `grpcjsb` 壳逻辑 |
| [3rdparty/AGENTS.md](3rdparty/AGENTS.md) | 组织 fork 子模块：gVisor、Docker Engine 系列与图形栈 |

## 0. 按读者区分

第 1～6 节与模块文件是项目约定，所有读者都遵守；第 7 节只写给 GPT 模型。

- **Claude 模型**：未经用户明确允许，不得启动子代理（subagent）、后台代理或多代理工作流；调研、审查和实现都由当前会话串行完成。第 7 节不适用，其余按工程判断执行。
- **GPT 模型**：遵守全部条款；第 7 节优先于自身的默认工作习惯。
- 获准使用子代理时，主代理负责整合与验收；并行修改先划清文件归属，不让多个代理同时改同一处代码。

## 1. 工作方式

### 工程原则

- 以已经落地的成熟工程为参照，说明适用条件和差异；设计必须可实现、职责清楚、易于维护。Rosetta 2 等未公开的内部实现不凭猜测补齐。
- **优先复用成熟开源库与官方预编译产物（全语言通用）**：适用于 Rust、Kotlin/Java、Go、Python、TypeScript 与 C/C++ 全仓所有语言——凡存在成熟、维护良好且许可兼容的开源库（crates.io、Maven Central、Go module、PyPI、npm 等）或官方预编译产物（如满足 16 KiB 对齐与 ABI 审计的 Android Maven AAR / Prefab、官方发布包），一律优先直接复用，严禁重复造轮子手写标准格式/协议/底层基础设施（如 ZIP/Tar/ELF/JSON/YAML/Protobuf/HTTP/加密/压缩/Hook 等），也不得绕过可用的官方 Maven AAR 或预编译包私自改成 Bazel 源码编译。不得以「代码量不大」「减少依赖面」「避免改锁文件」「只需要子集功能」为由规避复用；凡涉及引入第三方原生库，或拟手写超过 30 行的格式解析、协议编解码及通用基础设施，方案与审查必须先列出候选开源库/官方产物的复用核查结论，只有给出明确硬障碍（如必须打业务补丁、缺少 16 KiB 对齐、存在 GPL 等许可证冲突、无目标平台支持）时才允许自编或手写。
- 正确性、性能与可维护性共同决定方案。接近原生是目标，但不能成为过度设计、正确性妥协或不公平对照的理由；既有优化同样接受简化、撤回与重新验证。
- 不做过度防御式编程。额外的校验、同步、状态、副本、包装和回退必须对应明确的契约或实际问题，并说明必要性与成本；能在构造或发布时解决的，不放进执行热路径。已有的冗余机制应删除，不以继续加校验代替解决设计问题。
- 诚实研究、主动尝试有依据的创造性方案，允许选择激进路线并犯可纠正的错误。
- 架构调整先出方案，经用户 review 后实施，并同步全部相关文档。
- 允许破坏性重构。部署方式是卸载重装、从空数据开始：不写数据迁移、旧接口/旧表适配或旧目录清理。已移除的 System/Sandbox、isolated、probe、内存降级等机制不得恢复。
- 不做向后兼容。所有组件同一次构建同时发布：proto 删字段直接重新编号，不写 `reserved`；改接口时直接改全部调用方，不留旧参数、旧名字、别名或“未知值按旧行为处理”的回退，未知或非法值一律报错。
- 跨语言与跨进程共享的契约只定义一处：Protobuf schema 只在 `contracts/proto/`（ASL 运行期与仪表盘契约在 `contracts/proto/asl/`，通用 `gobind` IR 在 `contracts/proto/gobind/ir.proto`，通用 WebView gRPC 帧协议在 `contracts/proto/grpcjsb/frame.proto`）；Android 跨进程 Parcel 数据契约只在 `contracts/parcel/{process,hosted,graphics}/`；跨组件 NDK Binder AIDL 契约只在 `contracts/aidl/executor/`；跨组件 P2P D-Bus 控制面契约只在 `contracts/dbus/`（Rust `zbus` 单源定义，构建期自动内省并经 `//bazel/rules:dbus_go.bzl` + `dbus-codegen-go` 生成 Go 客户端）；跨组件二进制/线协议 ABI 只在 `contracts/abi/{go/{hosted,netring},rust/{input,kms,shim}}/`；`decorfs/` 的存储布局只归 Go 的 `framework/decorfs/`；`supervisor.db` 由 Room（`framework/process/runtime/`）定义和执行 SQL；DBT 持久缓存的文件格式只归 Rust 的 shim（`runtime/executor/rust/`）。

### 目录结构与模块分类规章

全仓代码与文档采用**“12 顶层分类（Level 0）→ 业务/能力模块（Level 1）→ 编程语言（Level 2）”**的三级治理规范，并由 `//bazel/lint:repo_layout_test` 在 CI 强制门禁，完整架构与准入标准见[仓库布局与模块职责](docs/architecture/modules.md)：

- **封闭 12 顶层分类（严格无环依赖 DAG）**：除 Gradle Wrapper 目录 `gradle/` 外，仓库根仅允许 `app/`、`devtools/`、`runtime/`、`guest/`、`framework/`、`bindings/`、`contracts/`、`bazel/`、`tools/`、`tests/`、`3rdparty/`、`docs/` 共 12 个顶层目录。依赖方向单向无环：`contracts/`（底层契约，零向上依赖）← `bindings/`（外部第三方原生库封装，零 `framework/` 及以上依赖）← `framework/`（自研通用框架，零 `runtime/`/`guest/`/`devtools/`/`app/` 依赖）← `runtime/` 与 `guest/`（产品运行时与客体载荷，互不回指）← `devtools/` 与 `app/`（顶层调用方）；`tools/` 仅提供构建/代码生成/设备编排工具（不向产品层暴露运行时库）。
- **模块内二级语言目录规则**：
  - **多语言模块**（同时含 ≥ 2 种语言，如 `runtime/*`、`devtools/`、`framework/{foundation,container,gobind,grpcjsb}/`、`bindings/bluez/`、`contracts/abi/`、`tools/gobind/`、`tests/gobind/`）必须在模块下按**完整小写标准语言名**分子目录：`kotlin/`、`rust/`、`go/`、`python/`、`cpp/`、`c/`、`js/`、`ts/`（可选 `assets/` 承载纯非代码静态资源）。
  - **单语言模块**（如 `framework/{binder,hilt,startup,process,decorfs,netstack,dbus,media,ndk}/`、大部分 `bindings/*` 与 `tools/*`）直接在模块根放置该语言源码与子包，不套多余的 `<lang>/` 外壳；仅含 1–2 个薄 `cgo`/`cxx`/`bindgen`/汇编胶水文件的桥接层归属主语言目录，不单拆 `c/`/`cpp/`。
  - **语言内部自由与 Kotlin 源根铁律**：语言目录内部按该语言惯例组织（Rust crate/workspace、Go 包、Kotlin 子模块、Python `src/`）；全仓所有非 `.kts` 的 `.kt` 源码必须位于 `src/{main,test,androidTest}/kotlin/` 下，禁止 `src/*/java/**/*.kt` 或目录根直放 `.kt`。
  - **全语言单目录单模块与 Gradle 9 扁平度硬约束（全仓零例外）**：
    - `kt_android_module` 规则源头物理封死（`bazel/rules/kt_android.bzl`）：内置固定名哨兵 `_single_kt_android_module_guard`（同目录声明第 2 个在 Bazel loading phase 立即报重复目标冲突），并收口源码为默认 `glob(["src/main/kotlin/**/*.kt"])`（无自定义 `srcs` 参数）。
    - 全语言 CI AST 门禁（`//bazel/lint:repo_layout_test`）：**M1** 单 `BUILD` 内 `kt_android_*` 总数 ≤ 1（含 `testonly`）、带 `srcs` 非 `testonly` JVM/Android 模块总数 ≤ 1，且禁止对 `src/main/kotlin` 使用 `exclude`；**M2** 严禁同目录同时含 `src/main/kotlin/` 与子 Bazel 包，严禁父 `BUILD` 越界直引独立子目录源码；**M3** 对纳入 IDE 索引的包按 `BazelIdeSync.toGradlePath` 剔除 `kotlin` 段校验：每层中间父目录须真实存在、Gradle 路径全局唯一且 `kotlin/` 下子目录深度 ≤ 1；**M4** Rust 单包唯一 `crate_name`、Go 单包至多 1 个手写 `go_library` 且禁越界引子目录 `.go`、Python 单包 `py_library ≤ 1`。
- **文档与规则双向同步**：`docs/` 保持 6 层读者视角目录，禁止放置 `BUILD.bazel` / `.bzl` 或被任何构建目标引用（构建期引用的设计源文件归 `app/artwork/`，其余品牌与文档展示图归 `docs/assets/`）；全部 `docs/subsystems/**/*.md` 顶部须维护受门禁校验的 `对应代码：` 声明；`3rdparty/*/` 之外的每个 `AGENTS.md` 必须配同目录 `CLAUDE.md -> AGENTS.md` 符号链接，并与本文件顶部的模块规则索引表一一对应。

### 构建与依赖

- 采用 **全仓库单一 Bazel 构建**（Bzlmod，`MODULE.bazel` + BuildBuddy RBE）：仓库根的 Bazel 统一构建全部语言、跨平台原生/客体产物与 Android APK/AAB（Go、Rust、C/C++、Cosmopolitan Python Fat APE、宿主原生 WebUI（`libasl.webui.so` + SvelteKit 压缩资产）、guest 图形栈/xta64/glibc、Kotlin/KSP2/Room/Hilt/Qodana/Android Lint/ktlint/D8/R8/Baseline Profile 与 APK/AAB 打包与产物审计）。所有源码与公开测试语料拉取、交叉编译与 rootfs 制备均由 Bazel 声明式完成（Bzlmod 惰性拉取，兼容 RBE）；禁止在 `tests/device` 中手写下载、拼编译器参数或调用 `make`/`cmake`/`ar`/`docker` 编译；`tests/device` 只负责触发 Bazel 取产物与设备编排（经 `bazel run --config=local //tests/device -- ...` 或 `--config=rbe_run` 运行）。仓库根仅保留极薄的 Gradle IDE 桥接壳（`settings.gradle.kts` + `tools/gradle-bridge/`，零子模块 `build.gradle.kts`）：直接用 Android Studio 打开仓库根即可自动发现或按 `.bazelversion` 自包含下载并 SHA-256 校验 Bazel、同步全部模块索引，且点击 Run/Debug（`:app:base:assemble{Debug,Release,DebugAndroidTest}` 与 `:app:base:bundle{Debug,Release}`）100% 委托 Bazel 出包并直交 AS 安装调试。构建系统能做的事不另写 sh/py 脚本。
- **RBE 不可用时禁止私自退回本地编译**：构建与测试默认走 BuildBuddy RBE；若 RBE 不可用或连接失败，必须立刻停止并报告错误、征询用户意见，**严禁**未经用户明确允许私自改传 `--config=local` 跑本地编译或全量测试（仅 `bazel run --config=local //bazel/lint:format` 等明确要求本机写工作区的本地工具命令除外）。
- **外部依赖单一来源铁律**：同一类工具链或第三方原生库在整个依赖图中只允许一份来源，禁止出现重复的 LLVM/Clang、宿主 CPython（`rules_python` `python.toolchain(...)` 全仓只允许声明唯一一个版本；产品分发底座 `cosmo-python` 专供 `devtools` Fat APE，与宿主脚本/测试 CPython 属不同职责）、CMake、Ninja、Make、Vulkan-Headers、bindgen、protoc（含 `protoc-bin-vendored`）、Meson、pkgconf 或跨 Maven 仓版本漂移（如 `android_versions.bzl` 统一锁定的 Kotlin/KSP/Hilt/AGP/gRPC/JNA `5.19.1`/ktlint/Qodana），由 `//bazel/lint:no_duplicate_deps` 强制门禁。
- **原生动态库去重与上游对齐**：禁止将同一第三方原生库重复静态编译进 APK 内的多个 `.so`；凡被 ≥ 2 个 `.so` 共用或上游原生形态为独立共享库（`.so`）的第三方依赖，一律拆分为独立共享库并纳入常规 ELF 审计。
- 第三方依赖分三层管理：优先直接消费官方预编译产物与包仓（Maven Central / Google Maven AAR 与 Prefab、crates.io、Go module、根 `uv.lock` wheel、`aspect_rules_js`/`aspect_rules_esbuild`/`aspect_rules_ts` 与根 `pnpm-lock.yaml`、`rules_python` 宿主 CPython、`cosmo-python` 分发底座、`ruff`、Debian sysroot、`tini`、NDK/SDK 等，由 Bzlmod 扩展、`bazel/toolchains/android_versions.bzl` 与各锁文件集中固定版本）；仅当上游无可用官方 Android Maven AAR/预编译产物，或必须携带本地补丁/裁剪（如规避 GPL 或静态 TLS）时，未经过 fork 的 C/C++ 库才经 `MODULE.bazel` 固定版本与 `MODULE.bazel.lock` 摘要的归档搭配 `bazel/overlays/` 构建定义由 Bazel 直接编译（不使用 vcpkg 或 Corrosion）；打过补丁的组织 fork（`rosetta` 分支）留在 `3rdparty/` 子模块，构建期绝不按任意 URL 下载或修改子模块。清单与规则见[构建](docs/development/building.md)与[第三方依赖](docs/development/third-party.md)。
- 生成物全部写在 Bazel 输出树（或被忽略的 `.ide/` 与仓库根 `build/outputs/`），不随源码提交、不在源码目录落盘（含全部 Go/Rust/Python/Kotlin/Proto/KSP/Hilt 生成物及 Gradle IDE 输出）。构建只读子模块，不在子模块里安装依赖、生成文件或打补丁；`MODULE.bazel.lock` 禁止含本机绝对路径（如 `/Users/`）。
- 全新 clone 的首次构建与紧接着的第二次构建都必须成功，第二次不重做没有变化的工作，两次之后工作树（含子模块）保持干净。

### 仓库卫生

- 新增文件先确认真实职责与固定位置。源码、构建中间产物、实验与日志分别归位；实验和日志放在被忽略的 `tests/build/reports/` 等目录。
- 报告与交接目录（`tests/build/reports/`、`.tools/handoffs/`）只保存文本证据、产物指纹（SHA-256、源码提交、构建命令）和压缩后的原始发射物；不复制构建中间目录、AVD 或系统镜像、APK、测试可执行文件。实验期间为复用而冻结的二进制在结论写定后删除，结论以 SHA 绑定。
- 临时 worktree、模拟器副本与 `/tmp` 下的实验目录在实验结束时删除；构建输出一律留在 Bazel 输出树内，不为每轮实验新建独立输出根。

### 框架与应用的职责边界

- 项目首先是通用执行框架，App 是建立在框架之上的调用方。设计必须有清楚的职责、抽象、生命周期与错误语义。
- 依赖方向只能由 App 指向框架。`framework/` 与 `runtime/` 运行时库不得依赖 App 模块的业务类、资源或默认业务配置，也不得通过目录约定、资源名或程序名间接耦合 App；全部 `runtime/<domain>/` 模块之间双向零依赖，共享的容器驱动与控制面契约统一收口在 `framework/container/`。业务输入由调用方通过通用契约显式提供；既定 Supervisor 组件和 runsc 接入契约不因这项检查扩大重构。
- `framework/` 与 `runtime/{sentry,executor}/` 负责进程、角色、IPC、文件系统与执行机制；App 负责界面、默认选择和业务流程。示例镜像、测试软件及其制备属于调用方或测试工具，不放进 Sentry/decorfs 的启动、挂载或文件操作流程。
- 普通软件必须走已有的 rootfs、文件操作、execve/ELF 装载路径。不得为某个 App 功能或具体测试程序新增专用 Go/Rust 绑定、RPC、路径识别或自动安装入口。
- 设计 API 时先核对能否复用标准机制。确需新增时，明确它服务的通用机制、调用方提供的信息、参数/结果类型、FD/内存所有权、失败及取消语义；调用方更换应用、目录或普通程序时不应要求修改框架。
- 框架化不等于增加无职责的接口、包装层、注册表或配置镜像。抽象必须对应真实共性；机制与业务分离，同一职责只保留一套实现。删除特例时同时清理仅为它存在的绑定、分支、辅助方法、测试与文档。
- 审查与验收核对模块边界、标准路径和设计意图；性能收益与测试通过不豁免 App 耦合或专用捷径。
- **内部与对外命名边界**：`ASL`（Android-Subsystem-for-Linux）是组织与全部内部子系统、框架、契约及开发工具名称；`Rosetta` 是构建在 ASL 之上的旗舰 App 对外产品名，不向普通 App 用户暴露 `asl`。具体划界：组织包前缀 `com.github.asl.*`（`framework/`、`runtime/`、`devtools/` 为 `com.github.asl.*`，App 为 `com.github.asl.rosetta`）、guest 全部表面、宿客自研原生库与 Rust crate（Rust crate `asl_*`；宿客自研 `.so` 统一采用 `libasl.<domain>[.<component>].so` 点分风格：宿主 `libasl.foundation.jni.so`、`libasl.sentry.so`、`libasl.executor.so`、`libasl.engine.so`、`libasl.webui.so`、`libasl.audio.so`、`libasl.bluetooth.so`、`libasl.camera.so`、`libasl.codec.so`、`libasl.graphics.so`、`libasl.graphics.client.so`、`libasl.inference.so`、`libasl.tpm.so`，客体 `libasl.graphics.egl.so`、`libasl.graphics.gbm.so`、`libasl.graphics.vulkan.so`、`libasl.codec.vaapi.so`（客体 `lib/dri/asl_drv_video.so` 为遵循 `libva` `LIBVA_DRIVER_NAME` 约定的符号链接，指向同目录 `libasl.codec.vaapi.so`））、C/C++ 内部符号与线程名（`ASL_*`、`asl-*`、`AslLayer-*`）、Protobuf（`contracts/proto/asl/`、`asl.*`）、OCI 能力标签（`dev.asl.*`）、gRPC 头（`x-asl-token`）与宿主机 DevTools CLI（`~/.asl/docker.sock`、`asl`）统一使用 `asl` / `ASL`；App 用户可见名称/图标/Compose 与 WebUI 文案、分发产物（`rosetta-{debug,release}.{apk,aab}`、`rosetta-{debug,release}-{base,split-*}.apk`）、宿主 WebUI 进程名与字体路由（`rosetta-webui`、`/__rosetta_fonts/`）及外部 Git 坐标（仓库名、`go.mod` 路径、fork 分支名 `rosetta`）保留 `Rosetta` / `rosetta`。完整清单见[总体架构 — 设计原则](docs/architecture/overview.md#设计原则)。
- **构建基础设施通用命名**：构建系统与工具脚本是服务于项目的通用基础设施——包括 `bazel/` 下的平台、工具链、Bzlmod 扩展与仓库名、Starlark 规则及辅助脚本、CI 工作流配置、构建期环境变量与临时目录前缀——统一按职责采用项目无关的通用命名（如 `@ndk_tools`、`@android_sdk_tools`、`buildtools.*`、`GOLANGCI_DRIVER_*`），不得在通用构建脚本与规则中硬编码 `rosetta` 或 `asl`。项目与产物的专有名称（如根 `MODULE.bazel` 模块名、Android `namespace`/`applicationId`、最终产出的 `.so`/资产/OCI 镜像名或业务 Go build tag）由具体业务目标作为显式参数传入。

### 安全与性能

- 性能第一。安全模型接受普通应用 UID 的权限共享与隔离下降；不宣称等同 isolated，也不承诺 native 被攻破后保护 App 数据或跨容器隔离。
- 只给 `a64-exec-*` 执行线程安装轻量 seccomp（少量危险调用的拒绝表）；ART/Binder、cache/syscall 辅助线程不装新增过滤。guest syscall 仍由 DBT/gVisor 处理。
- 过滤策略按性能测量决定，可以减弱或取消，但必须明确报告。选定的策略安装成功后才发布可启动的 TID；安装失败不伪装成性能降级；线程复用不叠加过滤。

## 2. 提交

- 一个提交一个主题。标题 `范围: 做了什么`；说明写清原因、改动、验证方式与实际修改范围。
- 所有模型参与完成的提交，必须在提交说明末尾追加 `Co-Authored-By: <实际模型名称> <署名邮箱>`。名称使用当前会话明确提供的模型名及已知版本，不以工具名或系列名替代已知的具体型号，不猜测未知型号或版本。
- 署名邮箱沿用所用工具或模型提供方的既有约定（OpenAI/Codex 使用 `codex@openai.com`）。同一提交由多个模型实际贡献时分别署名，并保留已有贡献者署名。
- 只暂存本次要提交的路径，用 `git diff --cached --stat` 核对暂存内容，排除临时文件、日志、缓存与本机路径。
- 提交前运行统一质量门：`bazel test --build_tests_only //...`、`bazel build //app:rosetta_debug //app:rosetta_release` 与 `./gradlew help -Pbazel.ide.sync=true`（涉及目录、`BUILD.bazel`、`android_versions.bzl`、`bazel/ide` 或 `tools/gradle-bridge` 改动时必跑）。
- 子模块（fork）里的提交用英文、遵循上游风格，见 [3rdparty/AGENTS.md](3rdparty/AGENTS.md)。

## 3. 代码规则

### 所有语言

- **原生代码语言优先级：Rust > C++ > C**。除必须直接对接外部 C/C++ 头文件/ABI 的薄桥接层、极简底层汇编基准或工具链冒烟测试外，新增与重构的原生代码一律优先使用 Rust（其次 C++，原则上不新写纯 C 实现）；全语言（Rust/Kotlin/Go/Python/TS/C++）均须遵守第 1 节「优先复用成熟开源库与官方预编译产物」原则，不手写已有成熟实现的基础设施。
- 只服务单个类的实现逻辑放在该类内部，不单拆文件，不写非工具性质的顶层函数。
- 生产代码和测试代码都控制单文件体量，不把不同职责或不断增加的指令族堆在一个文件中。文件开始膨胀时先按真实职责拆分，再继续加功能；保留清楚的入口和单一状态所有权，不用无职责包装类、转发层或重复状态换取表面行数下降。大型类型可以把关联实现按职责组织为模块，不因此另造一套对象或管理链。
- Kotlin：每个 `.kt` 文件只有一个同名顶层类型；compileSdk 与 targetSdk 为 37，minSdk 29，都在 `bazel/toolchains/android_versions.bzl` 集中声明，由 Kotlin/Android 构建规则、工具链与 `tools/gradle-bridge/` 共同读取。进程级基础设施通过 `ProcessContext.application` 定位宿主 `Application`（Split APK 资产/资源读取经 `ProcessContext.{openAsset,openAssetFd,withFreshResources,freshPackageContext}`），严禁静态缓存 `Context` 或新增 `@SuppressLint("StaticFieldLeak")`，具体使用与禁止边界见 [framework/AGENTS.md](framework/AGENTS.md#processcontext-使用边界)。

### 日常维护

修改代码时先确认职责归属、调用方和现有测试，再决定改哪里；不在旁边复制一套实现。以下规则用于新增和修改的代码，触及的旧问题一并清理，不以历史遗留为由继续扩散。

- 注释只解释代码表达不了的原因、不变量和外部契约。删掉不影响理解的注释直接删除；不写针对假想审查者的反驳句、规则复述、历史演变或“尚未接入/仍须落实”的进度。未完成能力用明确的错误和文档的能力边界表达。
- 同一概念跨 Rust、Go、Kotlin 使用同一个名字。函数超过 80 行先按职责拆分；文件超过 600 行时，新增职责前必须拆分。纯表格、译码表等确需例外的，就地写明原因。不建只有转发、空标记或少量 `mod` 声明的文件。
- 每个 `unsafe` 块紧邻 `// SAFETY:` 说明依赖的前提，每个公开 `unsafe fn` 写 `# Safety` 文档。`unsafe` 的允许范围按模块精确控制，不用模块级 allow 覆盖整棵测试或示例子树。
- 错误信息带定位所需的实际值，如地址、指令编码、寄存器、FD、ISA 和对象 ID；同一 crate 的错误与日志统一语言。Go 的 `_ = f()`、Kotlin 的 `runCatching` 只用于确实无需处理的收尾，其他错误必须传播或记录并说明继续运行的依据。
- 能在构造、编译或发布时确定的条件只在那里检查，不在入场、分派或逐指令路径重复校验。锁中毒和致命错误的处理策略全仓库各自保持一致。
- 新增依赖必须与当次实现直接相关（此条只禁无用依赖，绝不作为拒绝复用成熟开源库/官方 AAR 而手写基础设施或自编源码的理由）；已明确的 x64 依赖按交接清单保留，不为减少依赖清单而删除。无消费者的字段、空模块和整模块 `dead_code` allow 不提交。能力清单用于核对完整性与交接，不是添加无用途占位的理由。
- 测试断言可观察行为与独立预期，不断言写死的说明文字，也不复制被测实现。按魔法编号分支的期望模型改为有名字的用例结构；修改行为时同步修正矛盾的旧断言。
- 子进程重入、超时等待、默认 Target、机器码字提取等测试脚手架集中复用；测试路径用 `module_path!()` 等派生，不复制硬编码字符串。每个 `#[ignore]` 必须注明能运行它的命令，工具索引提供入口。
- NDK/SDK 定位由 `bazel/toolchains/android_versions.bzl`、`@ndk_tools` 与 `@android_sdk_tools` 统一提供；源码拉取、交叉编译与 rootfs 制备均由 Bazel 声明式完成，Bazel 产物解析、adb 安装、推送与设备编排只在 `tests/device` 实现一份（禁止在 `tests/device` 内手写下载或调 `make`/`cmake`/`ar`/`docker` 编译）。设备序列号和 CPU 掩码显式传入；工具不得用文本替换修改源码后执行。
- `#[expect]`、`@Suppress`、`//nolint` 必须写具体原因；同一原因重复三次以上时，提升到适当的模块级声明一次，不在每个位置复制。

## 4. 质量

- `bazel test --build_tests_only //...` 是全仓库唯一质量门：覆盖 Go（`golangci-lint` 与宿主单测）、Rust（`rustfmt_test`、全量 Clippy `-Dwarnings`、`//bazel/lint:no_handwritten_c_ffi` 手写 C FFI 门禁与宿主单测）、C/C++（`clang_format_test` 与宿主单测）、Starlark（`buildifier_test`）、Python（全仓 `ruff_check_test` / `ruff_format_test`、`mypy --strict` 覆盖 `devtools/python/common`、`devtools/python/cli`、`tests/device` 与全部独立脚本，以及 `pytest` 与 Fat APE 宿主测试）、Kotlin 与 Android（`kotlinc -Wextra -Werror`、KSP2/Hilt/Room 编译期检查、全仓 Qodana JVM Community K2 语义与数据流分析门禁 `//bazel/lint:kotlin_inspect_test`、全仓未使用符号与只写属性门禁 `//bazel/lint:kotlin_unused_symbols_test`、ktlint、Android Lint `-Wall -Werror` 含自定义团队策略检查、JVM 单元测试与 `gobind` JNA 端到端宿主集成测试）、全部 Android 与客体 ELF 审计、Debug/Release APK/AAB 产物与签名/对齐审计（`//app:rosetta_*_audit_test`）、外部依赖单一来源门禁（`//bazel/lint:no_duplicate_deps`）以及仓库目录布局、依赖无环与全语言单目录单模块 AST 硬门禁（`//bazel/lint:repo_layout_test`，覆盖 M1–M4）；CI 另执行 `tools/gradle-bridge` 插件单测、真实 Gradle 9 IDE Sync（`./gradlew help -Pbazel.ide.sync=true`）与 AS 委托出包验证。统一代码格式化入口为 `bazel run --config=local //bazel/lint:format`。
- 手写源码的编译与 Lint 警告必须修复；不得用 baseline 文件或大范围抑制清空质量问题，局部例外就地写明原因。
- 生成代码与 `3rdparty` 不格式化、不手改。

## 5. 测试与验收

- 开发期间做针对性的诊断测试与编译检查；一组改动全部完成后，统一执行差分、性能与完整 baseline。
- ARM64 baseline：固定 release 的全部 gVisor 上游 syscall 目标（数量见 [tests/upstream](tests/upstream/README.md)），Jobs2。超时、分片与隔离口径对标同一固定 release 的上游声明：显式 timeout 优先，否则按 size 取 Bazel 默认时限，每个上游 shard 分别计时；不统一限制整目标 600 秒，也不为每个 GTest 子项重置预算。冻结实际解析出的目标/分片配置；未对齐的执行器结果只能作诊断。与上一次冻结的通过集合（及历史 231 项通过集合）逐项零回退，至少 229 项通过；结果绑定同一安装产物与输入。
- 设备全量中未通过的目标，用同一设备、同一安装产物和输入单独运行完整目标，沿用原分片与时限，单跑通过即计为验收通过。全量和单跑的原始结果均保留。
- x64 验收使用与当前 Box64 成品对应的官方测试集，保留原测试件、参数、参考输出和判定规则；不以 gVisor 的 syscall 测试作为 x64 验收标准。保留 x64 gVisor baseline 的主动诊断能力，但不纳入默认验收或自动队列。
- 正在跑 baseline 或容器时不要安装 APK：包管理器会重启应用，所有容器随之终止。设备实验串行执行。
- 性能结论要在真机上得出，并注明 APK 是 debug 还是 release（debuggable 的 Employee 出生约慢一倍）。模拟器只证明正确性。
- 绑定单个 CPU 时，`platform/asl` 按 `NumCPU()==1` 永久关闭 Sentry 与执行端的快速路径。DBT 层的同核对照可以单核；syscall 与整程序结论必须给出多核配置，单核结果只作诊断并注明。
- 所有性能优化分析遵守[性能研究的归因与验收标准](docs/testing/performance.md#优化分析的必需证据)：先定位当前产物的完整成本，再用同层实验验证原因和候选；保留覆盖缺口与未归因部分，不以局部提速代替整程序收益，不把尚未找到方案说成已证明的性能下界。
- 性能优化以项目整体实用为验收前提：完整普通程序的可靠性、端到端时间、资源占用与可维护性共同判断。单项基准只用于定位和验证机制；整体不可用或仍有未解决回退时，不得凭漂亮单项宣称优化完成。
- TTY 降级暂不做；真实的宿主错误原样保留。

## 6. 文档

- 文档用中文放在 `docs/`，描述现行设计、接口、性能和限制，不写开发日记、任务状态、review 往返或工具操作过程。`docs/todo/` 下的大型文档是例外：它们记录任务上下文，写给代理而不是读者，不拆分、不按本节改写。
- `docs/todo/` 下的文档用于执行任务，执行完成后删除对应文档；如果最终未选择落地，同样删除并在提交说明中写明原因。
- 开篇先回答读者关心的问题。结构与流程优先画图，职责和数据对比优先用表；术语首次出现要解释，不自创没有定义的抽象名词。
- 架构契约、测量结论和操作说明分开。一个事实只在一处维护，其他页面链接引用；删除过时和重复内容，不堆叠历轮方案与成绩。
- 性能正文只呈现当前版本与原生的对比，写清设备、debug/release、方法、成本和限制；没有原生对照时明确标为当前绝对成本。结果表用一行写明设备、源码提交、debug/release 与方法；原始样本、A/B 与指纹留在被忽略的 `tests/build/reports/`，文档不链接。
- 不把临时调研产物（`.tools/` 或临时目录）作为正式文档依赖。独立诊断明确其性质，不得转记为当前产物的结果。
- 改动行为、接口或边界时，同一提交里更新对应文档。

## 7. GPT 的工作方式

本节只写给 GPT 模型。它针对 GPT 在这个仓库里反复出现的三种习惯：过度防御、为小改动写大量测试、用免责句式代替判断。要求是像资深工程师那样做事：自己拿主意，把事情做完，用最少的代码解决问题。

### 做判断，不推给读者

- 每个结论都给出你的判断和主要依据，像当面跟同事说话。证据不全时，说你倾向哪种解释和理由；如果有一项检查能改变结论，就去做这项检查，而不是把它写成限定语或待办。
- 不用免责句式代替判断。这类话不要写：“不能证明……”“不能认为……”“无法确认……”“不能排除……”“没有深挖……”“尚未全面验证……”“有待进一步确认”“为保险起见……”。第 5 节要求标明的单核或模拟器结果，写清条件即可，不追加免责话。它们不提供信息，只把判断推回给读者。
- 确实有没跑的验证（例如手边没有真机），在汇报末尾用一句话写清没跑什么、用什么命令跑，其余结论照常下。不在每条结论后挂限定语。
- 做错了就直接说错在哪、改了什么、复验结果如何。

| 不要这样写 | 应该这样写 |
|---|---|
| 目前不能证明延迟来自锁竞争，也没有深挖调度的影响。 | 延迟主要来自锁竞争：去掉这把锁后 p50 从 40 µs 降到 12 µs；同核对照只差 1 µs，调度影响可以忽略。 |
| 我现在为这个改动补充回归测试，覆盖全部参数组合。 | （只改了一个默认值，不加测试；现有测试与静态门禁通过。） |
| 本次只在模拟器验证，不能认为真机同样通过。 | 模拟器 34/34 通过。真机还没跑，命令是 `bazel run //tests/device -- box64 --serial …`。 |

### 代码：用最少的机制解决问题

- 先找原因，在原因处修。不在症状出现的位置补判空、重试、超时、二次校验或回退。
- 只在信任边界校验输入：IPC、文件内容、命令行参数、外部进程输出。类型、构造或调用方已经保证的条件不再检查，不可能走到的分支不写。
- 不为假想的需求写代码：没有调用方的参数、配置项、扩展点、泛型和抽象层都不加。
- 优先删除。能删代码解决的问题不靠加代码解决；本次改动碰到的冗余检查、死代码和重复实现一并删掉。
- 写完先看 diff 的规模。一个小功能改出几百行，通常说明方案不对，先简化再继续。

本仓库删过的例子：从 `go.mod` 解析一个固定的模块路径；为 Go 编译器本来就会拒绝的重复声明单独报错；引导时已经校验过的地址区间，在每次创建线程时再做一遍溢出检查。

### 测试：按风险写，不按改动写

- 测试保护容易坏、坏了难查的行为：指令语义、协议与数据格式、并发与生命周期、跨语言布局。
- 小改动不加测试：改名、调整常量或默认值、增删一个分支、注释、文档、构建配置。现有测试与 `bazel test //...` 就是它们的验证。
- 修 bug 时，只有这个 bug 可能复发、现有测试又抓不住，才加一个最小的复现用例。
- 一种行为一个用例。不穷举参数组合，不给每个子命令复制一遍帮助或报错用例，不断言报错文案、帮助文本或内部调用顺序。
- 新增的测试代码明显多于被测代码时，删到只剩能区分不同行为的用例。逐条列出指令期望的语义表这类数据不在此列。

### 范围与完成

- 把用户要的事做完再汇报，不交骨架或半成品等人审。任务必需的连带修改（调用方、文档、构建）属于本次范围，直接做；与任务无关的问题在汇报里用一句话提出，不擅自展开。
- 完成的标准：要求的行为可用，`bazel test --build_tests_only //...` 与 APK 构建通过，相关文档已更新。达到后就停，不追加没被要求的重构、测试或审查。
- 运行构建和测试、修复本次改动引起的失败、重跑受影响的测试，都不需要事先请示。
- 未经要求不推送。

### 汇报

- 先说结果，再说关键依据。用陈述句，同一件事只说一次。
- 不复述操作过程，不罗列没做的事，不重复提交说明里已有的文件清单。
