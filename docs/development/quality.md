# 质量检查

[文档目录](../README.md) · [构建](building.md) · [测试](../testing/overview.md) · [术语表](../guide/glossary.md)

**提交前运行双质量门：`bazel test //...` 与 `android/gradlew -p android qualityCheck --warning-mode fail`。它们检查全部语言格式、静态分析、ELF 二进制契约、依赖单一来源并运行宿主测试；需要 Android 设备的验证不在其中，入口见[测试](../testing/overview.md#测试层次)。**

```mermaid
flowchart LR
    Source["手写源码"] --> BazelGate["bazel test //...<br/>Go / Rust / C++ / TS / ELF / 依赖审计"]
    Source --> AndroidGate["android/gradlew -p android qualityCheck<br/>ktlint / Android Lint / JVM 单测"]
    BazelGate --> Apk["APK 构建与 16KB 打包校验"]
    AndroidGate --> Apk
```

| 门禁 | 覆盖范围 |
|---|---|
| `bazel test //...` — Go | `golangci-lint`（`govet`、`staticcheck`、`ineffassign`、`unused`、`errcheck`）覆盖 `runtime/sentry` 全部包，以及 `tools/device`、`tools/gobind-bazel`、`tools/hosted-abi`、`tools/systrap-sync`、`tests/devtools` 的编译与宿主单元测试 |
| `bazel test //...` — Rust | `//bazel/lint:rustfmt_test`、全量 Clippy（`-Dwarnings`）与宿主 `rust_test`，覆盖 `contracts/shim-abi`、`runtime/shim`（含 69 项集成测试）、`runtime/audio`、`runtime/display`、`guest/xta64`、`guest/graphics`（`winsys`、`winsys-platform`、`winsys-window`、`wlroots-asl`）、`tools/xta64-*` 与 `tests/bench/a64bench` |
| `bazel test //...` — C/C++ 与 TypeScript | `host/devtools` 的 NDK `clang-format`（`.clang-format`）、Cosmocc `-Wall -Wextra -Wpedantic -Werror`、`tsc --noEmit`（strict 模式）与 Fat APE 宿主测试套件 |
| `bazel test //...` — 二进制与依赖审计 | 全部 9 个 Android 宿主 `.so` 的 16 KB 页对齐（`PT_LOAD` `p_align >= 0x4000`）与 Android API 26 动态符号审计（`elf_audit_test`），`xta64` `boot` 零 `libc++.so.1` 断言，以及 `//bazel/lint:no_duplicate_deps` 外部依赖单一来源检查 |
| `android/gradlew -p android qualityCheck --warning-mode fail` | 手写 Kotlin 与 Gradle Kotlin DSL（含 `android/build-logic/`）的零警告编译、ktlint、Android Lint 与 JVM 单元测试（含 `:startup:core`、`:startup:ksp`、`:worker:ksp`、`:sys:display`） |

```sh
# 自动格式化
bazel run //bazel/lint:format                # Go / Rust / C++
android/gradlew -p android ktlintFormat      # Kotlin / Gradle Kotlin DSL

# 完整质量门
bazel test //...
android/gradlew -p android qualityCheck --warning-mode fail

# 定点子集
bazel test //host/devtools/...               # devtools 格式、类型检查与宿主测试
bazel test //runtime/shim/...                # shim 宿主单测与 Clippy
bazel test //bazel/lint/...                  # rustfmt 与依赖单一来源门禁
```

工具版本由 [MODULE.bazel](../../MODULE.bazel)、[MODULE.bazel.lock](../../MODULE.bazel.lock)、[android/gradle/libs.versions.toml](../../android/gradle/libs.versions.toml) 与 [android/gradle.properties](../../android/gradle.properties) 固定。

## CI 流程

GitHub Actions（`.github/workflows/ci.yml`）在主分支推送、拉取请求和手动触发时并行运行 `bazel-host-tests` 与 `android-apk` 两个作业：

1. 释放 GitHub 托管 runner 磁盘空间，按 `android/gradle.properties` 声明版本安装所需的 Android NDK、CMake 与 SDK Platform，拉取 `3rdparty/moby` 版本标签；
2. 恢复 Bazel 仓库缓存并生成临时 `.bazelrc.user`：若仓库配置了 `secrets.BUILDBUDDY_API_KEY`，自动启用 BuildBuddy RBE（`--config=rbe`，`bazel-host-tests` 使用 `--remote_download_minimal`，`android-apk` 使用 `--remote_download_toplevel`，同时内置 `build.remote.cache` 插件直连 BuildBuddy gRPC 共享 Gradle 缓存，并附带 CI 元数据与 BES 链接；仅 `main` 推送允许 `--remote_upload_local_results=true`）；外部 fork PR 或未配置密钥时自动回退到 GitHub runner 本地执行（并保留通过仓库变量 `BAZEL_REMOTE_CACHE` 与内置 `build.remote.cache` 插件共享 gRPC/HTTP(S) 远程缓存的能力）；
3. `bazel-host-tests` 运行 `bazel test --build_tests_only --test_output=errors //...`，覆盖全部跨语言格式、静态分析与宿主测试；
4. `android-apk` 运行 `android/gradlew -p android qualityCheck :app:assembleDebug :app:assembleDebugAndroidTest --warning-mode fail`，随后直接解包校验 `android/app/build/outputs/apk/debug/app-debug.apk`：断言全部 9 个项目原生 `.so` 存在且所有 `PT_LOAD` 段满足 16 KB 对齐，断言拍平后的 `assets/mnt/{audio,display,docker,graphics,sysroot,xta64}/`、`assets/ui-image.{json,tar}` 与 `assets/host/devtools` 齐全，且不存在任何旧式 `assets/mnt/files/`、`assets/mnt/mainfest.json` 或 `assets/mnt/manifests/` 路径。

同一拉取请求有新提交时，GitHub 会取消旧检查；主分支已启动的检查会跑完，期间多次推送只保留最新一次排队。

## 例外与覆盖边界

质量规则本身在 [AGENTS.md](../../AGENTS.md#4-质量) 维护。Android Lint 口径由 `android/build-logic/` 的约定插件统一配置：警告即错误，SDK/依赖升级提示保留为信息级报告，不自动改变目标 SDK 或工具链。

- 原版 systrap 的汇编入口、序列化钩子和特定宿主指针转换按 `.golangci.yml` 的具体规则保留；Rust 的局部例外就地写明原因，例如保持发布后节点地址稳定的 Box、dynasm 生成的寄存器转换。
- `rosetta_mobile_assets` 资源后端要求 APK 进程里的 JVM，宿主上只做编译与打包校验，由设备测试实测覆盖。
