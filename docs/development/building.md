# 构建

[文档目录](../README.md) · [质量检查](quality.md) · [第三方依赖](third-party.md) · [上游测试](../testing/upstream-tests.md) · [术语表](../guide/glossary.md)

**本仓库采用全仓库单一 Bazel（Bzlmod + BuildBuddy RBE）构建：仓库根的 Bazel 直接构建全部跨平台原生与客体产物、Kotlin/KSP2/Room/Hilt/Android Lint/Detekt/ktlint/D8/R8/Baseline Profile 与最终 APK，各业务模块无手工 `build.gradle.kts`。** 仓库根提供极薄的 Gradle IDE 桥接壳（`settings.gradle.kts` + `tools/gradle-bridge/`）：直接用 Android Studio 打开仓库根目录即可开箱同步全部模块（无本机 Bazel 时自动按 `.bazelversion` 下载并校验 SHA-256），且在 AS 中点击 Run/Debug 实际 100% 由 Bazel 编译出包；宿主命令行 `devtools` 由 Bazel 独立构建为跨平台 Fat APE，连接设备使用。

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| Bazel / Bazelisk | [.bazelversion](../../.bazelversion) 固定（`9.4.0`） | 仓库根统一构建引擎；由 Bzlmod（含 Bazel 9 `facts` 锁文件）自动拉取并锁定 Go、Rust、Kotlin、Node.js（`guest/arcane`）、Cosmopolitan Python（`devtools/cli`）、`protoc` 等全部宿主与交叉工具链；通过 Android Studio 打开仓库根时，若本机未安装匹配版本会由 `tools/gradle-bridge` 自动从官方 Releases 下载并校验 SHA-256 |
| JDK | 启动 `./gradlew` 需要 17 及以上 | Gradle daemon 固定用 JDK 25（[gradle-daemon-jvm.properties](../../gradle/gradle-daemon-jvm.properties)），本机没有时自动下载；Bazel 编译使用自带远端/本地 JDK |
| Android SDK / NDK | 以 [bazel/toolchains/android_versions.bzl](../../bazel/toolchains/android_versions.bzl) 为准 | `ANDROID_COMPILE_SDK`、`ANDROID_TARGET_SDK`、`ANDROID_MIN_SDK`、`ANDROID_NDK_VERSION`、`ANDROID_BUILD_TOOLS_VERSION` 与 Kotlin/KSP/Hilt/AGP/ktlint 版本的唯一声明点；Bazel 通过 `@ndk_tools` 与 `@android_sdk_tools` 直接读取该文件并复用 NDK 内置 LLVM/Clang/LLD、`libclang` 与 `clang-format`（全仓零 CMake/Ninja 依赖；宿主 Python 统一由 `rules_python` 封闭 CPython 3.14 提供，`cosmo-python` 专供 `devtools` Fat APE） |

### BuildBuddy RBE 远端执行

[.bazelrc](../../.bazelrc) 提供**本地构建（默认）**、**BuildBuddy RBE（`--config=rbe`）**、**RBE 远程编译本地运行（`--config=rbe_run`）** 与 **强制本地运行（`--config=local`）** 四种模式：

