# 质量检查

[文档目录](../README.md) · [构建](building.md) · [测试](../testing/overview.md) · [术语表](../guide/glossary.md)

**提交前运行统一质量门：`bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release`。** 它覆盖全语言格式、静态分析、ELF/PE 与 APK/AAB 二进制契约、依赖单一来源与全部宿主单元测试；需要 Android 设备的验证入口见[测试](../testing/overview.md#测试层次)。

```mermaid
flowchart TB
    Source["手写源码（Go / Rust / Python / C++ / Kotlin / TS）"] --> BazelGate["统一质量门：bazel test --build_tests_only //...<br/>格式 · Clippy/Lint/mypy/ktlint/Qodana · 宿主单测<br/>ELF 16KB / PE / 依赖单一来源 / 仓库布局审计"]
    BazelGate --> Apk["出包与产物审计<br/>//app:rosetta_debug · //app:rosetta_release"]
```

## 全语言格式、静态分析与宿主单测

各门禁的完整目标清单单一维护在 [bazel/lint/BUILD.bazel](../../bazel/lint/BUILD.bazel)，下表汇总职责与范围：

| 语言 / 领域 | 静态检查与格式门禁 | 宿主单元测试覆盖 |
|---|---|---|
| **Go** | `golangci-lint`（`gofmt`/`govet`/`staticcheck`/`ineffassign`/`unused`/`errcheck`）覆盖单根 `go.mod` 全仓包与宿主工具（`go_tools_lint_test`）。 | `contracts/abi/go/*`、`framework/{container/go/mountspec,decorfs,gobind/go,netstack}`、`runtime/{engine,sentry}/go` Linux 兼容包、`tools/{erofs-packer,gobind/go}` 与 `tests/{guest-erofs,interop}`。 |
| **Rust** | `rustfmt_test`、全量 Clippy（`-Dwarnings`）与 `no_handwritten_c_ffi`（`_RUST_2024_TARGETS`；`global_asm!` 扫描含 `guest/xta64/wine` 与 `runtime/executor/rust`，仅放行 `#[cxx::bridge]` 与 `mimalloc`）。 | 全仓 Rust crate：`contracts/*`、`bindings/*`、`framework/*`、`runtime/{audio,bluetooth,camera,codec,graphics,executor,inference,tpm}/rust`、`guest/{codec/vaapi,graphics/*,xta64/{linux,wine}}`、`tests/graphics` 与 `tools/*`。 |
| **C / C++** | `clang_format_test`（NDK `clang-format --dry-run -Werror` 覆盖全仓自研 C/C++ 源码与头文件）。 | 宿主无 GPU 单测：`//runtime/graphics/rust/server:gfxstream_glsl_tests`（6 项）与 `//guest/graphics:mobileglues_tests`（4 项）。 |
| **Starlark** | `buildifier_test`（跨平台惰性工具链检查全仓 `BUILD.bazel`/`MODULE.bazel`/`.bzl`，排除 `3rdparty/`）。 | — |
| **Python** | `ruff_check_test` / `ruff_format_test` 覆盖 `devtools/python/*`、`tests/{device,inference}` 与构建脚本；`mypy --strict` 覆盖以上包及 `py_scripts_typecheck_test`（含 `tests/inference` 打包脚本）。 | `//devtools/python/common:common_test`、`//devtools/python/cli:devtools_host_test`（Fat APE）与 `//tests/device:device_test`。 |
| **Kotlin 与 Android** | `-Wextra -Werror`、KSP2/Hilt/Room 检查、`ktlint_test`、Qodana K2（`kotlin_inspect_test`）、未使用符号分析（`kotlin_unused_symbols_test`）与 Android Lint（`-Wall -Werror`）。 | 全仓 JVM 单测：`app/{base,graphics}`、`framework/{container/kotlin,foundation,gobind,grpcjsb,hilt,process,startup}`、`runtime/*/kotlin`（含 `sentry`/`executor`/`inference`）、`tools/*`、`tests/gobind/kotlin`（15 项 JNA 集成）与 `tests/hilt`。 |
| **TypeScript** | `@aspect_rules_ts` 严格检查（`strict` + `verbatimModuleSyntax` + `noUncheckedIndexedAccess`）与 `@aspect_rules_esbuild` `chrome74` 打包校验。 | `//framework/grpcjsb/ts:grpcjsb_ts_test`（4 种 gRPC 调用、`AbortSignal`、二进制/Base64 传输）与 `//app/webui/ts`（含迁移后的 `shell.test.ts`）。 |

## 二进制、APK/AAB 与依赖审计

| 审计目标 | 强制校验的不变量 |
|---|---|
| `android_elf_audit` | 审计全部仓库构建、NDK 与预编译 ORT/QNN/NeuroPilot `.so`：16 KB `PT_LOAD` 对齐、零 `DF_STATIC_TLS`、`DT_SONAME`（豁免 `dlopen`-only 插件如 `libonnxruntime_providers_qnn.so`）与零超 API 29 符号（含 `vendor_native_stub` 厂商符号闭包）。 |
| `pe_audit` | `//bazel/rules:pe_audit.bzl`（NDK `llvm-readobj`）审计 `asl.xtajit64.dll`（ARM64EC、CHPE v2 `LoadConfig` 与 `RedirectionMetadata`、20 项 `.def` 导出、仅 `ntdll.dll` 导入）与 `asl.xtajit.dll`（ARM64、22 项 `.def` 导出、仅 `ntdll.dll`/`wow64.dll` 导入）。 |
| `bluez_license_audit_test` | `//bindings/bluez:bluez_license_audit_test` 校验 `libbluez_shared.so` 仅编译上游 BlueZ `LGPL-2.1-or-later` 源码，禁止任何 GPL-2.0+ 路径或头文件。 |
| `guest_elf_audit` | 覆盖 `guest/{graphics,codec,xta64}` 客体二进制：校验 GLIBC ≤ 2.38、无 `DF_STATIC_TLS` / `DT_RUNPATH`、合规 `DT_RPATH`、符号隔离、Zink `NT_GNU_BUILD_ID` 与零 `libc++.so.1`。 |
| `//app:rosetta_*_audit_test` 与 `//tests/split-smoke:*` | 审计 Debug/Release `base` + 10 个可选 Split APK、单体 APK 与 11 模块 AAB（`bundletool validate` + `build-apks`），核心不变量见下节清单。 |
| `//bazel/lint:no_duplicate_deps` | 校验外部依赖单一来源、`rules_python` 唯一宿主 CPython 版本、`cosmo-python` 纯 Python wheel 闭包、`Cargo.lock` 禁 `protoc-bin-vendored`/`buf`/`cmake`，以及 `android_versions.bzl` ↔ `MODULE.bazel` 版本零漂移。 |
| `//bazel/lint:repo_layout_test` | 校验 12 顶层分类白名单、二级标准语言目录、Kotlin `src/*/kotlin/` 源根、`docs/` 零构建文件与 `对应代码：` 路径存活、`AGENTS.md` ↔ `CLAUDE.md` 双射、全仓顶层依赖无环 DAG 与 `tests/device` 防腐规则。 |

APK / Split / AAB 打包审计覆盖以下不变量：

- **对齐、签名与资产存储**：16 KB `zipalign`、v3 签名、16 KiB 只读 ELF64 封装 EROFS 原生库（`lib/arm64-v8a/libasl.erofs.{core,fonts,features.*}.so`，由 `elf_audit.py` 流式校验 ELF64/`PT_NOTE` `ASL_EROFS`/16 KiB EROFS 魔数及 ZIP 数据偏移 16 KiB 对齐，并禁止原始 `assets/**/*.erofs` 残留）与 `assets/inference/qnn/skel.tar.zst`（`ZIP_STORED`），`assets/webui/index.html`（`ZIP_DEFLATED` 压缩资产目录 `compressed_asset_dirs`），以及 `assets/grpcjsb/bootstrap.js`、`assets/licenses/app/webui-upstream-BSD-3-Clause.txt`、`baseline.prof{,m}`。
- **进程与清单契约**：512 个 `:employee` 组件槽位与聚合 `SupervisorService` FGS 清单。
- **分包隔离与 SPI**：各 Split 与 `base` 零重复 DEX 类、分包 SPI 迁至 `assets/asl-services/<name>/`（含 `HostFontImage`、`ZstdBundle`、`InferenceBackendProvider`），以及 `forbidden_monolithic_entries`（禁止专有厂商包 `split_inference_{qnn,neuropilot}` 进入单体 APK）。

常用命令：

```sh
# 统一自动格式化（Go / Rust / Python / C++ / Kotlin / Starlark）
bazel run --config=local //bazel/lint:format

# 完整质量门与 APK 构建
bazel test --build_tests_only //...
bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_android_test //app/benchmark:benchmark_apk

# 定点子集
bazel test //devtools/python/common/... //devtools/python/cli/... //tests/device/...
bazel test //runtime/executor/rust/...
bazel test //app:all
bazel test //bazel/lint/...
```

工具版本由 [MODULE.bazel](../../MODULE.bazel)、[MODULE.bazel.lock](../../MODULE.bazel.lock)、[android_versions.bzl](../../bazel/toolchains/android_versions.bzl)、[android_maven_install.json](../../android_maven_install.json) 与 [build_tools_maven_install.json](../../build_tools_maven_install.json) 固定。

## CI 流程

GitHub Actions（`.github/workflows/ci.yml`）在主分支推送、拉取请求与手动触发时运行 `bazel-ci`：

1. **环境准备**：清理托管 runner 磁盘空间、拉取 `3rdparty/moby` 版本标签并检测 `secrets.BUILDBUDDY_API_KEY`。
2. **执行后端选择**：
   - 配置密钥时，恢复仓库缓存并生成临时 `.bazelrc.user` 启用 BuildBuddy RBE（`--config=rbe` + `--remote_download_minimal`，仅 `main` 推送上传本地结果），跳过 runner 本地 JDK 与 Android SDK/NDK 安装。
   - 外部 fork PR 或未配置密钥时，安装 JDK 21 与 `android_versions.bzl` 声明的 SDK/NDK 回退至 runner 本地执行（保留 `BAZEL_REMOTE_CACHE` 缓存支持）。
3. **测试与构建矩阵**：
   - 运行 `bazel test --build_tests_only --test_output=errors //...`，覆盖全语言检查、宿主单测、QEMU ARM64 单测与全部 APK/Split/AAB 审计。
   - 构建产品与测试包：`//app:rosetta_{debug,release}{,_aab}`、`//app:rosetta_android_test`、`//app/benchmark:benchmark_apk`。
   - 交叉编译工具与测试件回归：`//tests/device:device`、`//tests/ntsync:all_bins`、`//tests/bench/cpu:all`、`@box64_src//:box64_native`、`@box64_src//:official_tests_manifest`、`//tests/upstream:policy_json`（RBE 下同步校验 `//tests/upstream:bundle_{arm64,x86_64}`）。

同一拉取请求有新提交时自动取消旧检查；主分支已启动的检查会跑完，期间多次推送只保留最新一次排队。

## 例外与覆盖边界

质量规则维护在 [AGENTS.md](../../AGENTS.md#4-质量)。Kotlin 各项静态检查按输入与职责分层：

| 检查 | 范围与策略要点 |
|---|---|
| **Kotlin 编译器** | 手写源码与 `gobind` 纯 Kotlin 绑定启用 `-Wextra -Werror`（`strict_kotlinc_options`）；纯 UniFFI/gRPC 绑定独立编译仅启 `-Werror`。KSP 生成文件的显式可见性与 Room SQL 索引例外仅限生成文件自身。 |
| **Qodana K2** | `//bazel/lint:kotlin_inspect_test`（[规则](../../bazel/rules/kotlin_inspect.bzl) + [规则集](../../bazel/lint/qodana.yaml)）经 6 平台工具链离线运行（`--air-gapped`），覆盖 K2 数据流、协程取消、`HasPlatformType` 与 `KDocUnresolvedReference`，强制 `sanity == 0` 且零发现；`tools/gradle-bridge` 由 Gradle 自身以 `extraWarnings`/`allWarningsAsErrors` 与 `ktlint_test` 校验。 |
| **未使用符号** | `//bazel/lint:kotlin_unused_symbols_test`（[规则](../../bazel/rules/kotlin_unused_symbols.bzl) + [分析器](../../tools/lint-bridge/unused-symbols/)）结合 Kotlin Analysis API 与 ASM 字节码扫描，全仓检测未引用声明、死循环私有代码与只写不读 `var`。 |
| **Android Lint** | [android_lint.bzl](../../bazel/rules/android_lint.bzl) 与 [LintBridgeMain](../../tools/lint-bridge/src/main/kotlin/buildtools/lint/LintBridgeMain.kt) 统一执行 `-Wall -Werror --exitcode`，强校验 SDK `data/api-versions.xml` 存在以保障 `minSdk=29` 下 `NewApi` 生效；排除 Gradle 版本、ChromeOS 等无关项及 `SyntheticAccessor`。 |

Android Lint 规则分为两类：

- **自定义 `KotlinPolicyDetector`（11 条，见 [KotlinPolicyDetector.kt](../../tools/lint-bridge/checks/src/main/kotlin/buildtools/lint/checks/KotlinPolicyDetector.kt)）**：`ForbiddenImport`（生产禁私建 `HandlerThread`/线程池）、`UnsafeCallOnNullableType`（生产 `!!`）、`ExplicitGarbageCollectionCall`、`AvoidReferentialEquality`（`String` `===`）、`SwallowedException`、`PrintStackTrace`、`ReturnFromFinally`、`ThrowingExceptionFromFinally`、`GlobalCoroutineUsage`、`SleepInsteadOfDelay`、`SuspendFunInFinallySection`。
- **内置 Android Lint 显式启用（3 条）**：`DefaultLocale`、`StopShip`、`UnusedIds`。

- Go 侧无平台豁免规则；Rust 局部例外均在代码就地注明原因（如地址稳定的 `Box`、dynasm 寄存器转换）。
- `AssetSlices` 的真实 APK / Split 与 `nativeLibraryDir` 16 KiB 直映及 `DEFLATED` 回退由设备仪器测试 `AssetSlicesAndroidTest` 覆盖；宿主机测纯 JVM `AssetSlicesTest`（ZIP64、LFH 填充、`PT_NOTE` `p_align=4/8`、回退落盘与并发 `Pool`）、`ResourceManager` 契约及打包审计。
