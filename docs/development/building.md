# 构建

[文档目录](../README.md) · [质量检查](quality.md) · [第三方依赖](third-party.md) · [上游测试](../testing/upstream-tests.md) · [术语表](../guide/glossary.md)

**本仓库采用全仓库单一 Bazel（Bzlmod + BuildBuddy RBE）构建：仓库根的 Bazel 直接构建全部跨平台原生与客体产物、Kotlin/KSP2/Room/Hilt/Android Lint/Detekt/ktlint/D8/R8/Baseline Profile 与最终 APK，各业务模块无手工 `build.gradle.kts`。** 仓库根提供极薄的 Gradle IDE 桥接壳（`settings.gradle.kts` + `tools/gradle-bridge/`）：直接用 Android Studio 打开仓库根目录即可开箱同步全部模块（无本机 Bazel 时自动按 `.bazelversion` 下载并校验 SHA-256），且在 AS 中点击 Run/Debug 实际 100% 由 Bazel 编译出包；宿主命令行 `devtools` 由 Bazel 独立构建为跨平台 Fat APE，连接设备使用。

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| Bazel / Bazelisk | [.bazelversion](../../.bazelversion) 固定（`9.4.0`） | 仓库根统一构建引擎；由 Bzlmod（含 Bazel 9 `facts` 锁文件）自动拉取并锁定 Go（根 `go.mod`）、Rust（根 `Cargo.toml`）、Kotlin、Node.js 与 `aspect_rules_js`/`aspect_rules_esbuild`/`aspect_rules_ts`（根 `pnpm-lock.yaml` 与 `@arcane_npm`）、`rules_oci`、Cosmopolitan Python（`devtools/python/cli`）、`protoc` 等全部宿主与交叉工具链；通过 Android Studio 打开仓库根时，若本机未安装匹配版本会由 `tools/gradle-bridge` 自动从官方 Releases 下载并校验 SHA-256 |
| JDK | 启动 `./gradlew` 需要 17 及以上 | Gradle daemon 固定用 JDK 25（[gradle-daemon-jvm.properties](../../gradle/gradle-daemon-jvm.properties)），本机没有时自动下载；Bazel 编译使用自带远端/本地 JDK |
| Android SDK / NDK | 以 [bazel/toolchains/android_versions.bzl](../../bazel/toolchains/android_versions.bzl) 为准 | `ANDROID_COMPILE_SDK`、`ANDROID_TARGET_SDK`、`ANDROID_MIN_SDK`、`ANDROID_NDK_VERSION`、`ANDROID_BUILD_TOOLS_VERSION` 与 Kotlin/KSP/Hilt/AGP/gRPC/JNA（`5.19.1`）/ktlint 版本的唯一声明点；Bazel 通过 `@ndk_tools` 与 `@android_sdk_tools` 直接读取该文件并复用 NDK 内置 LLVM/Clang/LLD、`libclang` 与 `clang-format`（全仓零 CMake/Ninja 依赖；宿主 Python 统一由 `rules_python` 封闭 CPython 3.14 提供，`cosmo-python` 专供 `devtools` Fat APE） |

### BuildBuddy RBE 远端执行

[.bazelrc](../../.bazelrc) 提供**本地构建（默认）**、**BuildBuddy RBE（`--config=rbe`）**、**RBE 远程编译本地运行（`--config=rbe_run`）** 与 **强制本地运行（`--config=local`）** 四种模式：