| 模式 | 触发方式 | 说明 |
|---|---|---|
| 本地构建（默认） | 无需任何配置 | 克隆仓库即可开箱运行 `bazel test //...` 与 `bazel build //app:rosetta_debug`，使用 `//bazel/platforms:local` 约束与本机 SDK/NDK，**不下载**任何 Linux RBE 工具链或远端镜像 |
| BuildBuddy RBE | `--config=rbe`（或写入 `.bazelrc.user`） | 跨平台支持 **macOS / Linux / Windows** 任意宿主，通过 [bazel/platforms/BUILD.bazel](../../bazel/platforms/BUILD.bazel) 的 `rbe_linux_x86_64`（固定 `gcr.io/flame-public/rbe-ubuntu24-04@sha256:...` 镜像摘要）与 [bazel/toolchains/rbe/BUILD.bazel](../../bazel/toolchains/rbe/BUILD.bazel) 的 Bazel 9 原生 GCC 13 / Python 3.12 工具链以 `--jobs=80` 远端执行（含 Go/Rust/C++/Python/Kotlin/KSP2/Hilt/Android Lint/D8/R8/APK 与 AAB 打包），同时开启 `--experimental_platform_in_output_dir`、压缩远端缓存与 BES 面板；**无需本机安装 Android SDK/NDK**（`@ndk_tools` 与 `@android_sdk_tools` 完全惰性，RBE 仅拉取瘦身后的 `@ndk_tools_linux_x86_64` 与 `@android_sdk_linux_x86_64`），不同宿主 OS 与 CI 共享同一份远端缓存 |
| RBE 编译 + 本地运行 | `--config=rbe_run` | 在 RBE 远端交叉编译当前宿主可运行工具（`//tools/device`、`//devtools/cli:devtools`）并仅下载顶层产物到本机执行，避免开启 RBE 时为 `bazel run` 回退本地重编译 |
| 本地执行覆盖 | `--config=local` | 关闭远端执行、远端缓存与 BES 上报，当 `.bazelrc.user` 全局开启 `--config=rbe` 时用于仅限本机执行的命令（`//bazel/lint:format`、`//tools/device`）或离线构建 |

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
# 构建 Debug / Release / AndroidTest / Benchmark APK 与 App Bundle (.aab)
# 产物自动落在固定的 bazel-bin/app/outputs/{apk,bundle}/...（无 ST-* 哈希目录）
bazel build //app:rosetta_debug //app:rosetta_debug_aab
bazel build //app:rosetta_release //app:rosetta_release_aab
bazel build //app:rosetta_android_test //app/benchmark:benchmark_apk

# 一键构建并导出到可见的仓库根 build/outputs/{apk,bundle}/...（同时兼容本地与 RBE）
bazel run //app:export_debug
bazel run //app:export_release
bazel run //app:export

# 编译并直接安装 Debug / Release APK 到设备
bazel run --config=local //tools/device -- install
bazel run --config=local //tools/device -- install --release --serial <序列号>

# 在已连接的 arm64 真机上重新生成 Baseline / Startup Profile
bazel run --config=local //tools/device -- baseline-profile --serial <序列号>

# 在 Android Studio 打开仓库根目录即可开箱同步与一键运行，也可从终端强制刷新 IDE 同步缓存：
./gradlew bazelSync
./gradlew :app:assembleDebug          # 零 Gradle 编译，100% 委托 Bazel 构建 //app:rosetta_debug
./gradlew :app:bundleDebug            # 零 Gradle 编译，100% 委托 Bazel 构建 //app:rosetta_debug_aab

# 宿主命令行（单一跨平台 x86_64 + aarch64 Fat APE；开启 RBE 时推荐 --config=rbe_run 避免本地重编译）
bazel run --config=rbe_run //devtools/cli:devtools -- docker
bazel build //devtools/cli:devtools

# 设备测试、上游 baseline 与 Box64 验收（本地可用 --config=local，开启 RBE 时可用 --config=rbe_run 远端编译）
bazel run --config=local //tools/device -- upstream --serial <序列号>
bazel run --config=local //tools/device -- box64 --serial <序列号>
bazel run --config=local //tools/device -- --help
```

提交前统一质量门（`bazel test --build_tests_only //...`）与全仓格式化命令（`bazel run --config=local //bazel/lint:format`）见[质量检查](quality.md)，设备测试见[测试](../testing/overview.md#测试层次)，安装与设备准备见[运行指南](../guide/running.md#1-环境与安装)。`cmd package compile -m speed -f` 是请求 Android 提前编译应用字节码（dexopt）；实际编译状态受 ROM 与 debuggable 属性影响，测量时应记录状态，不假定每次请求都有同样效果。

### 关键产物固定位置

`pack_apk` 与 `pack_aab` 将最终包暴露在顶层配置树下的固定路径（不再落入带随机哈希的 `bazel-out/*-ST-*/` 目录），Gradle/Android Studio 与 `bazel run //app:export*` 则同步落盘到被 Git 与 Bazel 忽略的仓库根 `build/outputs/`，两处相对目录结构完全一致：

