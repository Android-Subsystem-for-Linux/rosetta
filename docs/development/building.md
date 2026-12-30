# 构建指南

[文档目录](../README.md) · [质量检查](quality.md) · [第三方依赖](third-party.md) · [模块职责](../architecture/modules.md) · [术语表](../guide/glossary.md)

**全仓库采用单一 Bazel 9（Bzlmod + BuildBuddy RBE）构建**：统一编译 7 种语言、客体 EROFS 镜像、宿主 Fat APE 与最终 APK/AAB，业务子模块零手工 `build.gradle.kts`。仓库根仅保留极薄 Gradle IDE 桥接壳（`settings.gradle.kts` + `tools/gradle-bridge/`），用 Android Studio 打开根目录即可同步索引并 100% 委托 Bazel 出包。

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
| Bazel / Bazelisk | [.bazelversion](../../.bazelversion) 固定 | Bzlmod 自动锁定 Go、Rust、Kotlin、Node.js、`aspect_rules_{js,esbuild,ts}`、宿主封闭 CPython、`rules_python` 原生 `pip.parse(uv_lock)`（`@host_pypi`/`@cosmo_pypi`）、`cosmo-python`、`bazel/toolchains/macos_cc/` 动态 macOS 工具链与 `protoc` |
| JDK | `./gradlew` 需 JDK 17+ | Gradle daemon JDK 由 [gradle-daemon-jvm.properties](../../gradle/gradle-daemon-jvm.properties) 固定并自动下载；Bazel 使用自带 JDK |
| Android SDK / NDK | [android_versions.bzl](../../bazel/toolchains/android_versions.bzl) | 统一声明 SDK/NDK/Build-Tools 与全部 Kotlin/Android 工具链版本；`@ndk_tools` 与 `@android_sdk_tools` 直接复用 NDK LLVM/Clang/LLD、`libclang` 与 `clang-format` |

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
| **BuildBuddy RBE** | `--config=rbe` | 任意宿主 OS 在 `rbe_linux_x86_64` 以 `--jobs=80` 远端构建，本机免装 Android SDK/NDK（RBE 工具链零宿主机环境变量泄露，100% 跨平台对称），开启 `--experimental_remote_mark_tool_inputs` 支持远端常驻 JVM Worker 并开启 `export_stdlib=True` |
| **远端编译 + 本地运行** | `--config=rbe_run` | 远端交叉编译宿主工具，仅下载顶层可执行文件到本机运行 |
| **强制本地** | `--config=local` | 关闭远端执行与缓存，用于需写本机工作区的命令（如 `//bazel/lint:format`）或设备编排（`//tests/device`） |

本机 BuildBuddy 凭证写入被忽略的仓库根 `.bazelrc.user`：

```text
build --config=rbe
build --remote_download_outputs=minimal
build:rbe --remote_header=x-buildbuddy-api-key=<你的 API Key>
build:rbe --bes_header=x-buildbuddy-api-key=<你的 API Key>
```

