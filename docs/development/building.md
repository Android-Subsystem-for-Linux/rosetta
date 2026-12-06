# 构建

[文档目录](../README.md) · [质量检查](quality.md) · [第三方依赖](third-party.md) · [上游测试](../testing/upstream-tests.md) · [术语表](../guide/glossary.md)

**本仓库采用 Bazel + Gradle 双核构建：仓库根的 Bazel（Bzlmod）构建全部跨平台原生与客体产物，聚合成单一交付物 `//bazel/bundle:android`；`android/` 下的薄 Gradle 壳消费该交付物完成 AGP、Kotlin/KSP、Room 与 APK 打包，并通过 `android/build-logic/` 内置的 `build.remote.cache` Settings 插件直连 BuildBuddy gRPC（REAPI v2）与 Bazel HTTP(S) 远程缓存。** 宿主命令行 `devtools` 由 Bazel 独立构建为跨平台 Fat APE，连接设备使用，不交叉编译为 Android 可执行文件。

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| Bazel / Bazelisk | [.bazelversion](../../.bazelversion) 固定（`9.3.3`） | 仓库根统一构建引擎；由 Bzlmod（含 Bazel 9 `facts` 锁文件）自动拉取并锁定 Go、Rust、Node.js、pnpm、Cosmocc、Buf/protoc 等全部宿主与交叉工具链。通过 Android Studio / Gradle 构建时，本机没有合适版本会经 Gradle Ivy 仓库按 `.bazelversion` 自动从官方 GitHub Releases 下载并校验 `.sha256` |
| JDK | 启动 `gradlew` 需要 17 及以上 | Gradle daemon 固定用 JDK 25（[gradle-daemon-jvm.properties](../../android/gradle/gradle-daemon-jvm.properties)），本机没有时由 Gradle 自动下载 |
| Android SDK / NDK / CMake | 以 [android/gradle.properties](../../android/gradle.properties) 为准 | `androidCompileSdk`（含 `androidCompileSdkMinor`，GeckoView 要求 37.2）、`androidTargetSdk`、`androidMinSdk`、`ndkVersion` 与 `cmakeVersion` 的唯一声明点；Bazel 通过 `@ndk_tools` 直接读取同一文件并复用 NDK 内置 LLVM/Clang/LLD、`libclang`、`clang-format`、Python 3.11 与 SDK CMake/Ninja |
| Git LFS | 当前稳定版 | 拉取启动素材与测试 rootfs 的 BusyBox；构建和测试使用真实文件，不读取 LFS 指针 |
| Docker | 制备上游测试件时需要 | 须能运行 Linux ARM64 容器（打包内置 Arcane OCI 镜像完全由 Bazel 静态完成，不依赖宿主 Docker） |

可选的本机覆盖可写在仓库根或 `android/` 的 `local.properties`（已被忽略），或通过 `-P` 属性与环境变量覆盖（优先级：`-P` > 环境变量 > `android/local.properties` > 根 `local.properties`）：

```properties
sdk.dir=/Users/<user>/Library/Android/sdk
bazel.bin=/opt/homebrew/bin/bazel
bazel.toolchain.mode=auto
```

缺省时（`bazel.toolchain.mode=auto`），`build.bazel.toolchain` 跨平台按 `PATH`、常见安装目录（Homebrew、WinGet、Scoop、Chocolatey、`~/.local/bin` 等）与 Unix 登录 shell 查找 `bazelisk` 或与 `.bazelversion` 版本一致的 `bazel`；若本机没有合适版本，则通过 `android/settings.gradle.kts` 固定指向官方源（`https://github.com/bazelbuild/bazel/releases/download`）的 `bazelReleases` Ivy 仓库按需下载发行版与 `.sha256`、校验后落盘到 Gradle 本地缓存，并在调用 Bazel 时将 NDK 内置的 `python3` 注入 `PATH`。`bazel.toolchain.mode` 支持 `auto`（默认）、`local`（仅用本机，缺失报错）与 `download`（忽略本机，强制使用 Gradle 托管版本）。直接从终端运行 `bazel test //...` 时仍需本机 `PATH` 中可用的 `bazelisk` / `bazel`。