| 产物 | `bazel build` 固定路径 | Gradle / AS 与 `bazel run //app:export*` 固定路径 |
|---|---|---|
| Debug APK | `bazel-bin/app/outputs/apk/debug/rosetta-debug.apk` | `build/outputs/apk/debug/rosetta-debug.apk` |
| Release APK | `bazel-bin/app/outputs/apk/release/rosetta-release.apk` | `build/outputs/apk/release/rosetta-release.apk` |
| AndroidTest APK | `bazel-bin/app/outputs/apk/androidTest/debug/rosetta-androidTest.apk` | `build/outputs/apk/androidTest/debug/rosetta-androidTest.apk` |
| Debug AAB | `bazel-bin/app/outputs/bundle/debug/rosetta-debug.aab` | `build/outputs/bundle/debug/rosetta-debug.aab` |
| Release AAB | `bazel-bin/app/outputs/bundle/release/rosetta-release.aab` | `build/outputs/bundle/release/rosetta-release.aab` |
| Benchmark APK | `bazel-bin/app/benchmark/outputs/apk/release/benchmark-release.apk` | — |
| 宿主 CLI（Fat APE） | `bazel-bin/devtools/cli/devtools` | — |

开启 `--config=rbe` 且 `.bazelrc.user` 配有 `--remote_download_minimal` 时，直接 `bazel build` 需附加 `--remote_download_toplevel` 才会把顶层 APK/AAB 拉回本地 `bazel-bin/`；使用 `bazel run //app:export*` 或 Gradle 任务则会自动下载并导出到 `build/outputs/`。

## Android Studio 根目录开箱接入（`tools/gradle-bridge/`）

仓库直接用 Android Studio 打开根目录即可使用，**各业务子模块不维护任何 `build.gradle.kts`**。根目录仅保留极薄的 Gradle Wrapper 与 [settings.gradle.kts](../../settings.gradle.kts)（应用通用插件 `id("build.bazel.ide")`，实现位于 `tools/gradle-bridge/`）：

1. **自包含 Bazel 引导**：按 `bazel.bin` / `BAZEL_BIN` / `local.properties` → 本机 `bazelisk` 或与 `.bazelversion` 匹配的 `bazel`（支持 `PATH`、Homebrew、WinGet、Scoop、登录 Shell）的顺序查找；若缺失（或 `bazel.toolchain.mode=download`），自动从 GitHub Releases 下载对应平台的官方二进制与 `.sha256`，校验通过后缓存到 `~/.gradle/bazel-toolchains/`，并自动注入 NDK 内置 `python3` 与 `ANDROID_HOME`/`ANDROID_NDK_HOME`。
2. **动态模块同步、跨模块与三方库源码跳转**：Gradle Sync 时运行通用 Bazel Aspect（`//bazel/ide:project_info.bzl`），将 AIDL/KSP2/Hilt/Room/Proto/GoBind/UniFFI 的 `.srcjar` 与生成资源展开至被忽略的 `.ide/generated/`；在内存中动态 `include` 全部 Kotlin/Android 模块（当前 22 个）、建立模块间 `project(":...")` 依赖并按 `maven_coordinates`（`isTransitive = false`）映射全部三方 Maven 依赖（支持原生关联 `-sources.jar` 跳转源码）；同时将 Gradle 输出重定向到 `.ide/build/`，并在根项目（`:`）应用 Gradle 内置 `idea` 插件通过 `idea.module.excludeDirs` 排除 `bazel-*` 符号链接及 `.buildcache`、`.cargo-home`、`.gopath`、`.ide/build`、`.kotlin`、`.tools`、`3rdparty`、`build`、`target`、`tests/build`，避免 Bazel 写出产物时触发 AS 反复重索引。
3. **100% Bazel 编译与原生安装调试 / 签名出包**：插件通过 AGP 9 `SingleArtifact.APK` 替换与 Bundle 任务改接，将 `:app:assembleDebug`、`:app:assembleRelease`、`:app:assembleDebugAndroidTest` 及 `:app:bundleDebug`、`:app:bundleRelease` 完整委托给 `BazelBuildApkTask` / `BazelBuildBundleTask`（零 Gradle Kotlin/D8/R8/AAPT2 执行），并写入标准 `output-metadata.json` 与 `redirect.txt`，同时将最终 APK/AAB 零拷贝硬链镜像至仓库根可见的 `build/outputs/{apk,bundle}/...`。在 Android Studio 中直接点击 **Run ▶**、**Debug 🐞**、**Build APKs / App Bundles**、**Generate Signed App Bundle or APK**（自动读取向导注入的 `android.injected.signing.*` 与 `android.injected.apk.location` 在本地重签并导出，不将私钥传入 Bazel/RBE 缓存）或运行单测与 AndroidTest，全部体验与原生 Gradle 工程保持一致。

