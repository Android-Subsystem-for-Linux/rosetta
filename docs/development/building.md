# 构建指南

[文档目录](../README.md) · [质量检查](quality.md) · [第三方依赖](third-party.md) · [模块职责](../architecture/modules.md) · [术语表](../guide/glossary.md)

**全仓库统一用 Bazel 9（Bzlmod + BuildBuddy RBE）构建**，一次覆盖 7 种语言源码、客体 EROFS 镜像、宿主机 Fat APE 工具以及最终的 APK/AAB。业务子模块不需要手写 `build.gradle.kts`；仓库根目录只保留一层薄 Gradle IDE 桥接壳（`settings.gradle.kts` 和 `tools/gradle-bridge/`），用 Android Studio 直接打开根目录就能同步索引，并把全部打包任务转交给 Bazel 执行。

```mermaid
flowchart TB
    C["1. 契约单源 · contracts/（Proto · AIDL · Parcel · D-Bus · ABI）"] --> N["2. 核心与扩展原生库 · runtime/*/go|rust（libasl.*.so）"]
    C --> G["3. 客体载荷与前端 · guest/（EROFS · Wine PE）· app/webui · devtools Fat APE"]
    N & G --> K["4. Android 框架与打包 · KSP2/Hilt/512 槽清单 → D8/R8 → APK / 13 Split / 14 模块 AAB"]
```

各目录的职责与模块依赖关系（DAG）见[仓库布局与模块职责](../architecture/modules.md)。

---

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| Bazel / Bazelisk | [.bazelversion](../../.bazelversion) 固定 | 由 Bzlmod 自动锁定全套工具链，包括 Go、Rust、Kotlin、Node.js、`aspect_rules_{js,esbuild,ts}`、宿主机封闭 CPython、`rules_python` 原生 `pip.parse(uv_lock)`（拆分为 `@host_pypi` 和 `@cosmo_pypi`）、`cosmo-python`、动态 macOS 工具链 `bazel/toolchains/macos_cc/` 以及 `protoc` |
| JDK | 运行 `./gradlew` 需 JDK 17+ | Gradle daemon 使用的 JDK 由 [gradle-daemon-jvm.properties](../../gradle/gradle-daemon-jvm.properties) 固定并自动下载；Bazel 本身使用自带 JDK |
| Android SDK / NDK | [android_versions.bzl](../../bazel/toolchains/android_versions.bzl) | 集中声明 SDK、NDK、Build-Tools 与全部 Kotlin/Android 工具链版本；`@ndk_tools` 与 `@android_sdk_tools` 直接复用 NDK 自带的 LLVM/Clang/LLD、`libclang` 和 `clang-format` |

克隆源码时记得一并拉取只读子模块：

```sh
git clone --recursive https://github.com/Android-Subsystem-for-Linux/rosetta.git
# 已有仓库补拉子模块
git submodule update --init --recursive
```

### BuildBuddy RBE 远端执行

[.bazelrc](../../.bazelrc) 提供了四种执行模式，按场景切换即可：

| 模式 | 标志 / 配置 | 行为 |
|---|---|---|
| **本地默认** | 零配置（无 `.bazelrc.user`） | 克隆后开箱可用，使用 `//bazel/platforms:local` 和本机 Android SDK/NDK 构建 |
| **BuildBuddy RBE** | `--config=rbe` | 任意宿主机系统都会把任务发到 `rbe_linux_x86_64` 上以 `--jobs=80` 远端构建，本机免装 Android SDK/NDK。RBE 工具链不读取宿主机环境变量，保证跨平台结果 100% 一致；同时开启 `--experimental_remote_mark_tool_inputs`（复用远端常驻 JVM Worker）和 `export_stdlib=True` |
| **远端编译 + 本地运行** | `--config=rbe_run` | 在远端交叉编译宿主机工具，只把最终可执行文件拉回本机运行 |
| **强制本地** | `--config=local` | 关闭远端执行与远端缓存，只用于需要改写本机工作区的命令（如 `//bazel/lint:format`）或连接本地设备的测试编排（`//tests/device`） |

本机 BuildBuddy 凭证写入仓库根目录的 `.bazelrc.user`（该文件已被 `.gitignore` 忽略，不会被提交）：

```text
build --config=rbe
build --remote_download_outputs=minimal
build:rbe --remote_header=x-buildbuddy-api-key=<你的 API Key>
build:rbe --bes_header=x-buildbuddy-api-key=<你的 API Key>
```