### 共享 Bazel 远程缓存（内置 `build.remote.cache`）

`android/settings.gradle.kts` 应用了 `android/build-logic/` 内置的进程内 Settings 插件 `build.remote.cache`，让 Gradle 直接与 Bazel 共用同一套远端缓存（同时支持 `grpcs://`/`grpc://` REAPI v2 直连 BuildBuddy 与 `https://`/`http://` 对接自建 `bazel-remote`）：

1. 优先读取 `-Pbazel.remoteCache=<url>` 或环境变量 `BAZEL_REMOTE_CACHE`（实例名可选 `-Pbazel.remoteCache.instanceName` / `BAZEL_REMOTE_INSTANCE_NAME`）；
2. 未显式指定时按 `.bazelrc` → `~/.bazelrc` → 仓库根 `.bazelrc.user` 的顺序解析并展开 `build --config=<name>`（例如在 `.bazelrc.user` 启用 `build --config=rbe` 时，会自动激活 `grpcs://remote.buildbuddy.io` 与 `--remote_header` 鉴权头）；
3. 推送开关可通过 `-Pbazel.remoteCache.push=true|false` 或环境变量 `BAZEL_REMOTE_CACHE_PUSH` 显式覆盖，否则遵循 `.bazelrc*` 中的 `--remote_upload_local_results`（默认 `true`）；
4. 鉴权头（如 `x-buildbuddy-api-key`）仅在构建运行期由 `BuildCacheServiceFactory` 即时读取，不写入 Gradle Configuration Cache；未配置远端缓存时零网络请求，远端故障自动降级不阻断构建。

本地开发者若使用自建 HTTP 缓存，可在被忽略的 `.bazelrc.user` 中一次性配置：

```text
common --remote_cache=http://127.0.0.1:9090
common --remote_upload_local_results=true
```

### BuildBuddy RBE 远端执行

[.bazelrc](../../.bazelrc) 仅保留**本地构建（默认）**与 **BuildBuddy RBE（`--config=rbe`）** 两种模式：

| 模式 | 触发方式 | 说明 |
|---|---|---|
| 本地构建（默认） | 无需任何配置 | 克隆仓库即可开箱运行 `bazel test //...` 与 Android Studio 一键编译，使用 `//bazel/platforms:local` 约束与本机 SDK/NDK，**不下载**任何 Linux RBE 工具链或远端镜像 |
| BuildBuddy RBE | `--config=rbe`（或写入 `.bazelrc.user`） | 跨平台支持 **macOS / Linux / Windows** 任意宿主，通过 [bazel/platforms/BUILD.bazel](../../bazel/platforms/BUILD.bazel) 的 `rbe_linux_x86_64` 与 [bazel/toolchains/rbe/BUILD.bazel](../../bazel/toolchains/rbe/BUILD.bazel) 的 Bazel 9 原生 GCC 13 / Python 3.12 工具链在 `gcr.io/flame-public/rbe-ubuntu24-04:latest` 中以 `--jobs=80` 远端执行，同时开启压缩远端缓存与 BES 面板（`https://app.buildbuddy.io/invocation/`）；非 Linux x86_64 宿主会自动惰性拉取瘦身后的 `@ndk_tools_linux_x86_64` 与跨平台工具链（`buf`、`golangci-lint`、`pnpm` 及 `@arcane_pnpm_store_linux_x64`），不同宿主 OS 与 CI 共享同一份远端缓存 |

本机 BuildBuddy 凭证统一配置在仓库根的 `.bazelrc.user`（已在 [.gitignore](../../.gitignore) 中忽略，不会随 Git 提交），一套配置同时覆盖终端 `bazel` 与 Android Studio / Gradle 一键编译：

- **按需开启**（默认本地构建，仅显式传 `--config=rbe` 时启用 RBE）：

```text
build:rbe --remote_header=x-buildbuddy-api-key=<你的 API Key>
build:rbe --bes_header=x-buildbuddy-api-key=<你的 API Key>
```

- **全局默认开启**（终端 `bazel` 与 Android Studio 一键编译都默认走 RBE）：

```text
build --config=rbe
build --remote_download_minimal
build:rbe --remote_header=x-buildbuddy-api-key=<你的 API Key>
build:rbe --bes_header=x-buildbuddy-api-key=<你的 API Key>
```

