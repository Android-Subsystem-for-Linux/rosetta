# 构建指南

[文档目录](../README.md) · [质量检查](quality.md) · [第三方依赖](third-party.md) · [模块职责](../architecture/modules.md) · [术语表](../guide/glossary.md)

**全仓库采用单一 Bazel 9（Bzlmod + BuildBuddy RBE）构建**：统一编译 6 种语言、客体 EROFS 镜像、宿主 Fat APE 与最终 APK/AAB，业务子模块无手工 `build.gradle.kts`。仓库根仅保留极薄 Gradle IDE 桥接壳（`settings.gradle.kts` + `tools/gradle-bridge/`），用 Android Studio 打开根目录即可同步索引并 100% 委托 Bazel 出包。

```mermaid
flowchart TB
    C["1. 契约单源 · contracts/（Proto · AIDL · Parcel · D-Bus · ABI）"] --> N["2. 核心与扩展原生库 · runtime/*/go|rust（libasl.*.so）"]
    C --> G["3. 客体载荷与前端 · guest/（EROFS · Wine PE）· app/webui · devtools Fat APE"]
    N & G --> K["4. Android 框架与打包 · KSP2/Hilt/512 槽清单 → D8/R8 → APK / 13 Split / 14 模块 AAB"]
```

各目录职责与依赖 DAG 见[仓库布局与模块职责](../architecture/modules.md)。

---

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| Bazel / Bazelisk | [.bazelversion](../../.bazelversion) 固定（`9.4.0`） | Bzlmod（含 Bazel 9 `facts` 锁文件）自动锁定 Go、Rust、Kotlin、Node.js、`aspect_rules_{js,esbuild,ts}`、宿主封闭 CPython 3.14、`rules_python` 原生 `pip.parse(uv_lock)`（`@host_pypi`/`@cosmo_pypi`）、`cosmo-python`、`bazel/toolchains/macos_cc/` 动态 macOS 工具链与 `protoc` |
| JDK | `./gradlew` 需 JDK 17+ | Gradle daemon 固定使用 JDK 25（[gradle-daemon-jvm.properties](../../gradle/gradle-daemon-jvm.properties)），缺失自动下载；Bazel 使用自带 JDK |
| Android SDK / NDK | [android_versions.bzl](../../bazel/toolchains/android_versions.bzl) | 统一声明 SDK/NDK/Build-Tools 与 Kotlin/KSP/Hilt/AGP/gRPC/JNA（`5.19.1`）/ktlint/Qodana；`@ndk_tools` 与 `@android_sdk_tools` 直接复用 NDK 内置 LLVM/Clang/LLD、`libclang` 与 `clang-format` |

获取源码时带上只读子模块：

```sh
git clone --recursive https://github.com/Android-Subsystem-for-Linux/rosetta.git
# 已有仓库补拉子模块
git submodule update --init --recursive
```

### BuildBuddy RBE 远端执行

[.bazelrc](../../.bazelrc) 提供四种执行模式：

| 模式 | 标志 / 配置 | 行为 |
|---|---|---|
| **本地默认** | 零配置（无 `.bazelrc.user`） | 克隆即用，走 `//bazel/platforms:local` 与本机 SDK/NDK |
| **BuildBuddy RBE** | `--config=rbe` | 任意宿主 OS 在 `rbe_linux_x86_64`（Ubuntu 24.04 + GCC 13 + CPython 3.14）以 `--jobs=80` 远端构建，本机免装 Android SDK/NDK（RBE NDK/SDK 零宿主机环境变量泄露，100% 跨平台对称），开启 `--experimental_remote_mark_tool_inputs` 支持远端常驻 JVM Worker 并开启 `export_stdlib=True`；已配置 `.bazelrc.user` 的环境默认走 RBE |
| **远端编译 + 本地运行** | `--config=rbe_run` | 远端交叉编译宿主工具，仅下载顶层可执行文件到本机运行 |
| **强制本地** | `--config=local` | 关闭远端执行/缓存/下载器，用于需写本机工作区的命令（如 `//bazel/lint:format`）或设备编排（`//tests/device`） |

本机 BuildBuddy 凭证写入被忽略的仓库根 `.bazelrc.user`：

