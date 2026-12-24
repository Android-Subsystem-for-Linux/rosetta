# 质量检查

[文档目录](../README.md) · [构建](building.md) · [测试](../testing/overview.md) · [术语表](../guide/glossary.md)

**提交前运行统一质量门：`bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release`。它覆盖全部语言格式、静态分析、ELF 与 APK 二进制契约、依赖单一来源并运行全部宿主单元测试；需要 Android 设备的验证不在其中，入口见[测试](../testing/overview.md#测试层次)。**

```mermaid
flowchart TB
    Source["手写源码（Go / Rust / Python / C++ / Kotlin）"] --> BazelGate["统一质量门：bazel test --build_tests_only //...<br/>格式 · Clippy/Lint/mypy/ktlint/Qodana · 宿主单测<br/>16KB 页对齐 · API 29 符号 · 依赖单一来源审计"]
    BazelGate --> Apk["出包与产物审计<br/>//app:rosetta_debug · //app:rosetta_release"]
```

## 全语言格式、静态分析与宿主单测

| 语言 / 领域 | 静态检查与格式门禁 | 宿主单元测试覆盖 |
|---|---|---|
| **Go** | `golangci-lint`（`gofmt`/`govet`/`staticcheck`/`ineffassign`/`unused`/`errcheck`）覆盖单根 `go.mod` 全仓包：`contracts/abi/go/{hosted,netring}`、`framework/{container/go/mountspec,decorfs,foundation/go/{logcat,proctitle},gobind/go,netstack/{netring,gateway}}`、`runtime/sentry/go`、`runtime/engine/go` 全包（`golangci_lint_test`）、`tests/{guest-erofs,hosted,interop}` 与宿主工具/测试（`go_tools_lint_test`，含 `tools/gobind/go` 与 `tools/goexport`） | `tools/{erofs-packer,gobind/go}`（指令/方向分析与生成物语法/类型检查单测）、`tests/{devtools,guest-erofs,interop}`（`tests/guest-erofs` 校验 `//guest:core_erofs` 宿主布局与 QEMU ARM64 挂载；`tests/interop` 运行 Go Sentry 扩展 ↔ Rust `bluetooth`/`camera`/`tpm` 宿主互操作黑盒测试）、`contracts/abi/go/{hosted,netring}`、`framework/{decorfs,gobind/go,netstack/{netring,gateway}}`（`framework/decorfs:decorfs_test` 在非 root Linux 宿主运行，`internal/statx` 跨平台运行）、`framework/container/go/mountspec`、`runtime/engine/go/internal/{layer,network}` 及 Linux 兼容 `runtime/sentry/go` 包（`assets`、`fsimpl/decorfs` VFS 单测、`hosted/*`、`extensions/{binfmt,bluetooth,ntsync,v4l2,vinput,vtpm,internal/hostdev}` 纯 Go 单测） |
| **Rust**（40 个目标） | `//bazel/lint:rustfmt_test`、`//bazel/lint:no_handwritten_c_ffi`（`//tools/ffi-lint` 基于 `syn` 禁止手写 C/C++ FFI，仅放行 `global_asm!`、`#[cxx::bridge]` 与 `bindings/mimalloc/src/lib.rs`）与全量 Clippy（`-Dwarnings`） | 覆盖全部 Rust crate：`contracts/abi/rust/{input,kms,shim}`、`contracts/dbus`、`bindings/{adrenotools,bluez/rust,game-activity,libtpms,libyuv,mimalloc,oboe,pulseaudio,zstd}`、`framework/{dbus,foundation/rust/{core,jni},media,ndk}`、`runtime/{audio,bluetooth,camera,codec,core,tpm}/rust`、`runtime/display/rust/{server,client}`、`guest/{codec/vaapi,graphics/{agent,drm-uapi,egl,gbm},xta64}`、`tests/graphics`、`tools/*` 与 `bazel/toolchains/smoke` |
| **C / C++** | `//bazel/lint:clang_format_test`（NDK `clang-format --dry-run -Werror` 覆盖全仓自研 `.c`/`.cc`/`.cpp`/`.h`/`.hpp`） | 宿主无 GPU C++ 单测：`//runtime/display/rust/server:gfxstream_glsl_tests`（7 项）与 `//guest/graphics:mobileglues_tests`（4 项） |
| **Starlark** | `//bazel/lint:buildifier_test`（跨平台惰性工具链检查全仓 `BUILD.bazel`/`MODULE.bazel`/`.bzl`，排除 `3rdparty/`） | — |
| **Python** | `//bazel/lint:ruff_check_test` / `ruff_format_test`；`mypy --strict` 覆盖 `devtools/python/common`、`devtools/python/cli`（含 `*_pb2.pyi`）、`tests/device` 与 `py_scripts_typecheck_test`（全部独立构建/审计脚本） | `//devtools/python/common:common_test`（`pytest`）、`//devtools/python/cli:devtools_host_test`（`devtools-tests` Fat APE 套件）与 `//tests/device:device_test`（`pytest`） |
| **Kotlin 与 Android** | `-Wextra -Werror`、KSP2/Hilt/Room 编译期检查、`ktlint_test`、全仓 Qodana JVM Community K2 语义与数据流分析（`//bazel/lint:kotlin_inspect_test`，含 `KotlinConstantConditions`、协程与标准库/KDoc 检查）、全仓未使用符号与只写属性分析（`//bazel/lint:kotlin_unused_symbols_test`）、Android Lint `-Wall -Werror`（`android_lint_test`，内嵌 `tools/lint-bridge/checks` 团队策略检查含 `ForbiddenImport` 与 `DefaultLocale`） | 全仓 JVM 单元测试与跨边界宿主集成测试：`app/base`、`app/display`、`framework/{foundation/kotlin（含 ApkServiceLoaderTest / RuntimePermissionRegistryTest / SplitComponentFactoryTest / SystemCleanerTest / ProcessContextTest）,gobind/kotlin（GoRuntimeTest）,grpcjsb/kotlin（GrpcJsbServerTest / WebViewBridgeHelpersTest）,hilt（FeatureHiltBridgeTest）,startup/*,process/*（含 RoleFactoryRegistryTest）}`、`runtime/{audio,bluetooth,camera,codec,core（ContainerDriverRegistryTest）,engine（EngineContainerHostTest）,tpm}/kotlin`、`runtime/display/kotlin/{server,client}`、`tools/{apk-packer（FeatureSplitPackerTest）,hilt-bridge（FeatureHiltBytecodeRewriterTest / HiltFeatureBridgeGeneratorTest）,lint-bridge/{.,checks,unused-symbols},gobind/kotlin（kotlin_poet_emitter_test）}`、`tests/gobind/kotlin`（真实 JVM ↔ Go `c-shared` `.so`/`.dylib` 的 `gobind_jna_integration_test` 15 项边界场景）与 `tests/hilt`（全组件 Split Hilt 2.61 端到端单测） |
| **TypeScript** | `@aspect_rules_ts` `ts_project` 严格类型检查（`strict` + `verbatimModuleSyntax` + `noUncheckedIndexedAccess`）与 `@aspect_rules_esbuild` `chrome74` 打包校验 | `//framework/grpcjsb/ts:{grpcjsb_ts_test,grpcjsb_typecheck_typecheck_test}`（全 4 种 gRPC 调用类型、Metadata、`AbortSignal`、`ArrayBuffer` 与降级 Base64 传输）与 `//app/shell-bridge:{shell_bridge_ts_test,shell_bridge_typecheck_typecheck_test}`（`DashboardHostService` 流式命令与二进制下载） |

## 二进制、APK/AAB 与依赖审计

| 审计目标 | 强制校验的不变量 |
|---|---|
| `android_elf_audit` | 全部 Android 原生 `.so`（30 个仓库构建库）`PT_LOAD` 16 KB 页对齐（`p_align >= 0x4000`）、`DT_SONAME` 与零超 API 29 动态符号 |
| `bluez_license_audit_test` | `//bindings/bluez:bluez_license_audit_test` 校验 `libbluez_shared.so` 仅编译上游 BlueZ `LGPL-2.1-or-later` 源码，禁止任何 GPL-2.0+ 路径或头文件 |
| `guest_elf_audit` | `guest/graphics`、`guest/codec`（`libasl.codec.vaapi.so`）与 `guest/xta64`（`boot`）：GLIBC ≤ 2.38、无 `DF_STATIC_TLS` / `DT_RUNPATH`、合规 `DT_RPATH`、符号隔离、Zink `NT_GNU_BUILD_ID` 与零 `libc++.so.1` |
| `//app:rosetta_*_audit_test` & `//tests/split-smoke:*_audit_test` | Debug/Release `base` APK（禁含 6 扩展 `.so`、CameraX JNI、`features/*.erofs` 与 `host/`，必含 `assets/grpcjsb/bootstrap.js` 与 `assets/dashboard/shell_bridge.js`）、7 个独立 `split_<name>` APK（含 `split_devtools`，16 KB `.so`/`erofs`、v3 签名、零与 `base` 重复 DEX 类、SPI 迁至 `assets/asl-services/<name>/`）、全量单包 APK 与 8 模块 AAB（`bundletool validate` + `bundletool build-apks` 逐模块校验）、512 `:employee`、聚合 FGS 清单、`RoleFactory`/`RuntimePermission`/`ContainerDriver`/`ActivityOverride`/`FeatureHiltContributor`/`DashboardServiceContributor`/`MainStageContributor` SPI 与 `baseline.prof{,m}` |
| `//bazel/lint:no_duplicate_deps` | 外部依赖单一来源、`rules_python` 唯一宿主 CPython 版本、`cosmo-python` 闭包纯 Python wheel 约束、`Cargo.lock` 禁 `protoc-bin-vendored` 与 `android_versions.bzl` ↔ `MODULE.bazel` 版本一致（含 `@android_maven` 与 `@build_tools_maven` 统一锁定 JNA `5.19.1`） |
| `//bazel/lint:repo_layout_test` | 12 顶层分类白名单、模块内二级语言标准命名、Kotlin `src/*/kotlin/` 源根、`docs/` 零构建文件与 `对应代码：` 路径存活、`AGENTS.md` ↔ `CLAUDE.md` 与根索引表双射、全仓顶层依赖无环 DAG 及 `tests/device` 目标防腐校验 |

```sh
# 统一自动格式化（Go / Rust / Python / C++ / Kotlin / Starlark）
bazel run --config=local //bazel/lint:format

# 完整质量门与 APK 构建
bazel test --build_tests_only //...
bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_android_test //app/benchmark:benchmark_apk

# 定点子集
bazel test //devtools/python/common/... //devtools/python/cli/... //tests/device/...  # Python Monorepo 单测与 mypy --strict
bazel test //runtime/executor/rust/...                                  # shim 宿主单测与 Clippy
bazel test //app:all                                                    # App Lint、ktlint、Debug/Release APK 审计
bazel test //bazel/lint/...                                             # buildifier、clang-format、ruff、py_scripts_typecheck、go_tools_lint、rustfmt、手写 C FFI、Qodana K2 检查、未使用符号、依赖单一来源与仓库布局门禁
```

工具版本由 [MODULE.bazel](../../MODULE.bazel)、[MODULE.bazel.lock](../../MODULE.bazel.lock)、[bazel/toolchains/android_versions.bzl](../../bazel/toolchains/android_versions.bzl)、[android_maven_install.json](../../android_maven_install.json) 与 [build_tools_maven_install.json](../../build_tools_maven_install.json) 固定。

## CI 流程

GitHub Actions（`.github/workflows/ci.yml`）在主分支推送、拉取请求和手动触发时运行统一作业 `bazel-ci`：

1. 释放 GitHub 托管 runner 磁盘空间并拉取 `3rdparty/moby` 版本标签；检测是否配置了 `secrets.BUILDBUDDY_API_KEY`；
2. 恢复 Bazel 仓库缓存并生成临时 `.bazelrc.user`：配置了密钥时启用 BuildBuddy RBE（`--config=rbe` 与 `--remote_download_minimal`，附带 CI 元数据与 BES 链接；仅 `main` 推送允许 `--remote_upload_local_results=true`），**直接跳过** runner 本地 `setup-java` 与 `sdkmanager` 安装；外部 fork PR 或未配置密钥时安装 JDK 21 与 `bazel/toolchains/android_versions.bzl` 声明的 Android SDK/NDK 并回退到 GitHub runner 本地执行（保留通过仓库变量 `BAZEL_REMOTE_CACHE` 共享远程缓存的能力）；
3. 运行 `bazel test --build_tests_only --test_output=errors //...`（含全部跨语言格式、静态分析、宿主单测、Android Lint `-Wall -Werror`、Qodana、未使用符号、ktlint 以及 `//app:rosetta_{debug,release}_audit_test` 与 `//app:rosetta_{debug,release}_aab_audit_test` 完整 APK/AAB 审计）、`bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_debug_aab //app:rosetta_release_aab //app:rosetta_android_test //app/benchmark:benchmark_apk` 以及按需工具/测试件交叉编译回归检查（`//tests/device:device`、`//tests/ntsync:all_bins`、`//tests/bench/cpu:all`、`@box64_src//:box64_native`、`@box64_src//:official_tests_manifest`、`//tests/upstream:policy_json`；RBE 模式下同时校验 `//tests/upstream:bundle_{arm64,x86_64}`）。

同一拉取请求有新提交时，GitHub 会取消旧检查；主分支已启动的检查会跑完，期间多次推送只保留最新一次排队。

## 例外与覆盖边界

质量规则本身在 [AGENTS.md](../../AGENTS.md#4-质量) 维护。Kotlin 的各项检查按输入划分。

| 检查 | 输入与范围 |
|---|---|
| Kotlin 编译器 | 共享工具链用 `-Wextra -Werror`（`strict_kotlinc_options`）编译全部手写源码以及 `gobind` 生成的纯 Kotlin 绑定与共享运行时。纯 UniFFI 和 gRPC 绑定独立编译，仅启用常规 `-Werror`，不参与源码检查。KSP 必须与引用它的 Kotlin 源码一起编译，KotlinPoet 的显式可见性与 Room 的 SQL 参数索引例外只写入生成文件。 |
| Qodana JVM Community | 由 [Bazel 规则](../../bazel/rules/kotlin_inspect.bzl)、[Qodana 桥接](../../tools/lint-bridge/src/main/kotlin/buildtools/lint/QodanaBridgeMain.kt) 与 [规则集](../../bazel/lint/qodana.yaml) 经单一全仓测试 `//bazel/lint:kotlin_inspect_test` 驱动，支持 RBE（Linux x86_64）及 macOS/Linux/Windows 6 平台自包含工具链（`//bazel/toolchains/qodana:all`）无状态离线运行（`--air-gapped`）。直接把各 `kotlin_analysis_target` 导出的源码、传递编译类路径、friend 路径与编译器插件（映射至 Qodana 内置 Compose/Parcelize/Serialization 插件）投影为独立 JPS 工程，启用 IntelliJ K2 数据流分析（`KotlinConstantConditions`、`KotlinUnreachableCode`、`EmptyRange` 等）、协程缺陷（`SuppressedCancellationException`、`SuspiciousImplicitCoroutineScopeReceiverAccess`、`SuspendCoroutineLacksCancellationGuarantees` 等）、`HasPlatformType` 与 `KDocUnresolvedReference` 等高信号检查，强制 `qodana.sanity.results == 0` 且任意发现即失败。IDE 桥接插件（`tools/gradle-bridge`）由 Gradle 自身编译并启用 `extraWarnings` / `allWarningsAsErrors` 与 `ktlint_test`，不在 Bazel 中重复拉取 Gradle 发行包。 |
| 未使用符号与只写属性 | `//bazel/lint:kotlin_unused_symbols_test`（[规则](../../bazel/rules/kotlin_unused_symbols.bzl)与 [分析器](../../tools/lint-bridge/unused-symbols/)）复用 Android Lint 自带的 Kotlin Standalone Analysis API 与 ASM 字节码扫描，按 target 并行索引全仓 Kotlin 声明（含 `private`、effective-private、`internal`、`protected`、`public`）及生成字节码/SPI 入口，检测全仓未引用符号、死循环私有代码与只写不读 `var`。 |
| Android Lint | 由 [Bazel 规则](../../bazel/rules/android_lint.bzl) 和 [Lint 桥接](../../tools/lint-bridge/src/main/kotlin/buildtools/lint/LintBridgeMain.kt) 统一传入 `-Wall -Werror --exitcode`，并自动加载自定义策略插件 [KotlinPolicyDetector](../../tools/lint-bridge/checks/src/main/kotlin/buildtools/lint/checks/KotlinPolicyDetector.kt)（禁止生产代码私建 `HandlerThread`/线程池的 `ForbiddenImport`、生产 `!!`、显式 GC、`String` 引用相等、吞异常、`printStackTrace`、`finally` 中 `return`/`throw`/未包 `NonCancellable` 的挂起调用、`GlobalScope`、`Thread.sleep` 与 `DefaultLocale`）。规则通过 `android_sdk_extras_toolchain` 的 `lint_platform_data` 将 Android SDK `data/api-versions.xml` 与 `source.properties` 纳入沙箱 runfiles，`LintBridgeMain` 生成 `project.xml` 前强校验 `api-versions.xml` 存在，确保 `NewApi` 检查不会在 `minSdk=29` 下静默跳过。排除与 Bazel 无关的 Gradle 版本、ChromeOS 等提示和要求放宽私有成员可见性的 `SyntheticAccessor`。 |

- Go 侧无平台豁免规则；Rust 的局部例外就地写明原因，例如保持发布后节点地址稳定的 Box、dynasm 生成的寄存器转换。
- Android 进程内 `ProxyAssetFds` 资产交付链路依赖系统 `StorageManager`/AppFuse，宿主上只做 `ResourceManager` 接口契约与打包审计，真实交付由设备仪器测试（`ProxyAssetFdsAndroidTest`）覆盖。