> `BazelBundleTask` 调用 Bazel 时会在命令行显式追加 `--remote_download_toplevel`，因此即使 `.bazelrc.user` 设置了 `--remote_download_minimal`，Android Studio / Gradle 一键编译仍会把顶层 `//bazel/bundle:android` 产物落盘并同步进 APK。

- **GitHub Actions CI**：在仓库 **Settings → Secrets and variables → Actions** 中配置 `BUILDBUDDY_API_KEY` Secret 后，CI 会动态生成 `chmod 600` 的临时 `.bazelrc.user` 启用 RBE；外部 fork PR 或未配置密钥时自动回退为本地执行，详见[质量检查 — CI 流程](quality.md#ci-流程)。

获取源码时带上子模块：

```sh
git clone --recursive https://github.com/Android-Subsystem-for-Linux/rosetta.git
# 或在已有仓库里
git submodule update --init --recursive
git lfs install
git lfs pull
```

第三方源码与外部依赖单一来源规则见[第三方依赖](third-party.md)。

## 常用命令

```sh
# 双质量门（提交前运行）
bazel test //...
android/gradlew -p android qualityCheck --warning-mode fail

# 构建调试与测试 APK（自动触发 Bazel 构建 //bazel/bundle:android）
android/gradlew -p android :app:assembleDebug :app:assembleDebugAndroidTest --warning-mode fail
android/gradlew -p android :app:assembleRelease --warning-mode fail

# 在已连接的 arm64 真机上重新生成 Baseline / Startup Profile 并运行冷启动基准
ANDROID_SERIAL=<序列号> android/gradlew -p android :app:generateBaselineProfile --warning-mode fail
ANDROID_SERIAL=<序列号> android/gradlew -p android :baselineprofile:connectedBenchmarkReleaseAndroidTest --warning-mode fail

# 统一自动格式化（Go / Rust / C++ 与 Kotlin）
bazel run //bazel/lint:format
android/gradlew -p android ktlintFormat

# 宿主命令行（单一跨平台 x86_64 + aarch64 Fat APE）
bazel run //host/devtools:devtools -- docker
bazel build //host/devtools:devtools

# 设备测试、上游 baseline 与 Box64 验收
bazel run //tools/device -- upstream -serial <序列号>
bazel run //tools/device -- box64 -serial <序列号>
bazel run //tools/device -- --help
```

质量检查的范围见[质量检查](quality.md)，设备测试见[测试](../testing/overview.md#测试层次)，安装与设备准备见[运行指南](../guide/running.md#1-构建与安装)。`cmd package compile -m speed -f` 是请求 Android 提前编译应用字节码（dexopt）；实际编译状态受 ROM 与 debuggable 属性影响，测量时应记录状态，不假定每次请求都有同样效果。

## 构建架构与边界

```mermaid
flowchart TB
    subgraph Bazel["仓库根 Bazel（Bzlmod · MODULE.bazel）"]
        Proto["contracts/proto"] --> GoPB["Go PB / gRPC（输出树）"]
        Proto --> TsPB["TS PB（输出树）"]
        Proto --> Prost["Rust prost（输出树）"]
        Abi["contracts/shim-abi"] --> XtaBind["tools/xta64-bindings"]
        GoPB --> Sentry["runtime/sentry<br/>rules_go + stateify + gobind-bazel<br/>libgojni.so"]
        XtaBind --> Sentry
        Sentry -->|"GoArchive .x"| HostedAbi["tools/hosted-abi"]
        HostedAbi --> Shim["runtime/shim<br/>rules_rust + UniFFI<br/>libshim.so"]
        Prost --> Shim
        Audio["runtime/audio<br/>PulseAudio 17.0 / libsndfile / speexdsp / Oboe<br/>5 个 .so + UniFFI + mnt/audio"]
        Display["runtime/display + guest/graphics<br/>宿主 Wayland Server + 16KB libgfxstream_backend.so<br/>+ libasl-{egl,gbm,gles}.so + MobileGlues"]
        Xta64["guest/xta64 + Debian sysroot + tini<br/>mnt/{xta64,sysroot,docker}"]
        Arcane["guest/arcane<br/>ui-image.{tar,json}"]
        DevTools["host/devtools<br/>QuickJS-NG + nghttp2 + TS Fat APE"]
        Sentry & Shim & Audio & Display & Xta64 & Arcane & DevTools --> Bundle["//bazel/bundle:android"]
    end
    subgraph Gradle["android/ 薄 Gradle 壳（android/build-logic/）"]
        Bundle -->|"BazelBundleTask"| AndroidMods[":sys:core :sys:audio :sys:display :devtools :app"]
        Proto --> JvmProto[":proto（Java / gRPC Kotlin）"]
        Ksp[":worker:{annotations,ksp}<br/>512 个 Worker Service"] --> Worker[":worker:runtime"]
        Startup[":startup:{annotations,core,hilt,ksp}<br/>并发启动 DAG + Hilt 绑定"] --> Worker
        Worker & Startup & JvmProto & AndroidMods --> Apk["app-debug.apk / app-release.apk"]
    end
```

### Bazel 构建面

| 领域 | 目录 / 目标 | 说明 |
|---|---|---|
| 契约 | `contracts/proto/`、`contracts/shim-abi/` | 跨语言 Protobuf 与 `/dev/shim` 执行接口的唯一定义源 |
| 核心内核与执行端 | `runtime/sentry/`、`runtime/shim/` | Go Sentry/Docker/decorfs（输出树生成 proto、`stateify`、`abi_generated.go`、`gobind-bazel` 产 `libgojni.so`）与 Rust DBT 执行端（`tools/hosted-abi` 直接消费 `GoArchive` `.x` 导出文件，零 `go list`；输出 `libshim.so` 与 UniFFI 绑定） |
| 宿主音频与显示 | `runtime/audio/`、`runtime/display/` | 纯 Bazel 编译嵌入式 PulseAudio 17.0（`libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`libprotocol-native.so`）、`libsndfile 1.2.2`、`speexdsp 1.2.1`、Oboe 与 `librosetta_audio.so`；以及 16 KB 页对齐的 `libgfxstream_backend.so`、`librosetta_display.so` 与 UniFFI 绑定 |
| 客体载荷与 UI 镜像 | `guest/graphics/`、`guest/xta64/`、`guest/arcane/` | Linux ARM64 图形栈（`libasl-egl.so`、`libasl-gbm.so`、`libasl-gles.so`、7 个 gfxstream 客体库、`libmobileglues.so` 与 `asl-desktop-session`）、`xta64` `boot`（Bazel 直接编译只读 `3rdparty/box64` + Rust，经 `tools/xta64-elf-patch` 写 `PT_INTERP`/`DT_RPATH` 并断言零 `libc++.so.1`）、固定 Debian ARM64 sysroot、`tini` 与 Arcane `linux/arm64` OCI 镜像 |
| 宿主 CLI | `host/devtools/` | TypeScript 经 `esbuild` 打包、同源 `@quickjs_ng` 宿主 `qjsc` 编字节码、Cosmocc + `@nghttp2` 静态编译双架构 ELF 并经 `apelink`/`pecheck` 融合为跨平台 Fat APE `devtools` |
| 统一交付包 | `//bazel/bundle:android` | 按 `android_debug` / `android_release` 聚合全部 9 个 Android `.so`、Java/Kotlin 绑定、consumer ProGuard、拍平的 `assets/mnt/`、`assets/licenses/audio/`、`assets/ui-image.{json,tar}` 与 `assets/host/devtools` |
| 工具与测试 | `tools/`、`tests/`、`bazel/lint/` | 设备测试总控 `//tools/device`、`//tools/systrap-sync`、全部宿主单测与基准、`//bazel/lint:no_duplicate_deps`、`//bazel/lint:format` 与全量 Android `.so` 的 16 KB + API 26 ELF 审计 |

### `android/` 薄 Gradle 壳

`android/` 是独立的 Android/JVM Gradle 工作区，包含 15 个模块（`:app`、`:baselineprofile`、`:worker:{annotations,ksp,runtime}`、`:startup:{annotations,core,hilt,ksp}`、`:sys:{core,audio,display}`、`:devtools`、`:proto`、`:uds`）与极薄的 `android/build-logic/`：

| 插件 / 任务 | 用途 |
|---|---|
| `build.android.library` / `build.android.application` | 统一声明 SDK 级别、NDK、arm64、Java 17、Android Lint 警告即错误与 Kotlin 严格编译 |
| `build.hilt` | 统一接入 Hilt 2.61、KSP 编译器与 `kotlin-metadata-jvm` |
| `build.jvm` | 构建期 Kotlin 库（`:worker:{annotations,ksp}`、`:startup:{annotations,ksp}`），class 目标 Java 17 |
| `build.bazel.toolchain` | 跨平台发现合适版本的 `bazelisk` / `bazel`，缺失时通过 `bazelReleases` Ivy 仓库按 `.bazelversion` 惰性下载并校验 `.sha256` |
| `build.remote.cache` | Settings 级进程内远端构建缓存插件，按 `.bazelrc` / `~/.bazelrc` / `.bazelrc.user` 配置直连 BuildBuddy gRPC（REAPI v2）与 Bazel HTTP(S) 远端缓存 |
| `BazelBundleTask` / `BazelBuildLock` | 按变体以进程锁串行调用 `bazel build --remote_download_toplevel --config=android_{debug,release} //bazel/bundle:android` 并将产物映射给各 Android 壳模块消费（源码未变时 0 action） |
| `GenerateSplashPortraits` | 从 `docs/design/mascot-splash-still.png` 派生启动页位图资源 |

## 发布构建与 16 KB 对齐

| 产物 | Debug（`--config=android_debug`） | Release（`--config=android_release`） |
|---|---|---|
| `libgojni.so` | `fastbuild`，保留调试信息 | `opt` + `--stamp`，Go linker `-s -w` |
| `libshim.so` / `librosetta_audio.so` / `librosetta_display.so` | `fastbuild` + Rust `-Copt-level=2` | `opt`，LTO + `strip=debuginfo`（保留 UniFFI 符号表） |
| `libgfxstream_backend.so` 与 4 个 PulseAudio `.so` | `android_arm64_api26` + `-Wl,-z,max-page-size=16384` | `opt` + `-Wl,-z,max-page-size=16384` |

APK `lib/arm64-v8a/` 中全部 9 个项目原生库（`libgfxstream_backend.so`、`libgojni.so`、`libprotocol-native.so`、`libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`librosetta_audio.so`、`librosetta_display.so`、`libshim.so`）均按 Android arm64 API 26 构建，并在 `bazel test //...` 与 CI 中强制校验全部 `PT_LOAD` 段满足 16 KB 页对齐（`p_align >= 0x4000`）且无超 API 26 动态符号。

debuggable 会影响 Android 运行时和 Worker 出生成本。报告性能时必须注明 APK 变体和实际 dexopt 状态；当前已测范围见[性能结果](../results/shim.md#覆盖缺口)。16 KB ELF 对齐不表示支持 16 KB 宿主页，运行页大小限制见[运行指南](../guide/running.md#需要什么)。

## 零落盘生成物

所有代码生成物与打包资产都写入 Bazel 输出树或 `android/*/build/`，不写入源码目录、不随源码提交：

- Go 协议绑定、`abi_generated.go`、`*_state_autogen.go` 与 `gobind-bazel` 胶水均在 Bazel 输出树内生成并直接参与 `rules_go` 编译（仅 `runtime/sentry/pkg/sentry/platform/systrap` 保留上游 go 分支自带的 `*_autogen.go` 与 `sighandler.built-in.arm64.bin`）。
- Rust 的 `prost` 绑定、`hosted_arm64.rs`（`//tools/hosted-abi`）、Box64 `bindgen`/`cbindgen` 绑定与 UniFFI Kotlin 绑定均在 Bazel 输出树生成。
- `host/devtools` 的 TypeScript Protobuf 消息类、esbuild 产物与 QuickJS 字节码均在 Bazel 输出树生成。
- 连续两次运行 `bazel test //...` 与 `android/gradlew -p android qualityCheck :app:assembleDebug :app:assembleDebugAndroidTest --warning-mode fail` 后，工作树与全部子模块保持 100% 干净。