```text
build --config=rbe
build --remote_download_outputs=minimal
build:rbe --remote_header=x-buildbuddy-api-key=<你的 API Key>
build:rbe --bes_header=x-buildbuddy-api-key=<你的 API Key>
```

GitHub Actions CI 配置 `BUILDBUDDY_API_KEY` 后自动启用 RBE，未配置时回退本地执行，见[质量检查 — CI 流程](quality.md#ci-流程)。

---

## 常用命令

```sh
# 构建 Debug / Release 单体 APK、base + 13 Split APK 与 14 模块 App Bundle (.aab)
bazel build //app:rosetta_debug //app:rosetta_debug_splits //app:rosetta_debug_aab
bazel build //app:rosetta_release //app:rosetta_release_splits //app:rosetta_release_aab
bazel build //app:rosetta_android_test //app/benchmark:benchmark_apk

# 构建并导出产物至仓库根 build/outputs/{apk,bundle}/（同时兼容本地与 RBE）
bazel run //app:export_debug
bazel run //app:export_release
bazel run //app:export

# 编译宿主 Fat APE CLI（x86_64 + aarch64 单文件）
bazel build //devtools/python/cli:devtools

# 编译并安装 APK 到已连接设备（支持 --release、--splits 与 --features=...）
bazel run --config=local //tests/device -- install --serial <序列号>

# 在真机重新采集 Baseline / Startup Profile
bazel run --config=local //tests/device -- baseline-profile --serial <序列号>

# 经 Gradle IDE 桥接同步、校验插件或委托 Bazel 出包
./gradlew -p tools/gradle-bridge check
./gradlew help -Pbazel.ide.sync=true
./gradlew :app:base:assembleDebug
./gradlew :app:base:bundleRelease
```

统一质量门（`bazel test --build_tests_only //...`）与格式化命令见[质量检查](quality.md)，设备测试入口见[测试索引](../testing/overview.md#测试层次)，运行与设备准备见[运行指南](../guide/running.md#1-环境与安装)。`cmd package compile -m speed -f com.github.asl.rosetta` 请求系统预编译字节码（dexopt），实际状态受 ROM 与 `debuggable` 影响，性能报告须如实记录。

### 关键产物固定位置

开启 `--remote_download_outputs=minimal` 时，直接 `bazel build` 需加 `--remote_download_outputs=toplevel` 才会把顶层包拉回 `bazel-bin/`；使用 `//app:export*` 或 Gradle 任务会自动下载并导出至 `build/outputs/`：

| 产物 | `bazel build` 固定路径 | `//app:export*` 与 Gradle/AS 路径 |
|---|---|---|
| Debug / Release 单包 APK | `bazel-bin/app/outputs/apk/{debug,release}/rosetta-{debug,release}.apk` | `build/outputs/apk/{debug,release}/rosetta-{debug,release}.apk` |
| Debug / Release Split APKs | `bazel-bin/app/outputs/apk/{debug,release}/splits/rosetta-{debug,release}-{base,split-*}.apk` | — |
| AndroidTest APK | `bazel-bin/app/outputs/apk/androidTest/debug/rosetta-androidTest.apk` | `build/outputs/apk/androidTest/debug/rosetta-androidTest.apk` |
| Debug / Release AAB（14 模块） | `bazel-bin/app/outputs/bundle/{debug,release}/rosetta-{debug,release}.aab` | `build/outputs/bundle/{debug,release}/rosetta-{debug,release}.aab` |
| Benchmark APK | `bazel-bin/app/benchmark/outputs/apk/release/benchmark-release.apk` | — |
| 宿主 CLI（Fat APE） | `bazel-bin/devtools/python/cli/devtools` | — |

---

## Android Studio 根目录开箱接入（`tools/gradle-bridge/`）

直接用 Android Studio 打开仓库根目录即可开发，零子模块 `build.gradle.kts`：

- **自包含 Bazel 引导**：按 `bazel.bin`/`BAZEL_BIN`/`local.properties` → 本机匹配 `.bazelversion` 的 `bazel`/`bazelisk` 顺序查找，缺失时自动下载并校验 `.sha256` 至 `~/.gradle/bazel-toolchains/`。
- **自动发现与生成源码**：Gradle Sync 经 `bazel query` 发现 `//...` 下的 Kotlin/Android 目标，经 `//bazel/ide:project_info.bzl` Aspect 将 AIDL/KSP2/Hilt/Room/Proto/GoBind/UniFFI 生成源码展开至 `.ide/generated/`；`BazelIdeSync.toGradlePath` 保留 `:app:base`，其余 64 个库模块统一映射为单层扁平逻辑路径（如 `:framework-foundation-core`）并显式绑定 `projectDir` 与唯一 `.ide/build/<subDir>`，强制校验全局路径唯一性，同时排除 `bazel-*` 防重索引。
- **100% Bazel 出包、本地重签与 CI 守护**：`assemble{Debug,Release,DebugAndroidTest}` 与 `bundle{Debug,Release}` 委托 Bazel 构建并硬链镜像至 `build/outputs/`；签名向导仅在本地重签，不向 Bazel/RBE 缓存泄露私钥。CI 每次运行均端到端执行 `./gradlew -p tools/gradle-bridge check`、`./gradlew help -Pbazel.ide.sync=true` 与 `:app:base:assembleDebug`（及全变体 `--dry-run`），防止目录结构或构建规则改动击穿 Android Studio Sync。

---

## 发布构建与 16 KiB 对齐

| 产物 | Debug（`//app:rosetta_debug`） | Release（`//app:rosetta_release`） |
|---|---|---|
| DEX 与优化 | 分布式 per-JAR D8（RBE 并行）；原生构建过渡收敛至 `native_libs` 边界，Kotlin/Java/KSP2/Hilt/AAPT2 跨 Debug/Release/AAB 共享唯一配置 | `//bazel/rules:dex_r8.bzl` 全程序 R8 + `profgen` 生成 `baseline.prof{,m}`；直连 `base_binary` `.ap_` 跳过上游冗余 D8/zipalign/首签；分包 Release 仅对含代码/资源的分包经 R8 `--feature` 编译（3 驱动分包为 `hasCode="false"` 纯原生分包） |
| Go 原生库（`engine` / `sentry` / `webui`） | `fastbuild`，保留调试信息 | `opt`（`android_arm64_api29_opt`，日常继承 `--nostamp`，发版按需显式传 `--stamp`），Go linker `-s -w` |
| 10 个自研宿主 Rust `.so` | `fastbuild` + Rust `-Copt-level=2` | `opt`（`-Copt-level=3`，保留 UniFFI 符号供绑定解析） |
| `libgfxstream_backend.so` | `opt` + `-Wl,-z,max-page-size=16384` | `opt` + `-Wl,-z,max-page-size=16384` |
| 其余第三方 C/C++ `.so` | `fastbuild` + `-Wl,-z,max-page-size=16384` | `opt` + `-Wl,-z,max-page-size=16384` |

### `lib/arm64-v8a/` 原生库清单（单体包 48 个 / 含可选分包共 65 个）

全部 `.so` 按 Android ARM64 API 29 构建并通过 16 KiB `PT_LOAD` 对齐、零 `DF_STATIC_TLS` 与 API 29 符号审计，规则见[二进制与 APK/AAB 审计](quality.md#二进制apkaab-与依赖审计)；4 KiB / 16 KiB 宿主页运行机制见[子页虚拟化](../subsystems/execution/subpage-virtualization.md)。

| 分发模块（Split） | 数量 | 包含的 `.so` 产物 |
|---|---:|---|
| **`base`** | 12 + 3 | 仓库/NDK：`libasl.sentry.so`、`libasl.executor.so`、`libasl.engine.so`、`libasl.webui.so`、`libasl.foundation.jni.so`、`libc++_shared.so`、`libmimalloc.so`、`libzstd.so`、`libyuv.so`、`libsqliteJni.so`、`libasl.erofs.core.so`、`libasl.erofs.fonts.so`；AAR JNI：`libjnidispatch.so`、`libandroidx.graphics.path.so`、`libdatastore_shared_counter.so` |
| **`split_graphics`** | 8 | `libasl.graphics.so`、`libasl.graphics.client.so`、`libgfxstream_backend.so`、`libadrenotools.so`、`libhook_impl.so`、`liblinkernsbypass.so`、`libmain_hook.so`、`libasl.erofs.features.graphics.so`（另含独立 `res/`，包 ID `0x81`） |
| **`split_graphics_turnip`**（仅 Split/AAB） | 1 | `libvulkan_freedreno.so`（Adreno 6xx/7xx/8xx，零落盘 `apk!/lib/arm64-v8a/` 直映） |
| **`split_graphics_panvk`**（仅 Split/AAB） | 2 | `libvulkan_panfrost.so`、`libvulkan_panfrost_bifrost.so`（Arm Mali PanVK，零落盘 `apk!/lib/arm64-v8a/` 直映） |
| **`split_graphics_radv`**（仅 Split/AAB） | 1 | `libvulkan_radeon.so`（Samsung Exynos Xclipse，零落盘 `apk!/lib/arm64-v8a/` 直映） |
| **`split_audio`** | 9 | `libasl.audio.so`、`liboboe.so`、`libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`libprotocol-native.so`、`libsndfile.so`、`libspeexdsp.so`、`libasl.erofs.features.audio.so` |
| **`split_codec`** | 2 | `libasl.codec.so`、`libasl.erofs.features.codec.so` |
| **`split_camera`** | 1 + 2 | 仓库：`libasl.camera.so`；CameraX AAR：`libimage_processing_util_jni.so`、`libsurface_util_jni.so` |
| **`split_bluetooth`** | 2 | `libasl.bluetooth.so`、`libbluez_shared.so` |
| **`split_tpm`** | 3 | `libasl.tpm.so`、`libtpms.so`、`libcrypto.so` |
| **`split_inference`** | 2 + 4 | 仓库：`libasl.inference.so`、`libasl.erofs.features.inference.so`；Maven AAR：`libonnxruntime.so`、`libbytehook.so`、`libshadowhook.so`、`libshadowhook_nothing.so` |
| **`split_inference_qnn`**（仅 Split/AAB） | 11 | `libonnxruntime_providers_qnn.so`、`libQnn{Htp,HtpPrepare,System}.so` 与 7 个 `libQnnHtpV{68,69,73,75,79,81,85}Stub.so`；附 `assets/inference/qnn/skel.tar.zst`（经 ByteHook + `memfd` 零落盘流式解压） |
| **`split_inference_neuropilot`**（仅 Split/AAB） | 2 | `libonnxruntime_providers_neuropilot.so`、`libneuron_op_capability.so` |
| **`split_devtools`** | 0 | 纯 Kotlin（`DevToolsProvider`）、独立 `res/`（包 ID `0x80`）与 `assets/host/devtools` Fat APE |

`debuggable` 显著影响 ART 与 Employee 出生成本；报告性能时须注明变体与 dexopt 状态，当前已测范围见[执行成本 — 覆盖缺口](../results/shim.md#覆盖缺口)。

---

## 零落盘生成物与贡献许可

全部代码生成物与资产仅写入 Bazel 输出树（或被忽略的 `.ide/` 与 `build/outputs/`），绝不落盘至源码目录或子模块：

- **Go**：Protobuf、`abi_generated.go`、`*_state_autogen.go` 与双 Action `gobind` 产物（`ir.pb`、纯 C ABI 胶水与 KotlinPoet `.srcjar`）。
- **Kotlin / Android**：Protobuf、AIDL、KSP2（Room、AutoService、Startup）、Bazel `//bazel/rules:process_manifest.bzl`（512 槽位清单与常量）、Hilt 2.61 组件、UniFFI 绑定与启动页位图。
- **Rust / TypeScript / Python**：`prost`、`hosted_arm64.rs`、`bindgen`/`cbindgen`、`ts_proto_library`、`assets/grpcjsb/bootstrap.js`、`assets/webui/`、grpclib 桩与 Fat APE。
- **干净构建不变量**：连续两次执行 `bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release`，第二次不重做未变更动作，工作树与全部子模块保持干净。

提交规范与协作规则见 [AGENTS.md](../../AGENTS.md)。本仓库以 [AGPL-3.0](../../LICENSE) 发布，并附带面向未修改厂商加速库的 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION)。版本升级不提供数据迁移，卸载重装从空数据开始。