在 GitHub Actions CI 中配置 `BUILDBUDDY_API_KEY` 后会自动启用 RBE，详见[质量检查 — CI 流程](quality.md#ci-流程)。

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

统一质量门（`bazel test --build_tests_only //...`）和格式化命令见[质量检查](quality.md)，设备测试入口见[测试索引](../testing/overview.md#测试层次)，运行与设备准备见[运行指南](../guide/running.md#1-安装与快速启动)。

安装 APK 后，可执行 `cmd package compile -m speed -f com.github.asl.rosetta`，让系统提前将应用字节码预编译为本地机器码（dexopt）。注意，实际编译结果会受手机 ROM 策略和 `debuggable` 标志影响，输出性能报告时必须如实记录当前状态。

### 关键产物固定位置

启用 `--remote_download_outputs=minimal` 后，RBE 构建默认不会把产物拉回本机；此时直接运行 `bazel build` 需要额外加上 `--remote_download_outputs=toplevel`，产物才会出现在 `bazel-bin/` 中。改用 `//app:export*` 或 Gradle 任务时，会自动拉回并导出到 `build/outputs/`：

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

直接用 Android Studio 打开仓库根目录就能开发，不需要为业务子模块写 `build.gradle.kts`：

- **自动准备 Bazel**：先按 `bazel.bin`、`BAZEL_BIN`、`local.properties` 的顺序查找，再找本机与 `.bazelversion` 匹配的 `bazel` 或 `bazelisk`；如果都没找到，就自动下载对应版本并校验 `.sha256`，缓存到 `~/.gradle/bazel-toolchains/`。
- **扁平模块同步与生成源码**：Gradle Sync 会通过 `bazel query` 和 `//bazel/ide:project_info.bzl` Aspect，把 AIDL、KSP2、Hilt、Room、Proto、GoBind 与 UniFFI 生成的源码展开到 `.ide/generated/` 供 IDE 索引。模块路径方面，`BazelIdeSync.toGradlePath` 只保留 `:app:base`，其余 64 个库模块统一映射为单层扁平路径（如 `:framework-foundation-core`），显式绑定各自的 `projectDir` 和独立目录 `.ide/build/<subDir>`，强制校验全局路径唯一，并排除 `bazel-*` 目录以防 Android Studio 重复索引。
- **全部委托 Bazel 出包，私钥留在本地**：`assemble{Debug,Release,DebugAndroidTest}` 和 `bundle{Debug,Release}` 都会交给 Bazel 打包，再复制到 `build/outputs/`。签名向导只在本地重签，绝不把私钥传给 RBE。CI 每次运行都会校验插件单测、真实 IDE Sync 和出包委托流程。

---

## 发布构建与 16 KiB 对齐

| 产物 | Debug（`//app:rosetta_debug`） | Release（`//app:rosetta_release`） |
|---|---|---|
| DEX 与优化 | 按 JAR 分布式执行 D8；原生构型过渡收敛在 `native_libs` 边界，Kotlin/Java/KSP2/Hilt/AAPT2 在 Debug、Release 和 AAB 间复用同一套配置 | 使用 `//bazel/rules:dex_r8.bzl` 做全程序 R8 优化，并用 `profgen` 生成 `baseline.prof{,m}`；直接消费 `base_binary` 的 `.ap_`，省去重复的 D8、zipalign 和首签；分包 Release 只对含代码或资源的分包用 R8 `--feature` 编译 |
| Go 编写的原生库（`engine` / `sentry` / `webui`） | `fastbuild`，保留调试信息 | `opt`（`android_arm64_api29_opt`）并加 Go linker `-s -w` 去符号；Moby 版本元数据由 `submodules.git_metadata` 确定性注入，无需开启 `--stamp` |
| 自研宿主 Rust `.so` | `fastbuild` + `-Copt-level=2` | `opt`（`-Copt-level=3`，保留 UniFFI 导出符号） |
| `libgfxstream_backend.so` 与第三方 C/C++ `.so` | gfxstream 用 `opt`，其余用 `fastbuild`，统一 16 KiB 页对齐 | `opt` + `-Wl,-z,max-page-size=16384` |

### 分包分发边界与原生库唯一清单

全部原生库和动态分包的归属**只在 [`app/packaging.bzl`](../../app/packaging.bzl) 中声明一次**（这里不重复抄写 65 个 `.so` 文件名），并遵守三条分发边界：

- **14 个模块的划分**：由 `base` 基础模块（包含核心执行端、容器引擎、WebUI、共享基础库，以及 `core` 和 `fonts` 两份 EROFS 镜像）加上 13 个按需下发的动态特性分包组成——`graphics`、3 个纯原生 Vulkan 驱动分包（`graphics_{turnip,panvk,radv}`）、`audio`、`codec`、`camera`、`bluetooth`、`tpm`、`inference`、2 个 NPU 厂商分包（`inference_{qnn,neuropilot}`）和 `devtools`。
- **绝不打进单体 APK 的 5 个分包（`include_in_monolithic = False`）**：3 个纯原生开源 Vulkan 驱动分包（`feature_deps = []`、`android:hasCode="false"`、不含 DEX）和 2 个专有厂商 NPU 分包（`inference_qnn`、`inference_neuropilot`）只能随 Split APK 或 AAB 下发，严禁进入单体 APK，由 `forbidden_monolithic_entries` 门禁自动拦截。
- **全量 16 KiB 对齐与 API 29 审计**：所有 `.so`（包括按 16 KiB ELF64 封装的 `libasl.erofs.*.so`）都要通过基于 `pyelftools` 实现的 `android_elf_audit` 检查，确保 `PT_LOAD` 满足 16 KiB 页对齐、不含会导致 Bionic `dlopen` 报错的 `DF_STATIC_TLS`，且引用的系统符号全部在 API 29 范围内（见[质量检查](quality.md#二进制apkaab-与依赖审计)）。

### 版本单源与发布流水线

- **版本单一来源（[`app/version.bzl`](../../app/version.bzl)）**：应用版本集中声明在 `app/version.bzl`——`APP_VERSION_NAME` 采用不带 `v` 前缀的 CalVer（`YYYY.0M.0D[-channel.N]`，WebUI 自行渲染 `v{version} ({code})`），`APP_VERSION_CODE` 为 9 位整数 `YYYYMMDD` 加当日修订号 `0..9`。`app/BUILD.bazel` 与 Gradle IDE 桥接（`settings.gradle.kts` / `tools/gradle-bridge/`）共同读取该文件，不再分散硬编码；对应的 Git 发布标签统一使用附注标签（`git tag -a v<APP_VERSION_NAME>`），以便 `bazel/status/workspace_status.sh` 在 `--stamp` 时将标签号写入 `devtools`。
- **构建后本机/CI 重签（`//tools/apk-packer:apk_resigner`）**：Bazel 在 RBE 上始终只用调试签名完成打包，**发布私钥绝不进入仓库、Bazel action 或 RBE**。构建结束后，在宿主机或 CI runner 上使用纯 JVM 的 `//tools/apk-packer:apk_resigner_deploy.jar`（复用 `apksig`，无需安装 Android SDK）读取环境变量密码完成一次重签与自验：单体 APK、`base` 与全部 13 个 Split APK 统一启用 v2+v3 签名（禁用 v1，保留并逐项校验 16 KiB `.so` 页对齐与证书 SHA-256 一致），14 模块 AAB 剥离旧调试签名并改用同一发布证书做 v1 JAR 签名。
- **密钥存放与 GitHub Actions 发布**：本机发布密钥库保存在仓库外的 `~/.config/rosetta/rosetta-release.p12`（`chmod 600`）；CI 发布由 [`.github/workflows/release.yml`](../../.github/workflows/release.yml) 响应 `v*` 标签推送或 `workflow_dispatch` 触发，依赖 4 个仓库 Secret（`ROSETTA_SIGNING_KEYSTORE_B64`、`ROSETTA_SIGNING_STORE_PASSWORD`、`ROSETTA_SIGNING_KEY_ALIAS`、`ROSETTA_SIGNING_KEY_PASSWORD`）。流水线会预检附注标签与 `app/version.bzl` 一致且不覆盖已有 Release，跑完 `rosetta_release*_audit_test` 并 `--stamp` 构建产物，重签后额外用 `jarsigner -verify`、`bundletool validate` 与 `devtools runsc --version` 复核，生成 `SHA256SUMS.txt` 并发布全部 17 个构建产物（含校验文件共 18 个文件，含 `-` 后缀的标签自动标记为 Pre-release）。

---

## 零落盘生成物与贡献许可

所有代码生成物与构建资产都只写入 Bazel 输出树，或写入被 `.gitignore` 忽略的 `.ide/` 与 `build/outputs/`，绝不落盘到源码目录或只读子模块。全新克隆仓库后，连续两次构建都必须通过，且工作树保持干净。

提交规范见 [AGENTS.md](../../AGENTS.md)。本仓库采用 [AGPL-3.0](../../LICENSE) 开源许可，并附带 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION)。版本升级统一采用“卸载旧版再重装、从空数据启动”的方式，不做旧数据迁移。
