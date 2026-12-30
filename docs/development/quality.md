# 质量检查与门禁

[文档目录](../README.md) · [构建指南](building.md) · [第三方依赖](third-party.md) · [测试索引](../testing/overview.md) · [术语表](../guide/glossary.md)

**提交前运行全仓唯一质量门：`bazel test --build_tests_only //...`、`bazel build //app:rosetta_debug //app:rosetta_release` 与 `./gradlew help -Pbazel.ide.sync=true`（涉及目录、`BUILD.bazel`、`android_versions.bzl`、`bazel/ide` 或 `tools/gradle-bridge` 改动时必跑）。** 它涵盖 7 种语言的格式/静态分析、宿主与 QEMU 单测、ELF 16 KiB / PE / APK / AAB 契约审计、外部依赖单一来源、全语言单目录单模块 AST 门禁与仓库布局 DAG 门禁；需设备执行的验证见[测试索引](../testing/overview.md#测试层次)。

```mermaid
flowchart TB
    Source["手写源码 · Go · Rust · C/C++ · Kotlin · Python · TS · Starlark"] --> Gate["统一质量门：bazel test --build_tests_only //..."]
    Gate --> Apk["产品出包与全矩阵审计 · //app:rosetta_debug · //app:rosetta_release"]
```

---

## 全语言静态检查与宿主单测

全部检查目标单一声明于 [bazel/lint/BUILD.bazel](../../bazel/lint/BUILD.bazel)：

| 语言 / 领域 | 格式与静态检查门禁 | 宿主单元测试覆盖 |
|---|---|---|
| **Go** | 3 项按 `(platform, gotags)` 聚合的 `golangci-lint` 目标（`go_{android_default,android_engine,host_tools}_lint_test`，配合 `export_stdlib=True` 消除双份编译图） | `contracts/abi/go/*`、`framework/{container,decorfs,gobind,netstack}`、`runtime/{engine,sentry}/go`、`tools/{erofs-packer,gobind/go}`、`tests/{guest-erofs,interop}` |
| **Rust** | `rustfmt_test`、全量 Clippy（`-Dwarnings`）与 `no_handwritten_c_ffi`（含 `global_asm!` 扫描，仅放行 `#[cxx::bridge]` 与 `mimalloc`） | `contracts/*`、`bindings/*`、`framework/*`、`runtime/*/rust`、`guest/{codec/vaapi,graphics/*,xta64/*}`、`tests/graphics`、`tools/*` |
| **C / C++** | `clang_format_test`（NDK `clang-format --dry-run -Werror`） | `//runtime/graphics/rust/server:gfxstream_glsl_tests`（6 项）与 `//guest/graphics:mobileglues_tests`（4 项） |
| **Starlark** | `buildifier_test`（全仓 `BUILD.bazel`/`MODULE.bazel`/`.bzl`，排除 `3rdparty/`） | — |
| **Python** | `ruff_check_test`、`ruff_format_test`、`mypy --strict` 与 `py_scripts_typecheck_test` | `//devtools/python/common:common_test`、`//devtools/python/cli:devtools_host_test`、`//tests/device:device_test` |
| **Kotlin / Android** | `-Wextra -Werror`、KSP2/Hilt/Room、5 项域聚合 `ktlint_*_test`、4 项域分片 Qodana K2（`kotlin_inspect_shards` + `kotlin_analysis_targets_sync_test`）、常驻 Worker 未使用符号分析（`kotlin_unused_symbols_test`）与 Android Lint（`-Wall -Werror`） | `app/{base,graphics}`、`framework/*`、`runtime/*/kotlin`、`tools/*`、`tests/gobind/kotlin`（15 项 JNA）、`tests/hilt` |
| **TypeScript** | `@aspect_rules_ts`（`strict` + `verbatimModuleSyntax` + `noUncheckedIndexedAccess`）与 `@aspect_rules_esbuild` `chrome74` 校验 | `//framework/grpcjsb/ts:grpcjsb_ts_test` 与 `//app/webui/ts` |

---

## 二进制、APK/AAB 与依赖审计

| 审计目标 | 强制校验的不变量 |
|---|---|
| `android_elf_audit` | 基于纯 Python `pyelftools`（`bazel/rules/elf_audit.py`，零 NDK `llvm-readelf`/`llvm-nm` 子进程依赖）审计全量仓库、NDK 与 ORT/QNN/NeuroPilot `.so`：16 KiB `PT_LOAD` 对齐、零 `DF_STATIC_TLS`、`DT_SONAME`（豁免 `dlopen`-only 插件）与零超 API 29 符号 |
| `pe_audit` | `//bazel/rules:pe_audit.bzl`（NDK `llvm-readobj`）审计 `asl.xtajit64.dll`（ARM64EC、CHPE v2、20 项导出、仅 `ntdll.dll`）与 `asl.xtajit.dll`（ARM64、23 项导出、仅 `ntdll.dll`/`wow64.dll`） |
| `bluez_license_audit_test` | 校验 `libbluez_shared.so` 仅含上游 BlueZ `LGPL-2.1-or-later` 源码，禁止任何 GPL-2.0+ 路径或头文件 |
| `guest_elf_audit` | 基于 `pyelftools` 审计 `guest/{graphics,codec,xta64}`（移除 NDK 工具链依赖）：GLIBC ≤ 2.38、零 `DF_STATIC_TLS`/`DT_RUNPATH`、合规 `DT_RPATH`、Zink `NT_GNU_BUILD_ID` 与零 `libc++.so.1` |
| `//app:rosetta_*_audit_test` · `//tests/split-smoke:*` | 审计单体 APK、`base` + 13 Split APK 与 14 模块 AAB（`bundletool validate` + `build-apks`）：16 KiB `zipalign`、v3 签名、16 KiB ELF64 `PT_NOTE` EROFS `.so`（零 `assets/**/*.erofs` 残留）、`ZIP_STORED` 固件包与 `ZIP_DEFLATED` WebUI 资产、512 槽位与聚合 FGS 清单、Split 零重复 DEX（3 驱动分包 `hasCode="false"` 零 DEX）、`assets/asl-services/` SPI 隔离，以及 `forbidden_monolithic_entries` |
| `//bazel/lint:no_duplicate_deps` | 外部依赖单一来源、唯一宿主 CPython、`rules_python` `cosmo_pure`/`@cosmo_pypi` 纯 Python wheel 闭包、`Cargo.lock` 禁 `protoc-bin-vendored`/`buf`/`cmake` 与 `android_versions.bzl` ↔ `MODULE.bazel`/SQLite 零漂移（结构化 `[CODE]` 报错） |
| `//bazel/lint:repo_layout_test` | 12 顶层目录、二级标准语言目录、Kotlin `src/*/kotlin/`、`docs/` 零构建文件与 `对应代码：` 存活、`AGENTS.md` ↔ `CLAUDE.md` 双射、顶层依赖无环 DAG，以及全语言零例外单目录单模块 AST 门禁（M1 Kotlin/Android/JVM 单模块与 `kt_android_module` / `exclude` 禁令、M2 容器/叶模块分离与禁跨子目录 `srcs`、M3 Gradle 9 扁平逻辑路径全局唯一性、M4 Rust/Go/Python 单包单模块）；配套 `kt_android_module` loading-phase 物理哨兵 `_single_kt_android_module_guard` |

常用命令：

```sh
# 一键格式化全仓（Go / Rust / Python / C++ / Kotlin / Starlark）
bazel run --config=local //bazel/lint:format

# 完整质量门、产物构建与 Gradle 9 IDE Sync 验证
bazel test --build_tests_only //...
bazel build //app:rosetta_debug //app:rosetta_release //app:rosetta_android_test //app/benchmark:benchmark_apk
./gradlew -p tools/gradle-bridge check --no-daemon
./gradlew help -Pbazel.ide.sync=true --no-daemon --stacktrace

# 定点门禁子集
bazel test //bazel/lint/... //app:all //runtime/executor/rust/...
```

---

## CI 流程

GitHub Actions（`.github/workflows/ci.yml`）在 `main` 推送、PR 与手动触发时运行 `bazel-ci`：

1. **执行后端与工具缓存**：配置 `secrets.BUILDBUDDY_API_KEY` 时生成临时 `.bazelrc.user` 启用 RBE（`--config=rbe` + `--remote_download_outputs=minimal`），跳过本机 Android SDK/NDK 安装；外部 fork PR 或未配置密钥时回退 runner 本地执行。`actions/setup-java`（JDK 21）与 `~/.gradle/{caches,wrapper}` 缓存无条件启用以支撑 Gradle Sync 校验。
2. **Bazel 门禁与构建矩阵**：运行 `bazel test --build_tests_only --test_output=errors //...`（含 QEMU ARM64 单测与全量审计），构建 `//app:rosetta_{debug,release}{,_aab}`、`rosetta_android_test`、`benchmark_apk`，并交叉编译回归 `//tests/device:device`、`//tests/ntsync:all_bins`、`//tests/bench/cpu:all`、`@box64_src//:box64_native`、`@box64_src//:official_tests_manifest` 与 `//tests/upstream:policy_json`（RBE 下同步校验 `bundle_{arm64,x86_64}`）。
3. **Gradle IDE Sync 与 AS 委托出包验证**：依次运行 `./gradlew -p tools/gradle-bridge check --no-daemon`（编译插件 `allWarningsAsErrors` + JUnit 单测）、`./gradlew help -Pbazel.ide.sync=true --no-daemon --stacktrace`（真跑 `bazel/ide/project_info.bzl` Aspect 并校验 `.ide/sync-model.json` 非空与 Gradle 9 全模块配置）、`./gradlew :app:base:assembleDebug --no-daemon --stacktrace`（校验 `build/outputs/apk/debug/rosetta-debug.apk` 落盘）及 `:app:base:{assembleRelease,bundleDebug,bundleRelease,assembleDebugAndroidTest} --dry-run`。

同一 PR 有新提交时自动取消旧检查；`main` 已启动的运行保持跑完。

---

## 静态策略与例外边界

| 检查 | 范围与核心规则 |
|---|---|
| **Kotlin 编译器** | 手写源码与 `gobind` 纯 Kotlin 绑定启用 `-Wextra -Werror`；纯 UniFFI/gRPC 绑定启用 `-Werror` |
| **Qodana K2** | `kotlin_inspect_shards`（`framework`/`runtime`/`app`/`tools_tests` 4 个并行分片，配置见 [qodana.yaml](../../bazel/lint/qodana.yaml)，`//bazel/lint:kotlin_analysis_targets_sync_test` 校验 100% 同步）经 6 平台工具链 `--air-gapped` 离线运行（支持经 `//bazel/platforms:rbe_qodana_image` 指向预装镜像跳过解压），强制 `sanity == 0` 且零发现；`tools/gradle-bridge` 由 Gradle 开启 `allWarningsAsErrors` 与 `check` 及 `ktlint_test` 共同门禁 |
| **未使用符号** | `kotlin_unused_symbols_test`（`SymbolIndexerMain` 启用 Bazel JSON `--persistent_worker`，RBE 配合 `--experimental_remote_mark_tool_inputs` 常驻复用）结合 Kotlin Analysis API 与 ASM 全仓检测未引用声明与只写不读 `var` |
| **Android Lint** | `-Wall -Werror --exitcode`，校验 SDK `api-versions.xml` 保障 `minSdk=29` 下 `NewApi` 生效；启用自定义 `KotlinPolicyDetector` 11 条规则（含生产禁私建 `HandlerThread`/线程池、`!!`、`SwallowedException`、`GlobalCoroutineUsage`、`SleepInsteadOfDelay` 等，见 [KotlinPolicyDetector.kt](../../tools/lint-bridge/checks/src/main/kotlin/buildtools/lint/checks/KotlinPolicyDetector.kt)）及内置 `DefaultLocale`/`StopShip`/`UnusedIds` |

Go 侧无平台豁免规则；Rust 局部例外均在代码就地注明原因。
