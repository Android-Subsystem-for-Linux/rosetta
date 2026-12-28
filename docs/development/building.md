# 构建

[文档目录](../README.md) · [质量检查](quality.md) · [第三方依赖](third-party.md) · [上游测试](../testing/upstream-tests.md) · [术语表](../guide/glossary.md)

**本仓库采用全仓库单一 Bazel（Bzlmod + BuildBuddy RBE）构建。** 仓库根的 Bazel 统一构建全部跨平台原生与客体产物、Kotlin/KSP2/Room/Hilt/Android Lint/Qodana/ktlint/D8/R8/Baseline Profile 与最终 APK/AAB，业务子模块无手工 `build.gradle.kts`。根目录保留极薄的 Gradle IDE 桥接壳（`settings.gradle.kts` + `tools/gradle-bridge/`）：用 Android Studio 打开仓库根即可同步全部模块，点击 Run/Debug 实际 100% 委托 Bazel 出包。宿主命令行 `devtools` 由 Bazel 独立构建为跨平台 Fat APE。

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| Bazel / Bazelisk | [.bazelversion](../../.bazelversion) 固定（`9.4.0`） | 全仓统一构建引擎。Bzlmod（含 Bazel 9 `facts` 锁文件）自动拉取并锁定 Go、Rust、Kotlin、Node.js、`aspect_rules_{js,esbuild,ts}`、宿主封闭 CPython 3.14、`cosmo-python` 与 `protoc` 等全部工具链。 |
| JDK | `./gradlew` 需 JDK 17+ | Gradle daemon 固定使用 JDK 25（[gradle-daemon-jvm.properties](../../gradle/gradle-daemon-jvm.properties)），本机缺失时自动下载；Bazel 编译使用自带远端或本地 JDK。 |
| Android SDK / NDK | 见 [android_versions.bzl](../../bazel/toolchains/android_versions.bzl) | 统一声明 SDK/NDK/Build-Tools 与 Kotlin/KSP/Hilt/AGP/gRPC/JNA（`5.19.1`）/ktlint/Qodana 版本。Bazel 通过 `@ndk_tools` 与 `@android_sdk_tools` 直接复用 NDK 内置 LLVM/Clang/LLD、`libclang` 与 `clang-format`。 |

### BuildBuddy RBE 远端执行

[.bazelrc](../../.bazelrc) 提供四种执行模式：

- **本地构建（仓库 `.bazelrc` 零配置默认值）**：未配置 `.bazelrc.user` 时克隆后即可直接运行 `bazel test //...` 与 `bazel build //app:rosetta_debug`。使用 `//bazel/platforms:local` 与本机 SDK/NDK，不下载 Linux RBE 工具链或远端镜像。团队已配置 `.bazelrc.user` 的协作环境与自动化代理默认走 BuildBuddy RBE（见下），RBE 不可用时禁止未经授权退回本地执行。
- **BuildBuddy RBE（`--config=rbe`）**：支持 macOS、Linux 与 Windows 任意宿主，以 `--jobs=80` 在 `rbe_linux_x86_64`（`gcr.io/flame-public/rbe-ubuntu24-04@sha256:...`）远端执行全部语言编译、检查与 APK/AAB 打包。
  - RBE 宿主 C/C++ 使用 [bazel/toolchains/rbe/BUILD.bazel](../../bazel/toolchains/rbe/BUILD.bazel) 的 GCC 13 工具链；宿主 Python 统一由 `rules_python` 封闭 CPython 3.14 提供。
  - 本机无需安装 Android SDK/NDK：`@ndk_tools` 与 `@android_sdk_tools` 均为惰性，RBE 仅拉取瘦身后的 Linux x86_64 工具包，不同宿主 OS 与 CI 共享同一份远端缓存；同时启用 BuildBuddy Remote Downloader（`--experimental_remote_downloader` + 本地回退），外部依赖由 RBE 服务端直拉进 CAS 以免本机重复上传。
- **RBE 编译 + 本地运行（`--config=rbe_run`）**：远端交叉编译当前宿主可运行工具（如 `//tests/device`、`//devtools/python/cli:devtools`），仅下载顶层产物到本机执行。
- **强制本地执行（`--config=local`）**：关闭远端执行、远端缓存、远端下载器与 BES 上报。当 `.bazelrc.user` 默认启用 `--config=rbe` 时，用于本机专用命令（`//bazel/lint:format`、`//tests/device`）或离线构建。

