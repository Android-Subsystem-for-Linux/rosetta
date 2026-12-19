# 质量检查

[文档目录](../README.md) · [构建](building.md) · [测试](../testing/overview.md) · [术语表](../guide/glossary.md)

**提交前运行统一质量门：`bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release`。它覆盖全部语言格式、静态分析、ELF 与 APK 二进制契约、依赖单一来源并运行全部宿主单元测试；需要 Android 设备的验证不在其中，入口见[测试](../testing/overview.md#测试层次)。**

```mermaid
flowchart TB
    Source["手写源码（Go / Rust / Python / C++ / Kotlin）"] --> BazelGate["统一质量门：bazel test --build_tests_only //...<br/>格式 · Clippy/Lint/mypy/ktlint/Detekt · 宿主单测<br/>16KB 页对齐 · API 29 符号 · 依赖单一来源审计"]
    BazelGate --> Apk["出包与产物审计<br/>//app:rosetta_debug · //app:rosetta_release"]
```

| 门禁 | 覆盖范围 |
|---|---|
| Go | `golangci-lint`（含 `gofmt`、`govet`、`staticcheck`、`ineffassign`、`unused`、`errcheck` 等）覆盖 `contracts/abi/{hosted,netring}` 与 `runtime/core/sentry` 全部包（`//runtime/core/sentry:golangci_lint{,_mobile}_test`）、`tests/shim-device/*` 三个设备探测包以及全仓宿主 Go 工具与集成测试（`//bazel/lint:go_tools_lint_test`）；宿主单测覆盖 `tools/erofs-packer`、`tools/gobind-bazel`、`tests/devtools`、`contracts/abi/{hosted,netring}` 与 Linux 兼容的 `runtime/core/sentry` 包（`assets`、`hosted/{files,bytestream,goasync,netring}`、`sentry/gateway`、`sentry/extensions/{binfmt,ntsync,v4l2,vinput,internal/hostdev}`、`engine/internal/layer`；`decorfs` 在非 RBE 的非 root Linux 宿主运行） |
| C / C++ | `//bazel/lint:clang_format_test`（NDK `clang-format --dry-run -Werror` 检查全仓自研 `.c`/`.cc`/`.cpp`/`.h`/`.hpp`）以及宿主无 GPU C++ 单测 `//runtime/display/native:gfxstream_glsl_tests`（7 项）与 `//guest/graphics:mobileglues_tests`（4 项） |
| Starlark / Bazel | `//bazel/lint:buildifier_test`（基于固定版本跨平台惰性工具链 `//bazel/toolchains/buildifier` 自动扫描全仓 `BUILD.bazel`、`MODULE.bazel` 与 `.bzl`，排除 `3rdparty/`，执行 `buildifier -mode=check -lint=warn` 格式与静态检查） |
| Rust | `//bazel/lint:rustfmt_test`、`//bazel/lint:no_handwritten_c_ffi`（禁止新增手写 `extern "C"` C/C++ FFI 块，仅自动放行同 crate `global_asm!`、`#[cxx::bridge]` 与单文件豁免 `framework/mimalloc/src/lib.rs`）、全量 Clippy（`-Dwarnings`）与宿主 `rust_test`，覆盖全仓全部 Rust crate（`contracts/abi/{shim,kms,video,input}`、`framework/{adrenotools,compat/ndk,foundation/native,game-activity,libyuv,mimalloc,oboe,pulseaudio,zstd}`、`runtime/core/shim`、`runtime/audio/native`、`runtime/display/{native,client/native}`、`guest/xta64`、`guest/graphics/{agent,egl,gbm,vaapi}`、`tests/graphics`、`tools/{abi-codegen,shim-cache-dict,uniffi-bindgen,xta64-bindings}` 与 `bazel/toolchains/smoke`） |
| Python（Monorepo 与独立脚本） | `//bazel/lint:ruff_check_test` 与 `//bazel/lint:ruff_format_test`（基于固定版本跨平台 Ruff 工具链检查全仓全部 Python 源码）；`mypy --strict` 覆盖 `//devtools/common:typecheck_test`、`//devtools/cli:typecheck_test`（含 `*_pb2.pyi` 与 `types-protobuf`）、`//tools/device:typecheck_test` 与 `//bazel/lint:py_scripts_typecheck_test`（全部 24 个独立构建/审计脚本）；宿主单测覆盖 `//devtools/common:common_test`（`pytest`）、`//devtools/cli:devtools_host_test`（`devtools-tests` Fat APE 套件）与 `//tools/device:device_test`（`pytest`） |
| Kotlin 与 Android | 全仓手写 Kotlin 零警告编译（`-Wextra -Werror`）、KSP2/Hilt/Room 编译期检查、ktlint（`ktlint_test`）、带类型解析的 Detekt（`detekt_test`）、Android Lint 警告即错误（`android_lint_test`）与全部 JVM 单元测试（`app`、`framework/foundation`、`framework/startup/*`、`framework/process/*`、`runtime/{audio,display}/android`） |
| 二进制、APK/AAB 与依赖审计 | 全部 Android 原生库 16 KB 页对齐（`PT_LOAD` `p_align >= 0x4000`）与 API 29 动态符号审计（`android_elf_audit` 验证动作）；`guest/graphics`（含 `asl_drv_video.so`、`asl-guest-agent` 与 Zink `NT_GNU_BUILD_ID`/零 C11 线程符号）与 `xta64` `boot` 的 `guest_elf_audit`（GLIBC ≤ 2.38、无 `DF_STATIC_TLS` / `DT_RUNPATH`、合规 `DT_RPATH`、符号隔离与零 `libc++.so.1`）；Debug/Release APK 与 AAB 产物审计（`//app:rosetta_{debug,release}_audit_test`、`//app:rosetta_{debug,release}_aab_audit_test`：`.so` 16 KB 对齐、`mnt.erofs` 16 KiB、`zipalign`/v3 签名、`bundletool validate`、512 `:employee`、`TradeFactory` SPI 与 `baseline.prof{,m}`）；以及 `//bazel/lint:no_duplicate_deps` 外部依赖单一来源与 `android_versions.bzl` ↔ `MODULE.bazel` 版本一致性检查 |

```sh
# 统一自动格式化（Go / Rust / Python / C++ / Kotlin / Starlark）
bazel run --config=local //bazel/lint:format

# 完整质量门与 APK 构建
bazel test --build_tests_only //...
bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_android_test //app/benchmark:benchmark_apk

# 定点子集
bazel test //devtools/common/... //devtools/cli/... //tools/device/...  # Python Monorepo 单测与 mypy --strict
bazel test //runtime/core/shim/...                                      # shim 宿主单测与 Clippy
bazel test //app:all                                                    # App Lint、Detekt、ktlint、Debug/Release APK 审计
bazel test //bazel/lint/...                                             # buildifier、clang-format、ruff、py_scripts_typecheck、go_tools_lint、rustfmt、手写 C FFI 与依赖单一来源门禁
```

工具版本由 [MODULE.bazel](../../MODULE.bazel)、[MODULE.bazel.lock](../../MODULE.bazel.lock)、[bazel/toolchains/android_versions.bzl](../../bazel/toolchains/android_versions.bzl)、[android_maven_install.json](../../android_maven_install.json) 与 [build_tools_maven_install.json](../../build_tools_maven_install.json) 固定。

## CI 流程

GitHub Actions（`.github/workflows/ci.yml`）在主分支推送、拉取请求和手动触发时运行统一作业 `bazel-ci`：

1. 释放 GitHub 托管 runner 磁盘空间并拉取 `3rdparty/moby` 版本标签；检测是否配置了 `secrets.BUILDBUDDY_API_KEY`；
2. 恢复 Bazel 仓库缓存并生成临时 `.bazelrc.user`：配置了密钥时启用 BuildBuddy RBE（`--config=rbe` 与 `--remote_download_minimal`，附带 CI 元数据与 BES 链接；仅 `main` 推送允许 `--remote_upload_local_results=true`），**直接跳过** runner 本地 `setup-java` 与 `sdkmanager` 安装；外部 fork PR 或未配置密钥时安装 JDK 21 与 `bazel/toolchains/android_versions.bzl` 声明的 Android SDK/NDK 并回退到 GitHub runner 本地执行（保留通过仓库变量 `BAZEL_REMOTE_CACHE` 共享远程缓存的能力）；
3. 运行 `bazel test --build_tests_only --test_output=errors //...`（含全部跨语言格式、静态分析、宿主单测、Android Lint `-Wall -Werror`、Detekt、ktlint 以及 `//app:rosetta_{debug,release}_audit_test` 与 `//app:rosetta_{debug,release}_aab_audit_test` 完整 APK/AAB 审计）、`bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_debug_aab //app:rosetta_release_aab //app:rosetta_android_test //app/benchmark:benchmark_apk` 以及按需工具/测试件交叉编译回归检查（`//tools/device:device`、`//tests/ntsync:all_bins`、`//tests/bench/cpu:all`、`@box64_src//:box64_native`、`@box64_src//:official_tests_manifest`、`//tests/upstream:policy_json`；RBE 模式下同时校验 `//tests/upstream:bundle_{arm64,x86_64}`）。

同一拉取请求有新提交时，GitHub 会取消旧检查；主分支已启动的检查会跑完，期间多次推送只保留最新一次排队。

## 例外与覆盖边界

质量规则本身在 [AGENTS.md](../../AGENTS.md#4-质量) 维护。Kotlin 的各项检查按输入划分。

| 检查 | 输入与范围 |
|---|---|
| Kotlin 编译器 | 共享工具链用 `-Wextra -Werror` 编译手写源码。纯 UniFFI 和 gRPC 绑定独立编译，仅启用常规 `-Werror`，不参与源码检查。KSP 必须与引用它的 Kotlin 源码一起编译，KotlinPoet 的显式可见性与 Room 的 SQL 参数索引例外只写入生成文件。 |
| Detekt | [规则集](../../bazel/lint/detekt.yml)按编译目标检查 Bazel 构建的手写 Kotlin，使用完整类型解析、目标的传递编译类路径和生成类型，警告即失败。IDE 桥接插件（`tools/gradle-bridge`）由 Gradle 自身编译并启用 `extraWarnings` / `allWarningsAsErrors` 与 `ktlint_test`，不在 Bazel 中重复拉取 Gradle 发行包。覆盖私有成员、参数和变量的使用、不可达代码、空值、类型转换、协程以及禁止生产代码私建 `HandlerThread`/线程池（`ForbiddenImport`）等检查。跨模块 `internal`、`public` 符号的可达性不在检查范围内。 |
| Android Lint | 由 [Bazel 规则](../../bazel/rules/android_lint.bzl) 和 [Lint 桥接](../../tools/lint-bridge/LintBridgeMain.kt) 统一传入 `-Wall -Werror --exitcode`。规则通过 `android_sdk_extras_toolchain` 的 `lint_platform_data` 将 Android SDK `data/api-versions.xml` 与 `source.properties` 纳入沙箱 runfiles，`LintBridgeMain` 生成 `project.xml` 前强校验 `api-versions.xml` 存在，确保 `NewApi` 检查不会在 `minSdk=29` 下静默跳过。排除与 Bazel 无关的 Gradle 版本、ChromeOS 等提示和要求放宽私有成员可见性的 `SyntheticAccessor`。 |

Detekt 通过 `KtJvmInfo.module_jars` 还原测试目标的 `internal` 访问权限。Bazel 从实际 Kotlin 目标读取编译器插件及其选项。针对[上游独立分析器未加载编译器插件的问题](https://github.com/detekt/detekt/issues/7531)，[Detekt 补丁](../../bazel/patches/detekt_analysis.patch)在 Kotlin 分析会话中注册这些插件，使 Parcelize 方法和序列化器参与类型解析。解析错误直接报告源码位置并使门禁失败。

CLI 与补丁源码取自 `MODULE.bazel` 中同一 Detekt 版本。Bazel 从发行包移除补丁覆盖的类，仅编译对应的三个源文件。升级 Kotlin 或 Detekt 时需一起核对分析 API 和插件兼容性。

- Go 侧无平台豁免规则；Rust 的局部例外就地写明原因，例如保持发布后节点地址稳定的 Box、dynasm 生成的寄存器转换。
- `asl_mobile_assets` 资源后端要求 APK 进程里的 JVM，宿主上只做编译与打包校验，由设备测试实测覆盖。