## 构建架构与边界

```mermaid
flowchart TB
    subgraph Contracts["1. 契约层（contracts/）"]
        Proto["contracts/proto<br/>Go · JVM · Python · Rust 同源生成"]
        Parcel["contracts/parcel/{process,hosted,display}<br/>Android 跨进程 Parcel 契约"]
        Abi["contracts/abi/{shim,hosted,netring,executor,kms,video,input}<br/>abi-codegen / hosted-abi / xta64-bindings / AIDL NDK 派生"]
    end
    subgraph CoreNative["2. 核心内核、DBT 与媒体原生层"]
        Sentry["runtime/core/sentry<br/>rules_go · stateify · gobind-bazel<br/>libgojni.so"]
        Shim["runtime/core/shim<br/>hosted-abi · rules_rust · UniFFI<br/>libasl.core.shim.so"]
        MediaNative["runtime/{audio,display}/native<br/>PulseAudio 17.0 · Oboe<br/>KMS · evdev · Kumquat · 16KB gfxstream"]
        Proto & Abi --> Sentry
        Sentry -->|"GoArchive .x"| Shim
        Proto --> Shim
    end
    subgraph Payloads["3. 客体载荷、UI 镜像与宿主 CLI"]
        GuestPkg["guest/{graphics,xta64,glibc,init}<br/>libasl.graphics.* · Zink · MobileGlues<br/>VA-API · boot · tini"]
        ExtraPkg["guest/arcane（ui-image.tar）<br/>devtools/cli（Cosmo Python Fat APE）"]
        Abi --> GuestPkg
        Proto --> ExtraPkg
    end
    subgraph AndroidPack["4. Android 框架、KSP/Hilt 与 APK 打包"]
        Codegen["tools/{ksp2-bridge,hilt-bridge}<br/>Startup · Employee 512 槽 · Room · Hilt 2.61"]
        Adapters["framework/* + runtime/*/android<br/>+ devtools/android"]
        App["//app:rosetta_debug（分布式 D8）<br/>//app:rosetta_release（R8 + profgen）"]
        Proto & Sentry & Shim & MediaNative & Codegen --> Adapters
        Adapters & GuestPkg & ExtraPkg --> App
    end
```

### 顶层构建面