| 模式 | 触发方式 | 说明 |
|---|---|---|
| 本地构建（默认） | 无需任何配置 | 克隆仓库即可开箱运行 `bazel test //...` 与 `bazel build //app:rosetta_debug`，使用 `//bazel/platforms:local` 约束与本机 SDK/NDK，**不下载**任何 Linux RBE 工具链或远端镜像 |
| BuildBuddy RBE | `--config=rbe`（或写入 `.bazelrc.user`） | 跨平台支持 **macOS / Linux / Windows** 任意宿主，通过 [bazel/platforms/BUILD.bazel](../../bazel/platforms/BUILD.bazel) 的 `rbe_linux_x86_64`（固定 `gcr.io/flame-public/rbe-ubuntu24-04@sha256:...` 镜像摘要）与 [bazel/toolchains/rbe/BUILD.bazel](../../bazel/toolchains/rbe/BUILD.bazel) 的 Bazel 9 原生 GCC 13 / Python 3.12 工具链以 `--jobs=80` 远端执行（含 Go/Rust/C++/Python/Kotlin/KSP2/Hilt/Android Lint/D8/R8/APK 与 AAB 打包），同时开启 `--experimental_platform_in_output_dir`、压缩远端缓存与 BES 面板；**无需本机安装 Android SDK/NDK**（`@ndk_tools` 与 `@android_sdk_tools` 完全惰性，RBE 仅拉取瘦身后的 `@ndk_tools_linux_x86_64` 与 `@android_sdk_linux_x86_64`），不同宿主 OS 与 CI 共享同一份远端缓存 |
| RBE 编译 + 本地运行 | `--config=rbe_run` | 在 RBE 远端交叉编译当前宿主可运行工具（`//tests/device`、`//devtools/python/cli:devtools`）并仅下载顶层产物到本机执行，避免开启 RBE 时为 `bazel run` 回退本地重编译 |
| 本地执行覆盖 | `--config=local` | 关闭远端执行、远端缓存与 BES 上报，当 `.bazelrc.user` 全局开启 `--config=rbe` 时用于仅限本机执行的命令（`//bazel/lint:format`、`//tests/device`）或离线构建 |

本机 BuildBuddy 凭证统一配置在仓库根的 `.bazelrc.user`（已在 [.gitignore](../../.gitignore) 中忽略，不会随 Git 提交）：

```text
build --config=rbe
build --remote_download_minimal
build:rbe --remote_header=x-buildbuddy-api-key=<你的 API Key>
build:rbe --bes_header=x-buildbuddy-api-key=<你的 API Key>
```