GitHub Actions CI 配置 `BUILDBUDDY_API_KEY` 后自动启用 RBE，详见[质量检查 — CI 流程](quality.md#ci-流程)。

---

## 常用命令

```sh
# 构建 Debug / Release 单体 APK、base + 13 Split APK 与 14 模块 App Bundle (.aab)
bazel build //app:rosetta_debug //app:rosetta_debug_splits //app:rosetta_debug_aab
bazel build //app:rosetta_release //app:rosetta_release_splits //app:rosetta_release_aab
bazel build //app:rosetta_android_test //app/benchmark:benchmark_apk

# 构建并导出产物至仓库根 build/outputs/{apk,bundle}/（兼容本地与 RBE）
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

统一质量门（`bazel test --build_tests_only //...`）与格式化命令见[质量检查](quality.md)，设备测试入口见[测试索引](../testing/overview.md#测试层次)，运行与设备准备见[运行指南](../guide/running.md#1-安装与快速启动)。`cmd package compile -m speed -f com.github.asl.rosetta` 请求系统预编译字节码（dexopt），实际状态受 ROM 与 `debuggable` 影响，性能报告须如实记录。

### 关键产物固定位置

开启 `--remote_download_outputs=minimal` 时，直接 `bazel build` 需加 `--remote_download_outputs=toplevel` 才拉回 `bazel-bin/`；使用 `//app:export*` 或 Gradle 任务会自动导出至 `build/outputs/`：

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
- **扁平模块同步与生成源码**：Gradle Sync 经 `bazel query` 与 `//bazel/ide:project_info.bzl` Aspect 将 AIDL/KSP2/Hilt/Room/Proto/GoBind/UniFFI 生成源码展开至 `.ide/generated/`；`BazelIdeSync.toGradlePath` 保留 `:app:base`，其余 64 个库模块统一映射为单层扁平逻辑路径（如 `:framework-foundation-core`）并显式绑定 `projectDir` 与唯一 `.ide/build/<subDir>`，强制校验全局路径唯一性，同时排除 `bazel-*` 防重索引。
- **100% Bazel 出包与本地重签**：`assemble{Debug,Release,DebugAndroidTest}` 与 `bundle{Debug,Release}` 委托 Bazel 出包并镜像至 `build/outputs/`；签名向导仅在本地重签，不向 RBE 泄露私钥。CI 每次运行均校验插件单测、真实 IDE Sync 与出包委托。

---

## 发布构建与 16 KiB 对齐

| 产物 | Debug（`//app:rosetta_debug`） | Release（`//app:rosetta_release`） |
|---|---|---|
| DEX 与优化 | 分布式 per-JAR D8；原生过渡收敛至 `native_libs` 边界，Kotlin/Java/KSP2/Hilt/AAPT2 跨 Debug/Release/AAB 共享唯一配置 | `//bazel/rules:dex_r8.bzl` 全程序 R8 + `profgen` 生成 `baseline.prof{,m}`；直连 `base_binary` `.ap_` 跳过冗余 D8/zipalign/首签；分包 Release 仅对含代码/资源的分包经 R8 `--feature` 编译 |
| Go 原生库（`engine`/`sentry`/`webui`） | `fastbuild`，保留调试信息 | `opt`（`android_arm64_api29_opt`），Go linker `-s -w`；Moby 版本元数据由 `submodules.git_metadata` 确定性注入，无需 `--stamp` |
| 自研宿主 Rust `.so` | `fastbuild` + `-Copt-level=2` | `opt`（`-Copt-level=3`，保留 UniFFI 符号） |
| `libgfxstream_backend.so` 与第三方 C/C++ `.so` | `opt`（gfxstream）/ `fastbuild` + 16 KiB 页对齐 | `opt` + `-Wl,-z,max-page-size=16384` |

### 分包分发边界与原生库唯一清单

全部原生库与动态分包映射**单一声明于 [`app/packaging.bzl`](../../app/packaging.bzl)**（不在此重复抄写 65 个 `.so` 文件名），遵守三条分发边界原则：

- **14 模块划分**：`base`（核心执行、引擎、WebUI、共享基础库与 `core`/`fonts` EROFS）+ 13 个按需动态特性分包（`graphics`、3 个纯原生 Vulkan 驱动分包 `graphics_{turnip,panvk,radv}`、`audio`、`codec`、`camera`、`bluetooth`、`tpm`、`inference`、`inference_{qnn,neuropilot}`、`devtools`）。
- **单体包排除红线（`include_in_monolithic = False`）**：3 个纯原生开源 Vulkan 驱动分包（`feature_deps = []`、`android:hasCode="false"`、零 DEX）与 2 个专有厂商 NPU 分包（`inference_qnn`、`inference_neuropilot`）仅随 Split APK / AAB 下发，严禁进入单体 APK，由 `forbidden_monolithic_entries` 自动门禁。
- **全量 16 KiB 与 API 29 审计**：所有 `.so`（含 16 KiB ELF64 封装的 `libasl.erofs.*.so`）均通过基于 `pyelftools` 的 `android_elf_audit` 校验 `PT_LOAD` 16 KiB 对齐、零 `DF_STATIC_TLS` 与 API 29 符号闭包（见[质量检查](quality.md#二进制apkaab-与依赖审计)）。

---

## 零落盘生成物与贡献许可

全部代码生成物与资产仅写入 Bazel 输出树（或被忽略的 `.ide/` 与 `build/outputs/`），绝不落盘源码树或只读子模块；全新 clone 连续两次构建均须通过且工作树保持干净。

提交规范见 [AGENTS.md](../../AGENTS.md)。本仓库以 [AGPL-3.0](../../LICENSE) 发布，附带 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION)；升级采用卸载重装、从空数据开始。