| 领域 | 目录 / 目标 | 说明 |
|---|---|---|
| 契约 | `contracts/proto/`、`contracts/parcel/`、`contracts/abi/` | 跨语言 Protobuf（Go / JVM / Python / Rust 同源生成，见[Protobuf 契约与多语言生成](../subsystems/ipc/native-bindings.md#protobuf-契约与多语言生成)）、Android 跨进程 Parcel 数据契约（`process`/`hosted`/`display`）与全仓 7 套跨组件二进制/线协议 ABI（`shim`/`hosted`/`netring`/`executor`/`kms`/`video`/`input`）的唯一定义源 |
| 应用与基准 | `app/`、`app/benchmark/` | 应用界面、启动页位图派生（`//app:splash_portraits`）、Baseline/Startup Profile（`app/profiles/`）、Debug（分布式 D8）与 Release（全程序 R8 + `profgen`）APK 打包及产物审计门禁（`//app:rosetta_*_audit_test`） |
| 通用框架 | `framework/{adrenotools,binder,compat,foundation,game-activity,libyuv,mimalloc,oboe,process,pulseaudio,startup,zstd}/` | 通用 Android 系统底座（`foundation` 与 `libasl.foundation.so`，含 `ApkServiceLoader`/`ComponentService`/`QueuedWork`/`Utils`、共享内存 NIO 通道 `SharedReadableChannel`/`SharedWritableChannel` 与 Rust AF_UNIX Socket）、协程 Binder RPC 框架、共享 Android API 29+ 兼容与绑定层（`compat/ndk` Rust NDK/EGL/ASurfaceControl 绑定与运行期 `dlsym` + `compat/jna` Kotlin `LibAndroid`/`LibBinderNdk` JNA 互操作 + `compat/webview` 降级构建规则）、独立 16 KB 对齐第三方原生库封装（`mimalloc`、`zstd`、`oboe`、`pulseaudio`、`libyuv`、`adrenotools`、`game-activity`）、并发启动 DAG 框架与 KSP 生成器、通用多进程框架及 512 槽位 KSP 处理器 |
| 核心内核与执行端 | `runtime/core/{sentry,shim,android}/` | Go Sentry/Docker/decorfs（`libgojni.so`）、Rust DBT 执行端（`libasl.core.shim.so` 与 UniFFI 绑定）与核心工种 Kotlin 适配层 |
| 宿主音频与显示 | `runtime/audio/{native,android}/`、`runtime/display/{native,android,client}/` | 组合 `framework/{pulseaudio,oboe}` 产出 `libasl.audio.so`，以及组合 `framework/{adrenotools,libyuv,game-activity,compat/ndk}` 承载宿主虚拟 DRM/KMS / `evdev` 输入集线器 / `AgentBridge` / 多线程 Kumquat / `ASurfaceControl` VSYNC 呈现（`libasl.display.so`、`libgfxstream_backend.so`）与前台显示客户端层（`runtime/display/client/{android,native}/`，`libasl.display.client.so`），及对应可选工种 Kotlin 适配层 |
| 客体载荷与 UI 镜像 | `guest/{graphics,xta64,glibc,init,arcane}/` | Linux ARM64 图形、会话代理与视频硬解栈（`libasl.graphics.{egl,gbm,vulkan}.so`、无 LLVM Mesa Zink、`libmobileglues.so`、`asl_drv_video.so`、`asl-guest-agent`、`asl-desktop-session` 与 Box64 ARM64 图形闭包）、`xta64` `boot`、私有 ARM64 glibc 闭包、`tini` 与 [Arcane 原生 Bazel 目标](forks.md#arcane-构建) 打包的 `linux/arm64` OCI 镜像 |
| 开发者工具 | `devtools/{common,cli,android}/` | 宿主共享传输底座（`devtools/common`）、跨平台双架构（`x86_64` + `aarch64`）Cosmopolitan Python + 根 `uv` Workspace Fat APE CLI 与 `:boss` 进程 `DevToolsProvider` 接入层 |
| 构建规则与工具 | `bazel/`、`tools/`、`tests/` | 通用 Starlark 规则与工具链（`bazel/`）、纯 Kotlin 构建与 IDE 桥接（`tools/{bridge-common,ksp2-bridge,hilt-bridge,lint-bridge,apk-packer,gradle-bridge}`）、资产打包与代码生成/检查驱动（`abi-codegen`、`erofs-packer`、`gobind-bazel`、`goexport`、`golangci-driver`、`hosted-abi`、`shim-cache-dict`、`stateify`、`uniffi-bindgen`、`xta64-bindings`）、Python 设备总控（`//tools/device`）与宿主/设备测试套件 |

## 发布构建与 16 KB 对齐

| 产物 | Debug（`//app:rosetta_debug`） | Release（`//app:rosetta_release`） |
|---|---|---|
| DEX 与优化 | `rules_android` 分布式 per-JAR D8（RBE 并行） | `//bazel/rules:dex_r8.bzl` 全程序 R8（RBE 8 线程）+ `profgen` 生成 `assets/dexopt/baseline.prof{,m}` |
| `libgojni.so` | `fastbuild`，保留调试信息 | `opt` + `--stamp`，Go linker `-s -w` |
| `libasl.{foundation,core.shim,audio,camera,codec,display,display.client,tpm}.so` | `fastbuild` + Rust `-Copt-level=2` | `opt`（`rules_rust` 默认 `-Copt-level=3`，保留 UniFFI 符号表供 `uniffi-bindgen` 解析） |
| `libgfxstream_backend.so` | `opt`（经 `android_gfxstream_so` 独立切优化）+ `-Wl,-z,max-page-size=16384` | `opt` + `-Wl,-z,max-page-size=16384` |
| 其余第三方 C/C++ `.so`（PulseAudio / Oboe / mimalloc / zstd / libyuv / adrenotools） | `fastbuild` + `-Wl,-z,max-page-size=16384` | `opt` + `-Wl,-z,max-page-size=16384` |

APK `lib/arm64-v8a/` 中由仓库构建打包的全部 **22 个原生库**（核心与基础运行时 6 个：`libgojni.so`、`libasl.core.shim.so`、`libasl.foundation.so`、`libmimalloc.so`、`libzstd.so`、`libc++_shared.so`；音频 8 个：`libasl.audio.so`、`liboboe.so`、`libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`libprotocol-native.so`、`libsndfile.so`、`libspeexdsp.so`；显示与图形 8 个：`libasl.display.so`、`libasl.display.client.so`、`libgfxstream_backend.so`、`libyuv.so`、`libadrenotools.so`、`libhook_impl.so`、`liblinkernsbypass.so`、`libmain_hook.so`）均按 Android arm64 API 29 构建：各 `.so` 的 `android_elf_audit` 验证动作强制校验全部 `PT_LOAD` 段满足 16 KB 页对齐（`p_align >= 0x4000`）与无超 API 29 动态符号，最终由 `//app:rosetta_*_audit_test` 审计 APK/AAB 打包 16 KB `zipalign`、v3 签名、存储资产与 `mnt.erofs` / 512 `:employee` / `TradeFactory` SPI / Profile 不变量。

debuggable 会影响 Android 运行时和 Employee 出生成本。报告性能时必须注明 APK 变体和实际 dexopt 状态；当前已测范围见[性能结果](../results/shim.md#覆盖缺口)。16 KB ELF 对齐不表示支持 16 KB 宿主页，运行页大小限制见[运行指南](../guide/running.md#需要什么)。

## 零落盘生成物

所有代码生成物与打包资产都写入 Bazel 输出树（或被忽略的 `.ide/` 与仓库根 `build/outputs/`），不写入源码目录、不随源码提交：

- Go 协议绑定、`abi_generated.go`、`*_state_autogen.go` 与 `gobind-bazel` 胶水均在 Bazel 输出树内生成并直接参与 `rules_go` 编译。
- Kotlin/Java 的 Protobuf、AIDL、KSP2（Room、AutoService、Startup、512 Employee Service + Manifest）、Hilt 2.61 聚合与组件、UniFFI Kotlin 绑定与启动页位图均在 Bazel 输出树生成。
- Rust 的 `prost` 绑定、`hosted_arm64.rs`（`//tools/hosted-abi`）与 Box64 `bindgen`/`cbindgen` 绑定均在 Bazel 输出树生成。
- `devtools/cli` 的 Python Protobuf/grpclib 桩（`*_pb2.py`、`*_pb2.pyi`、`*_grpc.py`）、版本模块、预编译 `.pyc` 与重打包 Fat APE 均在 Bazel 输出树生成。
- 连续两次运行 `bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_android_test //app/benchmark:benchmark_apk` 后，第二次不重做未变更动作，工作树与全部子模块保持 100% 干净。

## 参与贡献与许可

提交规范、范围与代码规则在 [AGENTS.md](../../AGENTS.md) 维护。改动架构、协议、构建链或依赖结构前先确认设计方案与边界（gVisor 最小修改、`contracts/abi/` 单源契约、进程模型由 Android 管理），实现过程中做定点验证，提交前运行统一质量门并同步相关文档。

本仓库代码以 [GPL-3.0](../../LICENSE) 发布，从 gVisor 等上游复制的文件保留原版权头，不引入与 GPL-3.0 不兼容的依赖（如仅 GPL-2.0 代码）。版本升级不写跨版本数据迁移，卸载重装从空数据开始。