- **GitHub Actions CI**：在仓库 **Settings → Secrets and variables → Actions** 中配置 `BUILDBUDDY_API_KEY` Secret 后，CI 会动态生成 `chmod 600` 的临时 `.bazelrc.user` 启用 RBE；外部 fork PR 或未配置密钥时自动回退为本地执行，详见[质量检查 — CI 流程](quality.md#ci-流程)。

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
# 产物自动落在固定的 bazel-bin/app/outputs/{apk,bundle}/...（无 ST-* 哈希目录）
bazel build //app:rosetta_debug //app:rosetta_debug_splits //app:rosetta_debug_aab
bazel build //app:rosetta_release //app:rosetta_release_splits //app:rosetta_release_aab
bazel build //app:rosetta_debug_base //app:rosetta_debug_split_display
bazel build //app:rosetta_android_test //app/benchmark:benchmark_apk

# 一键构建并导出到可见的仓库根 build/outputs/{apk,bundle}/...（同时兼容本地与 RBE）
bazel run //app:export_debug
bazel run //app:export_release
bazel run //app:export

# 编译并直接安装 Debug / Release APK 到设备（已支持 --splits 与 --features=... 走 adb install-multiple）
bazel run --config=local //tests/device -- install
bazel run --config=local //tests/device -- install --release --serial <序列号>

# 在已连接的 arm64 真机上重新生成 Baseline / Startup Profile
bazel run --config=local //tests/device -- baseline-profile --serial <序列号>

# 在 Android Studio 打开仓库根目录即可开箱同步与一键运行，也可从终端强制刷新 IDE 同步缓存：
./gradlew bazelSync
./gradlew :app:base:assembleDebug     # 零 Gradle 编译，100% 委托 Bazel 构建 //app:rosetta_debug
./gradlew :app:base:bundleDebug       # 零 Gradle 编译，100% 委托 Bazel 构建 //app:rosetta_debug_aab

# 宿主命令行（单一跨平台 x86_64 + aarch64 Fat APE；开启 RBE 时推荐 --config=rbe_run 避免本地重编译）
bazel run --config=rbe_run //devtools/python/cli:devtools -- docker
bazel build //devtools/python/cli:devtools

# 设备测试、上游 baseline 与 Box64 验收（本地可用 --config=local，开启 RBE 时可用 --config=rbe_run 远端编译）
bazel run --config=local //tests/device -- upstream --serial <序列号>
bazel run --config=local //tests/device -- box64 --serial <序列号>
bazel run --config=local //tests/device -- --help
```

提交前统一质量门（`bazel test --build_tests_only //...`）与全仓格式化命令（`bazel run --config=local //bazel/lint:format`）见[质量检查](quality.md)，设备测试见[测试](../testing/overview.md#测试层次)，安装与设备准备见[运行指南](../guide/running.md#1-环境与安装)。`cmd package compile -m speed -f` 是请求 Android 提前编译应用字节码（dexopt）；实际编译状态受 ROM 与 debuggable 属性影响，测量时应记录状态，不假定每次请求都有同样效果。

### 关键产物固定位置

`pack_apk` 与 `pack_aab` 将最终包暴露在顶层配置树下的固定路径（不再落入带随机哈希的 `bazel-out/*-ST-*/` 目录），Gradle/Android Studio 与 `bazel run //app:export*` 则同步落盘到被 Git 与 Bazel 忽略的仓库根 `build/outputs/`，两处相对目录结构完全一致：

| 产物 | `bazel build` 固定路径 | Gradle / AS 与 `bazel run //app:export*` 固定路径 |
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

开启 `--config=rbe` 且 `.bazelrc.user` 配有 `--remote_download_minimal` 时，直接 `bazel build` 需附加 `--remote_download_toplevel` 才会把顶层 APK/AAB 拉回本地 `bazel-bin/`；使用 `bazel run //app:export*` 或 Gradle 任务则会自动下载并导出到 `build/outputs/`。

## Android Studio 根目录开箱接入（`tools/gradle-bridge/`）

仓库直接用 Android Studio 打开根目录即可使用，**各业务子模块不维护任何 `build.gradle.kts`**。根目录仅保留极薄的 Gradle Wrapper 与 [settings.gradle.kts](../../settings.gradle.kts)（应用通用插件 `id("build.bazel.ide")`，实现位于 `tools/gradle-bridge/`）：

1. **自包含 Bazel 引导**：按 `bazel.bin` / `BAZEL_BIN` / `local.properties` → 本机 `bazelisk` 或与 `.bazelversion` 匹配的 `bazel`（支持 `PATH`、Homebrew、WinGet、Scoop、登录 Shell）的顺序查找；若缺失（或 `bazel.toolchain.mode=download`），自动从 GitHub Releases 下载对应平台的官方二进制与 `.sha256`，校验通过后缓存到 `~/.gradle/bazel-toolchains/`，并自动注入 NDK 内置 `python3` 与 `ANDROID_HOME`/`ANDROID_NDK_HOME`。
2. **自动发现、跨模块与三方库源码跳转**：Gradle Sync 时先通过 `bazel query` 自动发现 `ideTargetScopes`（默认 `//...`）下的全部 Kotlin/Java/Android 源码目标与 Hilt 组件（零手工目标清单，可通过 `no-ide` / `manual` tag 按目标排除），再运行通用 Bazel Aspect（`//bazel/ide:project_info.bzl`），将 AIDL/KSP2/Hilt/Room/Proto/GoBind/UniFFI 的 `.srcjar` 与生成资源展开至被忽略的 `.ide/generated/`；在内存中动态 `include` 全仓库全部 Kotlin/Android 模块（含 `tools/*` 与 `tests/*`，并自动保留 `mockable_android_jar`、`detekt_runtime` / `detekt_analysis` 等非源码预构建 JAR）、建立模块间 `project(":...")` 依赖并按 `maven_coordinates`（`isTransitive = false`）映射全部三方 Maven 依赖（支持原生关联 `-sources.jar` 跳转源码）；同时将 Gradle 输出重定向到 `.ide/build/`，并在根项目（`:`）应用 Gradle 内置 `idea` 插件排除 `bazel-*` 及临时构建目录，避免 Bazel 写出产物时触发 AS 反复重索引。
3. **100% Bazel 编译与原生安装调试 / 签名出包**：插件通过 AGP 9 `SingleArtifact.APK` 替换与 Bundle 任务改接，将 `:app:base:assembleDebug`、`:app:base:assembleRelease`、`:app:base:assembleDebugAndroidTest` 及 `:app:base:bundleDebug`、`:app:base:bundleRelease` 完整委托给 `BazelBuildApkTask` / `BazelBuildBundleTask`（零 Gradle Kotlin/D8/R8/AAPT2 执行），并写入标准 `output-metadata.json` 与 `redirect.txt`，同时将最终 APK/AAB 零拷贝硬链镜像至仓库根可见的 `build/outputs/{apk,bundle}/...`。在 Android Studio 中直接点击 **Run ▶**、**Debug 🐞**、**Build APKs / App Bundles**、**Generate Signed App Bundle or APK**（自动读取向导注入的 `android.injected.signing.*` 与 `android.injected.apk.location` 在本地重签并导出，不将私钥传入 Bazel/RBE 缓存）或运行单测与 AndroidTest，全部体验与原生 Gradle 工程保持一致。

## 构建架构与边界

```mermaid
flowchart TB
    subgraph Contracts["1. 契约层（contracts/）"]
        Proto["contracts/proto<br/>:hosted_jvm · :devtools_jvm · :hosted_go · :gobind_ir_* · Python · Rust"]
        Parcel["contracts/parcel/{process,hosted,display}<br/>3 套 Android 跨进程 Parcel 契约"]
        Dbus["contracts/dbus<br/>5 套 P2P D-Bus 控制面契约"]
        Abi["contracts/aidl/executor · contracts/abi/{go,rust}/*<br/>AIDL 与 5 套跨组件二进制/线协议 ABI"]
    end
    subgraph CoreNative["2. 核心内核、引擎、DBT 与扩展原生层"]
        Engine["runtime/engine/go<br/>rules_go · gobind_native_library<br/>libasl.engine.so"]
        Sentry["runtime/sentry/go<br/>rules_go · stateify · gobind_native_library<br/>libasl.sentry.so"]
        Shim["runtime/executor/rust<br/>hosted-abi · rules_rust · UniFFI<br/>libasl.executor.so"]
        ExtNative["runtime/{audio,bluetooth,camera,codec,display,tpm}/rust<br/>PulseAudio · Oboe · BlueZ LGPL · KMS/Kumquat/gfxstream<br/>AMediaCodec · CameraX · libtpms"]
        Proto & Abi --> Engine & Sentry
        Dbus --> Sentry & ExtNative
        Abi --> Shim
        Proto --> Shim
        Proto & Abi --> ExtNative
    end
    subgraph Payloads["3. 客体载荷、UI 镜像与宿主 CLI"]
        GuestPkg["guest/{audio,codec,glibc,graphics,inference,init,xta64}<br/>core.erofs + features/{display,codec,audio,inference}.erofs"]
        ExtraPkg["app/arcane（ui-image.tar）<br/>devtools/python/cli（Cosmo Python Fat APE）"]
        Abi --> GuestPkg
        Proto --> ExtraPkg
    end
    subgraph AndroidPack["4. Android 框架、KSP/Hilt 与 APK/Split/AAB 打包"]
        Codegen["tools/{ksp2-bridge,hilt-bridge}<br/>Startup · Employee 512 槽 · Room · Hilt（含 Split 桥接）· FGS 合并"]
        Adapters["framework/*（含 framework/hilt）+ app/{devtools,display} + runtime/*/kotlin<br/>+ runtime/display/kotlin/client + devtools/kotlin"]
        App["pack_apk · 10× pack_feature_split · 11 模块 pack_aab<br/>//app:rosetta_{debug,release}{,_base,_splits,_aab}（D8/R8 + profgen）"]
        Proto & Engine & Sentry & Shim & ExtNative & Codegen --> Adapters
        Adapters & GuestPkg & ExtraPkg --> App
    end
```

### 顶层构建面

| 领域 | 目录 / 目标 | 说明 |
|---|---|---|
| 契约 | `contracts/{proto,aidl,parcel,dbus,abi}/` | 跨语言 Protobuf（`//contracts/proto:{hosted_jvm,devtools_jvm,hosted_go,grpcjsb_jvm,grpcjsb_ts,dashboard_jvm,dashboard_ts,dashboard_display_jvm,dashboard_display_ts}`、Python 与 Rust 同源生成，及独立于 `:all_protos` 的通用 `gobind` IR `//contracts/proto:{gobind_ir_go,gobind_ir_java}`）、NDK Binder `aidl/executor`、3 套 Android 跨进程 Parcel 契约（`process`/`hosted`/`display`）、5 套 P2P D-Bus 控制面契约与全仓 5 套跨组件二进制/线协议 ABI（`abi/go/{hosted,netring}`、`abi/rust/{input,kms,shim}`） |
| 应用与基准 | `app/`、`app/{base,devtools,display,arcane,artwork,benchmark}/` | `app/base` 应用壳、`app/devtools`（`split_devtools` 轻量桥接）、`app/display`（`split_display` 显示界面，经 `hilt_feature_bridge` 接入 `base` Hilt）、内置 [Arcane 原生 Bazel 目标](forks.md#arcane-构建) `linux/arm64` OCI 镜像（`app/arcane`）、视觉设计源文件（`app/artwork`）、启动页位图派生（`//app/base:splash_portraits`）、纯清单权限/FGS/厂商公开库聚合（`feature_permissions`、`feature_native_libs`、`merged_fgs_manifest`）、Baseline/Startup Profile、单包/`base` + 10 Split APK/11 模块 AAB 打包及全矩阵审计门禁 |
| 通用框架与外部绑定 | `framework/{binder,dbus,decorfs,foundation,gobind,grpcjsb,hilt,media,ndk,netstack,process,startup}/`、`bindings/{adrenotools,bluez,game-activity,libtpms,libyuv,mimalloc,oboe,pulseaudio,zstd}/` | 跨语言基础底座（`foundation/{go,kotlin,rust/{core,jni}}`：Android 底座含 `.split` 双路 `ApkServiceLoader`、`libasl.foundation.jni.so`、`.os` `SystemCleaner`/`ProcessContext` 与 JNA NDK 互操作；Go `logcat` 含 `stdioinit` 与 `proctitle`；零依赖 Rust `asl_foundation`）、跨 Split 全组件 Hilt 桥接运行时（`hilt`）、WebView gRPC 框架（`grpcjsb/{kotlin,ts}`）、协程 Binder RPC、全 APK 唯一纯 Kotlin JNA Go 绑定运行时（`gobind/{go,kotlin}`）、中立 Go 基础设施（`decorfs`/`netstack`）、P2P D-Bus（`dbus`）、NDK 兼容层（`ndk`）、跨进程媒体原语（`media`）、并发启动 DAG、512 槽多进程框架，以及 `bindings/` 下独立 16 KB 对齐第三方原生库封装（含 `libbluez_shared`/`libtpms`/`libcrypto`） |
| 容器内核域 | `runtime/sentry/{go,kotlin}/` | Go gVisor 内核与薄 `fsimpl/decorfs`（`libasl.sentry.so`）与 Kotlin `SentryRole`（消费 `:sentry_gobind`、`//framework/container/kotlin:{driver,control}` 与 `//framework/gobind/kotlin`） |
| DBT 执行端域 | `runtime/executor/{kotlin,rust}/` | Rust DBT 执行端（Cargo crate `shim`，`libasl.executor.so` 与 UniFFI 绑定）与 Kotlin `ExecutorRole` |
| 容器引擎（可选） | `runtime/engine/{go,kotlin}/` | Go 容器引擎（`libasl.engine.so`，dockerd + embedded containerd + BuildKit + 扁平网桥，消费 `//framework/container/go/mountspec`）与 Kotlin `EngineRole` / 纯薄 `:api` `EngineControl`（消费 `:engine_gobind`、`//framework/gobind/kotlin` 与 `//framework/container/kotlin:{driver,control}`） |
| 显示、媒体与外设扩展 | `runtime/{display,audio,codec,camera,bluetooth,tpm}/` | 服务端 `DisplayRole`（`libasl.display.so`/`libgfxstream_backend.so`）与独立前台显示客户端层 `runtime/display/{kotlin,rust}/client`（`libasl.display.client.so`）；独立音视频/摄像头角色 `AudioRole`/`CodecRole`/`CameraRole`（`libasl.{audio,codec,camera}.so`）；蓝牙 `BluetoothRole`（`libasl.bluetooth.so` + `libbluez_shared.so`）与虚拟 TPM `TpmRole`（`libasl.tpm.so`） |
| 客体载荷 | `guest/{audio,codec,glibc,graphics,inference,init,xta64}/` | 打包为 `core.erofs`（`opt/{glibc,init,xta64}`）与 4 张独立 16 KiB 特征镜像 `features/{audio,codec,display,inference}.erofs` 的客体只读载荷（音频配置、独立 `guest/codec/vaapi`、私有 glibc、图形栈、推理客体上下文指南、静态 `tini` 与 `xta64` `boot`） |
| 开发者工具（可选） | `devtools/{kotlin,python/{common,cli}}/` | 宿主共享传输底座（`devtools/python/common`，`adb_sync` 原生支持多 APK Split 哈希与 `install-multiple`）、跨平台双架构 Cosmopolitan Python + 根 `uv` Workspace Fat APE CLI（`assets/host/devtools`）与 `:boss` 进程 `DevToolsProvider` 接入层（归属可选 `split_devtools`，全量单包一并聚合） |
| 构建规则与工具 | `bazel/`、`tools/`、`tests/` | 通用 Starlark 规则与工具链（`bazel/`，含 `apk_pack.bzl` 的 `pack_feature_split`/多模块 `pack_aab`、`hilt.bzl` 的 `hilt_feature_bridge` 与 `apk_audit.bzl`/`{apk,aab}_audit.py` Split/AAB 审计）；离线代码生成/打包/IDE 桥接与设备总控（`tools/{apk-packer,hilt-bridge,device,...}`）及独立测试/冒烟/基准套件（含 `tests/hilt`、`tests/split-smoke`） |

## 发布构建与 16 KB 对齐

| 产物 | Debug（`//app:rosetta_debug`） | Release（`//app:rosetta_release`） |
|---|---|---|
| DEX 与优化 | `rules_android` 分布式 per-JAR D8（RBE 并行） | `//bazel/rules:dex_r8.bzl` 全程序 R8（RBE 8 线程）+ `profgen` 生成 `assets/dexopt/baseline.prof{,m}`（分包 Release 经 R8 `--feature` 联合闭世界编译 `base` 与全部 10 个 Split 并共享 `link_feature_resources` 产出的分包 `R.jar`） |
| `libasl.engine.so`、`libasl.sentry.so` | `fastbuild`，保留调试信息 | `opt` + `--stamp`，Go linker `-s -w` |
| 9 个自研宿主 Rust `.so`（`libasl.{foundation.jni,core.shim,audio,bluetooth,camera,codec,display,display.client,tpm}.so`） | `fastbuild` + Rust `-Copt-level=2` | `opt`（`rules_rust` 默认 `-Copt-level=3`，保留 UniFFI 符号表供 `uniffi-bindgen` 解析） |
| `libgfxstream_backend.so` | `opt`（经 `android_gfxstream_so` 独立切优化）+ `-Wl,-z,max-page-size=16384` | `opt` + `-Wl,-z,max-page-size=16384` |
| 其余第三方 C/C++ `.so`（PulseAudio / Oboe / BlueZ LGPL / mimalloc / zstd / libyuv / adrenotools / libtpms / OpenSSL） | `fastbuild` + `-Wl,-z,max-page-size=16384` | `opt` + `-Wl,-z,max-page-size=16384` |

### APK / Split `lib/arm64-v8a/` 原生库清单（单体包 37 个 / 含可选高通与联发科厂商分包共 50 个）

全部 `.so` 按 Android arm64 API 29 构建，经 `android_elf_audit` 校验 `PT_LOAD` 16 KB 页对齐（`p_align >= 0x4000`）、`DT_SONAME`（上游无 SONAME 的 `dlopen` 插件如 `libonnxruntime_providers_qnn.so` 显式豁免）与零超 API 29 符号，并由 `//app:rosetta_*_audit_test` 审计 `base` / 10 Split APK / 单包 APK / 11 模块 AAB 的 16 KB `zipalign`、v3 签名、无压缩 16 KiB EROFS（`core.erofs`、`fonts.erofs` 与 `features/*.erofs`）与 `skel.tar.zst`（`ZIP_STORED`）、`assets/grpcjsb/bootstrap.js`、`assets/dashboard/shell_bridge.js`、`bundletool validate` + `bundletool build-apks`、512 `:employee`、各类 SPI、聚合 FGS 清单、`baseline.prof{,m}` 与单体包禁止专有厂商库门禁：

| 归属模块（Split） | 数量 | 包含的 `.so` 产物 |
|---|---:|---|
| **`base`**（核心、引擎与共用基础库） | 8 | `libasl.sentry.so`、`libasl.executor.so`、`libasl.engine.so`、`libasl.foundation.jni.so`、`libc++_shared.so`、`libmimalloc.so`、`libzstd.so`、`libyuv.so`（被 `display`/`codec`/`camera` 三方共用） |
| **`split_display`**（显示服务端与客户端） | 7 | `libasl.display.so`、`libasl.display.client.so`、`libgfxstream_backend.so`、`libadrenotools.so`、`libhook_impl.so`、`liblinkernsbypass.so`、`libmain_hook.so`（另含独立分包 `res/`，包 ID `0x81`） |
| **`split_audio`**（音频） | 8 | `libasl.audio.so`、`liboboe.so`、`libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`libprotocol-native.so`、`libsndfile.so`、`libspeexdsp.so` |
| **`split_codec`**（硬件视频编解码） | 1 | `libasl.codec.so` |
| **`split_camera`**（摄像头） | 1 + 2 | 仓库构建：`libasl.camera.so`；CameraX 1.7.0 AAR 保留：`libimage_processing_util_jni.so`、`libsurface_util_jni.so` |
| **`split_bluetooth`**（虚拟蓝牙） | 2 | `libasl.bluetooth.so`、`libbluez_shared.so` |
| **`split_tpm`**（虚拟 TPM 2.0） | 3 | `libasl.tpm.so`、`libtpms.so`、`libcrypto.so` |
| **`split_inference`**（宿主加速推理基础包） | 1 + 1 | 仓库构建：`libasl.inference.so`；Maven `onnxruntime-android:1.32.0`：`libonnxruntime.so` |
| **`split_inference_qnn`**（高通 QNN HTP 厂商包，仅 Split/AAB，不进单体包） | 11 | `libonnxruntime_providers_qnn.so`（2.9.0）、`libQnn{Htp,HtpPrepare,System}.so` 与 7 个 `libQnnHtpV{68,69,73,75,79,81,85}Stub.so`（2.53.0）；另附 7 个 Hexagon ELF32 Skel 固实压缩包 `assets/inference/qnn/skel.tar.zst`（16.91 MiB，`ZstdBundle` SPI 按需原子解包与卸载孤儿回收） |
| **`split_inference_neuropilot`**（联发科 NeuroPilot 厂商包，仅 Split/AAB，不进单体包） | 2 | `libonnxruntime_providers_neuropilot.so` 与 `libneuron_op_capability.so`（官方 `onnxruntime-ep-neuropilot` v0.4.0 预编译双 `.so`） |
| **`split_devtools`**（开发者工具） | 0 | 纯 Kotlin（`DevToolsProvider` / `grpc-okhttp`）、独立分包 `res/`（包 ID `0x80`）与 `assets/host/devtools` Fat APE |

debuggable 会影响 Android 运行时和 Employee 出生成本。报告性能时必须注明 APK 变体和实际 dexopt 状态；当前已测范围见[性能结果](../results/shim.md#覆盖缺口)。16 KB ELF 对齐不表示支持 16 KB 宿主页，运行页大小限制见[运行指南](../guide/running.md#需要什么)。

## 零落盘生成物

所有代码生成物与打包资产都写入 Bazel 输出树（或被忽略的 `.ide/` 与仓库根 `build/outputs/`），不写入源码目录、不随源码提交：

- Go 协议绑定（`//contracts/proto:{hosted_go,gobind_ir_go}`）、`abi_generated.go`、`*_state_autogen.go` 与各 Go 角色双 Action `gobind` 产物（确定性 `ir.pb`、固定 2 文件纯 C ABI Go 胶水与 KotlinPoet 纯 Kotlin `.srcjar`）均在 Bazel 输出树内生成并直接参与 `rules_go` 与 `rules_kotlin` 编译。
- Kotlin/Java 的 Protobuf、AIDL、KSP2（Room、AutoService、Startup、512 Employee Service + Manifest）、Hilt 2.61 聚合与组件、UniFFI Kotlin 绑定与启动页位图均在 Bazel 输出树生成。
- Rust 的 `prost` 绑定、`hosted_arm64.rs`（`//tools/hosted-abi`）与 Box64 `bindgen`/`cbindgen` 绑定均在 Bazel 输出树生成。
- TypeScript Protobuf（`//bazel/rules:ts.bzl` `ts_proto_library`，经 `//tools/ts-proto:protoc_gen_ts` 与唯一 `@protobuf//:protoc`）、`@aspect_rules_esbuild` 打包的 `assets/grpcjsb/{bootstrap,shell_bridge}.js` 与注入 `@arcane` 沙箱的 `//app/arcane:grpcjsb_overlay` 均在 Bazel 输出树生成，不向 `3rdparty/arcane/` 写文件。
- `devtools/python/cli` 的 Python Protobuf/grpclib 桩（`*_pb2.py`、`*_pb2.pyi`、`*_grpc.py`）、版本模块、预编译 `.pyc` 与重打包 Fat APE 均在 Bazel 输出树生成。
- 连续两次运行 `bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_android_test //app/benchmark:benchmark_apk` 后，第二次不重做未变更动作，工作树与全部子模块保持 100% 干净。

## 参与贡献与许可

提交规范、范围与代码规则在 [AGENTS.md](../../AGENTS.md) 维护。改动架构、协议、构建链或依赖结构前先确认设计方案与边界（gVisor 最小修改、`contracts/abi/` 单源契约、进程模型由 Android 管理），实现过程中做定点验证，提交前运行统一质量门并同步相关文档。

本仓库代码以 [AGPL-3.0](../../LICENSE)（附带面向厂商硬件加速运行库的 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION)）发布，从 gVisor 等上游复制的文件保留原版权头，不引入与 AGPL-3.0 不兼容的依赖（如仅 GPL-2.0 代码）。版本升级不写跨版本数据迁移，卸载重装从空数据开始。