本机 BuildBuddy 凭证写在仓库根的 `.bazelrc.user`（已在 [.gitignore](../../.gitignore) 中忽略）：

```text
build --config=rbe
build --remote_download_minimal
build:rbe --remote_header=x-buildbuddy-api-key=<你的 API Key>
build:rbe --bes_header=x-buildbuddy-api-key=<你的 API Key>
```

- **GitHub Actions CI**：在仓库 **Settings → Secrets and variables → Actions** 配置 `BUILDBUDDY_API_KEY` 后，CI 自动生成 `chmod 600` 的临时 `.bazelrc.user` 启用 RBE；外部 fork PR 或未配置密钥时回退为本地执行，详见[质量检查 — CI 流程](quality.md#ci-流程)。

获取源码时带上子模块：

```sh
git clone --recursive https://github.com/Android-Subsystem-for-Linux/rosetta.git
# 或在已有仓库里
git submodule update --init --recursive
```

第三方源码与外部依赖单一来源规则见[第三方依赖](third-party.md)。

## 常用命令

```sh
# 构建 Debug / Release 单包、base + 10 Split APK 与 11 模块 App Bundle (.aab)
# 产物固定落在 bazel-bin/app/outputs/{apk,bundle}/...
bazel build //app:rosetta_debug //app:rosetta_debug_splits //app:rosetta_debug_aab
bazel build //app:rosetta_release //app:rosetta_release_splits //app:rosetta_release_aab
bazel build //app:rosetta_debug_base //app:rosetta_debug_split_graphics
bazel build //app:rosetta_android_test //app/benchmark:benchmark_apk

# 一键构建并导出到仓库根 build/outputs/{apk,bundle}/...（同时兼容本地与 RBE）
bazel run //app:export_debug
bazel run //app:export_release
bazel run //app:export

# 编译并直接安装 Debug / Release APK 到设备（支持 --splits 与 --features=... 走 adb install-multiple）
bazel run --config=local //tests/device -- install
bazel run --config=local //tests/device -- install --release --serial <序列号>

# 在已连接的 arm64 真机上重新生成 Baseline / Startup Profile
bazel run --config=local //tests/device -- baseline-profile --serial <序列号>

# 终端刷新 IDE 同步缓存，或经 Gradle 桥接委托 Bazel 出包
./gradlew bazelSync
./gradlew :app:base:assembleDebug     # 100% 委托 Bazel 构建 //app:rosetta_debug
./gradlew :app:base:bundleDebug       # 100% 委托 Bazel 构建 //app:rosetta_debug_aab

# 宿主命令行（单一跨平台 x86_64 + aarch64 Fat APE）
bazel run --config=rbe_run //devtools/python/cli:devtools -- docker
bazel build //devtools/python/cli:devtools

# 设备测试、上游 baseline 与 Box64 验收
bazel run --config=local //tests/device -- upstream --serial <序列号>
bazel run --config=local //tests/device -- box64 --serial <序列号>
bazel run --config=local //tests/device -- --help
```

提交前统一质量门（`bazel test --build_tests_only //...`）与全仓格式化命令（`bazel run --config=local //bazel/lint:format`）见[质量检查](quality.md)，设备测试见[测试](../testing/overview.md#测试层次)，安装与设备准备见[运行指南](../guide/running.md#1-环境与安装)。`cmd package compile -m speed -f` 请求 Android 提前编译应用字节码（dexopt）；实际编译状态受 ROM 与 `debuggable` 影响，测量时须如实记录。

### 关键产物固定位置

`pack_apk` 与 `pack_aab` 将最终产物暴露在顶层配置树下的固定路径；Gradle/Android Studio 与 `bazel run //app:export*` 同步落盘到被忽略的仓库根 `build/outputs/`，两处相对路径一致：

| 产物 | `bazel build` 固定路径 | Gradle / AS 与 `//app:export*` 路径 |
|---|---|---|
| Debug 单包 APK | `bazel-bin/app/outputs/apk/debug/rosetta-debug.apk` | `build/outputs/apk/debug/rosetta-debug.apk` |
| Release 单包 APK | `bazel-bin/app/outputs/apk/release/rosetta-release.apk` | `build/outputs/apk/release/rosetta-release.apk` |
| Debug Base / Split APKs | `bazel-bin/app/outputs/apk/debug/splits/rosetta-debug-{base,split-*}.apk` | — |
| Release Base / Split APKs | `bazel-bin/app/outputs/apk/release/splits/rosetta-release-{base,split-*}.apk` | — |
| AndroidTest APK | `bazel-bin/app/outputs/apk/androidTest/debug/rosetta-androidTest.apk` | `build/outputs/apk/androidTest/debug/rosetta-androidTest.apk` |
| Debug AAB（11 模块） | `bazel-bin/app/outputs/bundle/debug/rosetta-debug.aab` | `build/outputs/bundle/debug/rosetta-debug.aab` |
| Release AAB（11 模块） | `bazel-bin/app/outputs/bundle/release/rosetta-release.aab` | `build/outputs/bundle/release/rosetta-release.aab` |
| Benchmark APK | `bazel-bin/app/benchmark/outputs/apk/release/benchmark-release.apk` | — |
| 宿主 CLI（Fat APE） | `bazel-bin/devtools/python/cli/devtools` | — |

若 `.bazelrc.user` 开启了 `--config=rbe` 与 `--remote_download_minimal`，直接 `bazel build` 需附加 `--remote_download_toplevel` 才会把顶层 APK/AAB 拉回本地 `bazel-bin/`；使用 `bazel run //app:export*` 或 Gradle 任务会自动下载并导出到 `build/outputs/`。

## Android Studio 根目录开箱接入（`tools/gradle-bridge/`）

直接用 Android Studio 打开仓库根目录即可使用，各业务子模块不维护 `build.gradle.kts`。根目录仅保留 Gradle Wrapper 与 [settings.gradle.kts](../../settings.gradle.kts)（应用 `id("build.bazel.ide")`，实现位于 `tools/gradle-bridge/`）：

- **自包含 Bazel 引导**：按 `bazel.bin` / `BAZEL_BIN` / `local.properties` → 本机 `bazelisk` 或与 `.bazelversion` 匹配的 `bazel` 顺序查找；缺失时自动从官方 Releases 下载并校验 `.sha256` 至 `~/.gradle/bazel-toolchains/`，同时注入 NDK `python3` 与 `ANDROID_HOME`/`ANDROID_NDK_HOME`。
- **自动发现与源码跳转**：Gradle Sync 经 `bazel query` 自动发现 `//...` 下的 Kotlin/Java/Android 目标与 Hilt 组件（零手工清单，可用 `no-ide`/`manual` tag 排除），再由 `//bazel/ide:project_info.bzl` Aspect 将 AIDL/KSP2/Hilt/Room/Proto/GoBind/UniFFI 生成源码展开至 `.ide/generated/`。
- **项目视图与防重索引**：在内存中动态 `include` 全仓 Kotlin/Android 模块（含 `tools/*`、`tests/*` 与预构建 JAR），按 `maven_coordinates` 映射三方依赖与 `-sources.jar`；Gradle 输出重定向至 `.ide/build/`，并排除 `bazel-*` 目录防止反复重索引。
- **100% Bazel 出包与本地重签**：通过 AGP 9 `SingleArtifact.APK` 与 Bundle 任务改接，将 `assemble{Debug,Release,DebugAndroidTest}` 与 `bundle{Debug,Release}` 完整委托给 Bazel，并硬链镜像至 `build/outputs/{apk,bundle}/...`。AS 的 Run/Debug 与 Generate Signed App Bundle/APK 向导会在本地重签导出，不把私钥传入 Bazel/RBE 缓存。

## 构建架构与边界

```mermaid
flowchart TB
    subgraph Contracts["1. 契约层（contracts/）"]
        Proto["contracts/proto<br/>JVM · Go · Python · Rust · TypeScript · gobind IR"]
        Parcel["contracts/parcel/{process,hosted,graphics}<br/>3 套 Android 跨进程 Parcel 契约"]
        Dbus["contracts/dbus<br/>7 模块 / 8 接口 P2P D-Bus 控制面契约"]
        Abi["contracts/aidl/executor · contracts/abi/{go,rust}/*<br/>AIDL 与 5 套跨组件二进制/线协议 ABI"]
    end
    subgraph CoreNative["2. 核心内核、引擎、DBT 与扩展原生层"]
        Engine["runtime/engine/go<br/>rules_go · gobind_native_library<br/>libasl.engine.so"]
        Sentry["runtime/sentry/go<br/>rules_go · stateify · gobind_native_library<br/>libasl.sentry.so"]
        Shim["runtime/executor/rust<br/>hosted-abi · rules_rust · UniFFI<br/>libasl.executor.so"]
        ExtNative["runtime/{audio,bluetooth,camera,codec,graphics,inference,tpm}/rust<br/>PulseAudio · Oboe · BlueZ LGPL · KMS/gfxstream<br/>AMediaCodec · CameraX · ONNX Runtime · libtpms"]
        Proto & Abi --> Engine & Sentry
        Dbus --> Sentry & ExtNative
        Abi --> Shim
        Proto --> Shim
        Proto & Abi --> ExtNative
    end
    subgraph Payloads["3. 客体载荷、UI 镜像与宿主 CLI"]
        GuestPkg["guest/{audio,codec,glibc,graphics,inference,init,xta64}<br/>core.erofs + features/{audio,codec,graphics,inference}.erofs<br/>含 Wine PE DLL（windows_arm64{,ec}_pe）"]
        ExtraPkg["app/webui/{go,ts}（libasl.webui.so · assets/webui/） · app/fonts（fonts.erofs）<br/>devtools/python/cli（Cosmo Python Fat APE）"]
        Abi --> GuestPkg
        Proto --> ExtraPkg
    end
    subgraph AndroidPack["4. Android 框架、KSP/Hilt 与 APK/Split/AAB 打包"]
        Codegen["tools/{ksp2-bridge,hilt-bridge}<br/>Startup · Employee 512 槽 · Room · Hilt Split 桥接 · FGS 合并"]
        Adapters["framework/* + app/{base,devtools,graphics} + runtime/*/kotlin<br/>+ runtime/graphics/kotlin/client + devtools/kotlin"]
        App["pack_apk · 10× pack_feature_split · 11 模块 pack_aab<br/>//app:rosetta_{debug,release}{,_base,_splits,_aab}（D8/R8 + profgen）"]
        Proto & Engine & Sentry & Shim & ExtNative & Codegen --> Adapters
        Adapters & GuestPkg & ExtraPkg --> App
    end
```

### 顶层构建面

各目录的完整职责清单与依赖 DAG 见[仓库布局与模块职责](../architecture/modules.md)，下表仅列出构建面摘要：

| 领域 | 目录 | 构建职责摘要 |
|---|---|---|
| 契约 | `contracts/{proto,aidl,parcel,dbus,abi}/` | 跨语言 Protobuf（含独立 `gobind` IR 与 TS/Python/Rust/Go/JVM 绑定）、NDK Binder AIDL、3 套 Parcel、7 模块 / 8 接口 P2P D-Bus（`GraphicsAgent1`、`Bluetooth1`、`Camera1`、`Codec1`、`Inference1`、`Shm1`、`ShmSink1`、`Tpm1`）与 5 套二进制/线协议 ABI。 |
| 应用与基准 | `app/{base,devtools,graphics,webui,artwork,benchmark,fonts,profiles}/` | Rosetta 产品壳、可选 UI Split（`devtools`/`graphics`）、[宿主原生 WebUI](../../app/webui/AGENTS.md)、`fonts.erofs`、Baseline/Startup Profile 与单包/`base` + 10 Split APK/11 模块 AAB 打包审计。 |
| 框架与绑定 | `framework/*`（含 `framework/container/`）、`bindings/*` | 跨语言基础底座、容器契约、协程 Binder/Hilt/Startup/512 槽多进程、GoBind/GrpcJSB、decorfs/netstack、D-Bus/Media/NDK，以及 13 个外部原生库绑定（含 `onnxruntime`/`qnn`/`neuropilot`/`sqlite`）。 |
| 核心运行时 | `runtime/{sentry,executor,engine}/{go,kotlin,rust}/` | 容器内核（含内置 USB 原始设备直通）`libasl.sentry.so`、Rust DBT 执行端 `libasl.executor.so`、可选容器引擎 `libasl.engine.so` 及对应 Kotlin Role。 |
| 扩展运行时 | `runtime/{graphics,audio,codec,camera,bluetooth,inference,tpm}/` | 图形服务端与前台显示客户端、音频、硬编解码、摄像头、虚拟蓝牙、宿主加速推理（ORT + QNN/NeuroPilot SPI）与虚拟 TPM 2.0 角色及原生库。 |
| 客体载荷 | `guest/{audio,codec,glibc,graphics,inference,init,xta64}/` | 组装 `core.erofs` 与 4 张 16 KiB `features/*.erofs`；`guest/xta64` 同步经 `windows_arm64_pe` / `windows_arm64ec_pe` 工具链构建 [Wine PE 仿真 DLL](../subsystems/execution/wine-compat.md)（`opt/xta64/wine/asl.xtajit{64,}.dll`）。 |
| 开发者工具 | `devtools/{kotlin,python/{common,cli}}/` | 宿主传输底座、`cosmo-python` Fat APE CLI（`assets/host/devtools`）与 `:supervisor` `DevToolsProvider`（归属 `split_devtools`）。 |
| 构建与测试 | `bazel/`、`tools/`、`tests/` | Starlark 规则/工具链/审计门禁、离线代码生成与打包/IDE 桥接，以及独立设备总控（`tests/device`）与各集成/基准测试套件。 |

## 发布构建与 16 KB 对齐

| 产物 | Debug（`//app:rosetta_debug`） | Release（`//app:rosetta_release`） |
|---|---|---|
| DEX 与优化 | `rules_android` 分布式 per-JAR D8（RBE 并行） | `//bazel/rules:dex_r8.bzl` 全程序 R8（RBE 8 线程）+ `profgen` 生成 `baseline.prof{,m}`；分包 Release 经 R8 `--feature` 联合编译 `base` 与 10 个 Split 并共享 `R.jar` |
| `libasl.engine.so`、`libasl.sentry.so`、`libasl.webui.so` | `fastbuild`，保留调试信息 | `opt` + `--stamp`，Go linker `-s -w` |
| 10 个自研宿主 Rust `.so`（`libasl.{foundation.jni,executor,audio,bluetooth,camera,codec,graphics,graphics.client,inference,tpm}.so`） | `fastbuild` + Rust `-Copt-level=2` | `opt`（默认 `-Copt-level=3`，保留 UniFFI 符号表供 `uniffi-bindgen` 解析） |
| `libgfxstream_backend.so` | `opt`（经 `android_gfxstream_so` 切优化）+ `-Wl,-z,max-page-size=16384` | `opt` + `-Wl,-z,max-page-size=16384` |
| 其余第三方 C/C++ `.so`（PulseAudio / Oboe / BlueZ LGPL / mimalloc / zstd / libyuv / adrenotools / libtpms / OpenSSL） | `fastbuild` + `-Wl,-z,max-page-size=16384` | `opt` + `-Wl,-z,max-page-size=16384` |

### APK / Split `lib/arm64-v8a/` 原生库清单（单体包 45 个 / 含可选高通与联发科厂商分包共 58 个）

全部 `.so` 按 Android arm64 API 29 构建，16 KB 页对齐、API 29 符号、PE DLL 与 APK/Split/AAB 打包不变量均由质量门自动审计，规则明细见[质量检查 — 二进制、APK/AAB 与依赖审计](quality.md#二进制apkaab-与依赖审计)：

| 归属模块（Split） | 数量 | 包含的 `.so` 产物 |
|---|---:|---|
| **`base`**（核心、引擎、WebUI 与共用基础库） | 12 + 3 | 仓库/NDK：`libasl.sentry.so`、`libasl.executor.so`、`libasl.engine.so`、`libasl.webui.so`、`libasl.foundation.jni.so`、`libc++_shared.so`、`libmimalloc.so`、`libzstd.so`、`libyuv.so`、`libsqliteJni.so`、`libasl.erofs.core.so`、`libasl.erofs.fonts.so`；AAR JNI：`libjnidispatch.so`、`libandroidx.graphics.path.so`、`libdatastore_shared_counter.so` |
| **`split_graphics`**（图形服务端与显示客户端） | 8 | `libasl.graphics.so`、`libasl.graphics.client.so`、`libgfxstream_backend.so`、`libadrenotools.so`、`libhook_impl.so`、`liblinkernsbypass.so`、`libmain_hook.so`、`libasl.erofs.features.graphics.so`（另含独立分包 `res/`，包 ID `0x81`） |
| **`split_audio`**（音频） | 9 | `libasl.audio.so`、`liboboe.so`、`libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`libprotocol-native.so`、`libsndfile.so`、`libspeexdsp.so`、`libasl.erofs.features.audio.so` |
| **`split_codec`**（硬件视频编解码） | 2 | `libasl.codec.so`、`libasl.erofs.features.codec.so` |
| **`split_camera`**（摄像头） | 1 + 2 | 仓库构建：`libasl.camera.so`；CameraX 1.7.0 AAR：`libimage_processing_util_jni.so`、`libsurface_util_jni.so` |
| **`split_bluetooth`**（虚拟蓝牙） | 2 | `libasl.bluetooth.so`、`libbluez_shared.so` |
| **`split_tpm`**（虚拟 TPM 2.0） | 3 | `libasl.tpm.so`、`libtpms.so`、`libcrypto.so` |
| **`split_inference`**（宿主加速推理基础包） | 2 + 1 | 仓库构建：`libasl.inference.so`、`libasl.erofs.features.inference.so`；Maven `onnxruntime-android:1.32.0`：`libonnxruntime.so` |
| **`split_inference_qnn`**（高通 QNN HTP，仅 Split/AAB） | 11 | `libonnxruntime_providers_qnn.so`（2.9.0）、`libQnn{Htp,HtpPrepare,System}.so` 与 7 个 `libQnnHtpV{68,69,73,75,79,81,85}Stub.so`（2.53.0）；另附 `assets/inference/qnn/skel.tar.zst`（16.91 MiB，`ZstdBundle` SPI 按需解包） |
| **`split_inference_neuropilot`**（联发科 NeuroPilot，仅 Split/AAB） | 2 | `libonnxruntime_providers_neuropilot.so` 与 `libneuron_op_capability.so`（官方 `onnxruntime-ep-neuropilot` v0.4.0 预编译双 `.so`） |
| **`split_devtools`**（开发者工具） | 0 | 纯 Kotlin（`DevToolsProvider` / `grpc-okhttp`）、独立分包 `res/`（包 ID `0x80`）与 `assets/host/devtools` Fat APE |

`debuggable` 会影响 Android 运行时和 Employee 出生成本。报告性能时须注明 APK 变体与实际 dexopt 状态，当前已测范围见[性能结果](../results/shim.md#覆盖缺口)。宿主页大小支持范围（4 KiB / 16 KiB 双兼容，客体固定 4 KiB）见[运行指南](../guide/running.md#需要什么)。

## 零落盘生成物

所有代码生成物与打包资产都写入 Bazel 输出树（或被忽略的 `.ide/` 与仓库根 `build/outputs/`），不写入源码目录、不随源码提交：

- **Go**：Protobuf 绑定、`abi_generated.go`（`//tools/abi-codegen`）、`*_state_autogen.go` 与双 Action `gobind` 产物（确定性 `ir.pb`、2 文件纯 C ABI Go 胶水与 KotlinPoet 纯 Kotlin `.srcjar`）。
- **Kotlin / Java**：Protobuf、AIDL、KSP2（Room、AutoService、Startup、512 Employee Service + Manifest）、Hilt 2.61 组件、UniFFI Kotlin 绑定与启动页位图。
- **Rust**：`prost` 绑定、`hosted_arm64.rs`（`//tools/hosted-abi`）与 Box64/Wine `bindgen`/`cbindgen` 绑定。
- **TypeScript**：`ts_proto_library`（经 `//tools/ts-proto:protoc_gen_ts` 与 `@protobuf//:protoc`）、`@aspect_rules_esbuild` 产出的 `assets/grpcjsb/bootstrap.js` 与 `//app/webui/ts:dist`（含合入的 `shell.ts`，经 `compressed_asset_dirs` 压缩打入 `assets/webui/`）。
- **Python**：`devtools/python/cli` 的 Protobuf/grpclib 桩（`*_pb2.py{,i}`、`*_grpc.py`）、版本模块、预编译 `.pyc` 与重打包 Fat APE。
- **干净构建验证**：连续两次运行 `bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_android_test //app/benchmark:benchmark_apk` 后，第二次不重做未变更动作，工作树与全部子模块保持干净。

## 参与贡献与许可

提交规范、范围与代码规则见 [AGENTS.md](../../AGENTS.md)。改动架构、协议、构建链或依赖结构前先确认设计方案与边界，实现过程中做定点验证，提交前运行统一质量门并同步相关文档。

本仓库代码以 [AGPL-3.0](../../LICENSE)（附带面向厂商硬件加速运行库的 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION)）发布。从 gVisor 等上游复制的文件保留原版权头，不引入与 AGPL-3.0 不兼容的依赖（如仅 GPL-2.0 代码）。版本升级不写跨版本数据迁移，卸载重装从空数据开始。
