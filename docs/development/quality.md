# 质量检查

[文档目录](../README.md) · [构建](building.md) · [测试](../testing/overview.md) · [术语表](../guide/glossary.md)

**提交前运行统一质量门：`bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release`。它覆盖全部语言格式、静态分析、ELF 与 APK 二进制契约、依赖单一来源并运行全部宿主单元测试；需要 Android 设备的验证不在其中，入口见[测试](../testing/overview.md#测试层次)。**

```mermaid
flowchart TB
    Source["手写源码（Go / Rust / Python / C++ / Kotlin）"] --> BazelGate["统一质量门：bazel test --build_tests_only //...<br/>格式 · Clippy/Lint/mypy/ktlint · 宿主单测<br/>16KB 页对齐 · API 29 符号 · 依赖单一来源审计"]
    BazelGate --> Apk["出包与产物审计<br/>//app:rosetta_debug · //app:rosetta_release"]
```

| 门禁 | 覆盖范围 |
|---|---|
| Go | `golangci-lint`（`govet`、`staticcheck`、`ineffassign`、`unused`、`errcheck`）覆盖 `runtime/core/sentry` 全部包；宿主单元测试覆盖 `tools/device`、`tools/gobind-bazel`、`tools/hosted-abi`、`tools/systrap-sync`、`tests/devtools` 以及 Linux 兼容的 `runtime/core/sentry` 包（`hosted/{files,control,bytestream}`、`sentry/gateway`、`sentry/extensions/{binfmt,ntsync}`、`engine/internal/layer`；`decorfs` 在非 root Linux 宿主运行） |
| Rust | `//bazel/lint:rustfmt_test`、全量 Clippy（`-Dwarnings`）与宿主 `rust_test`，覆盖 `contracts/shim-abi`、`runtime/core/shim`、`runtime/audio/native`、`runtime/display/native`、`guest/xta64`、`guest/graphics`（`egl`、`gbm`、`gles`）、`tools/xta64-*` 与 `tests/bench/a64bench` |
| Python（`devtools/cli`） | `//devtools/cli:typecheck_test`（`mypy --strict`，含 `*_pb2.pyi` 与 `types-protobuf` 离线校验）与 `//devtools/cli:devtools_host_test`（`devtools-tests` Fat APE 宿主测试套件） |
| Kotlin 与 Android | 全仓手写 Kotlin 零警告编译（`-Werror`）、KSP2/Hilt/Room 编译期检查、ktlint（`ktlint_test`）、Android Lint 警告即错误（`android_lint_test`）与全部 JVM 单元测试（`framework/startup/*`、`framework/worker/*`、`runtime/display/android`） |
| 二进制、APK 与依赖审计 | 全部 Android 原生库的 16 KB 页对齐（`PT_LOAD` `p_align >= 0x4000`）与 API 29 动态符号审计（`elf_audit_test`），`guest/graphics` 全量客体共享库的 GLIBC ≤ 2.38 / 无 `DF_STATIC_TLS` / `DT_RPATH` 与符号隔离审计（含 `asl_drv_video.so`），`xta64` `boot` 零 `libc++.so.1` 断言，Debug/Release APK 全量 `.so` 16 KB 对齐、构建派生存储资产、签名/16 KB `zipalign`、512 `:worker` 服务、`RoleFactory` SPI 与 `baseline.prof{,m}` 不变量审计（`//app:rosetta_*_audit_test`），以及 `//bazel/lint:no_duplicate_deps` 外部依赖单一来源检查 |

```sh
# 统一自动格式化（Go / Rust / C++ / Kotlin）
bazel run --config=local //bazel/lint:format

# 完整质量门与 APK 构建
bazel test --build_tests_only //...
bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_android_test //app/benchmark:benchmark_apk

# 定点子集
bazel test //devtools/cli/...                  # devtools CLI 类型检查与 Fat APE 宿主测试
bazel test //runtime/core/shim/...             # shim 宿主单测与 Clippy
bazel test //app:all                           # App Lint、ktlint、Debug/Release APK 审计
bazel test //bazel/lint/...                    # rustfmt 与依赖单一来源门禁
```

工具版本由 [MODULE.bazel](../../MODULE.bazel)、[MODULE.bazel.lock](../../MODULE.bazel.lock)、[bazel/toolchains/android_versions.bzl](../../bazel/toolchains/android_versions.bzl)、[android_maven_install.json](../../android_maven_install.json) 与 [build_tools_maven_install.json](../../build_tools_maven_install.json) 固定。

## CI 流程

GitHub Actions（`.github/workflows/ci.yml`）在主分支推送、拉取请求和手动触发时运行统一作业 `bazel-ci`：

1. 释放 GitHub 托管 runner 磁盘空间并拉取 `3rdparty/moby` 版本标签；检测是否配置了 `secrets.BUILDBUDDY_API_KEY`；
2. 恢复 Bazel 仓库缓存并生成临时 `.bazelrc.user`：配置了密钥时启用 BuildBuddy RBE（`--config=rbe` 与 `--remote_download_minimal`，附带 CI 元数据与 BES 链接；仅 `main` 推送允许 `--remote_upload_local_results=true`），**直接跳过** runner 本地 `sdkmanager` 安装；外部 fork PR 或未配置密钥时安装 `bazel/toolchains/android_versions.bzl` 声明的 Android SDK/NDK/CMake 并回退到 GitHub runner 本地执行（保留通过仓库变量 `BAZEL_REMOTE_CACHE` 共享远程缓存的能力）；
3. 运行 `bazel test --build_tests_only --test_output=errors //...`（含全部跨语言格式、静态分析、宿主单测、Android Lint `-Werror`、ktlint 以及 `//app:rosetta_debug_audit_test` / `//app:rosetta_release_audit_test` 完整 APK 审计）与 `bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_debug_aab //app:rosetta_release_aab //app:rosetta_android_test //app/benchmark:benchmark_apk`。

同一拉取请求有新提交时，GitHub 会取消旧检查；主分支已启动的检查会跑完，期间多次推送只保留最新一次排队。

## 例外与覆盖边界

质量规则本身在 [AGENTS.md](../../AGENTS.md#4-质量) 维护。Android Lint 口径由 `//bazel/rules:android_lint.bzl` 与 `//tools/lint-bridge` 统一配置：警告即错误，SDK/依赖升级提示保留为信息级报告，不自动改变目标 SDK 或工具链。

- 原版 systrap 的汇编入口、序列化钩子和特定宿主指针转换按 `.golangci.yml` 的具体规则保留；Rust 的局部例外就地写明原因，例如保持发布后节点地址稳定的 Box、dynasm 生成的寄存器转换。
- `rosetta_mobile_assets` 资源后端要求 APK 进程里的 JVM，宿主上只做编译与打包校验，由设备测试实测覆盖。
