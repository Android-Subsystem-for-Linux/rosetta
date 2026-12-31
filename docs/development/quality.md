# 质量检查与门禁

[文档目录](../README.md) · [构建指南](building.md) · [第三方依赖](third-party.md) · [测试索引](../testing/overview.md) · [术语表](../guide/glossary.md)

**提交代码前，必跑全仓统一质量门（`bazel test --build_tests_only //...`）以及产品出包构建（`bazel build //app:rosetta_debug //app:rosetta_release`）。** 如果改动涉及目录结构、`BUILD.bazel`、`android_versions.bzl`、`bazel/ide` 或 `tools/gradle-bridge`，还必须补跑一次 Gradle IDE Sync（`./gradlew help -Pbazel.ide.sync=true`）。

这套质量门一次涵盖 7 种语言的格式与静态分析、宿主机和 QEMU 单元测试、ELF 16 KiB / PE / APK / AAB 产物审计、外部依赖单一来源检查、全语言“单目录单模块”AST 门禁以及仓库顶层依赖无环（DAG）校验。需要连接设备执行的测试见[测试索引](../testing/overview.md#测试层次)。

```mermaid
flowchart TB
    Source["手写源码 · Go · Rust · C/C++ · Kotlin · Python · TS · Starlark"] --> Gate["统一质量门：bazel test --build_tests_only //..."]
    Gate --> Apk["产品出包与全矩阵审计 · //app:rosetta_debug · //app:rosetta_release"]
```

---

## 全语言静态检查与宿主单测

全部检查目标都集中声明在 [bazel/lint/BUILD.bazel](../../bazel/lint/BUILD.bazel) 里：

| 语言 / 领域 | 格式与静态检查门禁 | 宿主单元测试覆盖 |
|---|---|---|
| **Go** | 3 项按 `(platform, gotags)` 聚合的 `golangci-lint` 目标（`go_{android_default,android_engine,host_tools}_lint_test`），配合 `export_stdlib=True` 避免重复编译标准库 | `contracts/abi/go/*`、`framework/{container,decorfs,gobind,netstack}`、`runtime/{engine,sentry}/go`、`tools/{erofs-packer,gobind/go}`、`tests/{guest-erofs,interop}` |
| **Rust** | `rustfmt_test`、全量 Clippy（`-Dwarnings`）以及 `no_handwritten_c_ffi`（同步扫描 `global_asm!`，只放行 `#[cxx::bridge]` 与 `mimalloc`） | `contracts/*`、`bindings/*`、`framework/*`、`runtime/*/rust`、`guest/{codec/vaapi,graphics/*,xta64/*}`、`tests/graphics`、`tools/*` |
| **C / C++** | `clang_format_test`（使用 NDK 的 `clang-format --dry-run -Werror`） | `//runtime/graphics/rust/server:gfxstream_glsl_tests`（6 项）与 `//guest/graphics:mobileglues_tests`（4 项） |
| **Starlark** | `buildifier_test`（检查全仓 `BUILD.bazel`、`MODULE.bazel` 和 `.bzl`，排除 `3rdparty/`） | — |
| **Python** | `ruff_check_test`、`ruff_format_test`、`mypy --strict` 与 `py_scripts_typecheck_test` | `//devtools/python/common:common_test`、`//devtools/python/cli:devtools_host_test`、`//tests/device:device_test` |
| **Kotlin / Android** | `-Wextra -Werror`、KSP2/Hilt/Room、5 项按域聚合的 `ktlint_*_test`、4 项按域分片的 Qodana K2（`kotlin_inspect_shards` + `kotlin_analysis_targets_sync_test`）、基于常驻 Worker 的未使用符号分析（`kotlin_unused_symbols_test`）以及 Android Lint（`-Wall -Werror`） | `app/{base,graphics}`、`framework/*`、`runtime/*/kotlin`、`tools/*`、`tests/hilt`（`tests/gobind` 打包进 `//app:rosetta_android_test` 在真实 ART 运行） |
| **TypeScript** | `@aspect_rules_ts`（开启 `strict`、`verbatimModuleSyntax` 与 `noUncheckedIndexedAccess`）以及 `@aspect_rules_esbuild` 的 `chrome74` 目标校验 | `//framework/grpcjsb/ts:grpcjsb_ts_test` 与 `//app/webui/ts` |

---

## 二进制、APK/AAB 与依赖审计

| 审计目标 | 强制校验的不变量 |
|---|---|
| `android_elf_audit` | 使用纯 Python 库 `pyelftools`（实现见 `bazel/rules/elf_audit.py`，不调用 NDK `llvm-readelf` 或 `llvm-nm` 子进程），审计全部仓库自研、NDK 与 ORT/QNN/NeuroPilot `.so`：必须满足 16 KiB `PT_LOAD` 对齐、零 `DF_STATIC_TLS`、正确设置 `DT_SONAME`（仅豁免 `dlopen`-only 插件），且不引用高于 API 29 的系统符号 |
| `pe_audit` | 通过 `//bazel/rules:pe_audit.bzl`（调用 NDK `llvm-readobj`）审计两个 Wine 仿真 DLL：`asl.xtajit64.dll` 必须为 ARM64EC、带 CHPE v2、精确导出 20 项且只导入 `ntdll.dll`；`asl.xtajit.dll` 必须为 ARM64、精确导出 23 项且只导入 `ntdll.dll` 和 `wow64.dll` |
| `bluez_license_audit_test` | 校验 `libbluez_shared.so` 只包含上游 BlueZ 的 `LGPL-2.1-or-later` 源码，严禁混入任何 GPL-2.0+ 路径或头文件 |
| `guest_elf_audit` | 同样用 `pyelftools` 审计 `guest/{graphics,codec,xta64}`（无需依赖 NDK 工具链）：GLIBC 版本 ≤ 2.38、零 `DF_STATIC_TLS` 与 `DT_RUNPATH`、合规 `DT_RPATH`、Zink 带 `NT_GNU_BUILD_ID`，且不依赖 `libc++.so.1` |
| `//app:rosetta_*_audit_test` · `//tests/split-smoke:*` | 审计单体 APK、`base` + 13 个 Split APK 与 14 模块 AAB（跑 `bundletool validate` 和 `build-apks`）：校验 16 KiB `zipalign`、v3 签名、16 KiB ELF64 `PT_NOTE` 封装的 EROFS `.so`（禁止残留 `assets/**/*.erofs`）、`ZIP_STORED` 固件包与 `ZIP_DEFLATED` WebUI 资产、512 槽位及聚合 FGS 清单、Split 零重复 DEX（3 个驱动分包 `hasCode="false"` 且不含 DEX）、`assets/asl-services/` SPI 隔离，以及 `forbidden_monolithic_entries` 排除红线 |
| `//bazel/lint:no_duplicate_deps` | 校验外部依赖单一来源、全仓唯一宿主机 CPython、`rules_python` 的 `cosmo_pure`/`@cosmo_pypi` 纯 Python wheel 闭包、`Cargo.lock` 禁止 `protoc-bin-vendored`/`buf`/`cmake`，以及 `android_versions.bzl` 与 `MODULE.bazel`/SQLite 版本完全一致（报错带结构化 `[CODE]`） |
| `//bazel/lint:repo_layout_test` | 校验 12 个顶层目录、二级标准语言目录、Kotlin 源码位于 `src/*/kotlin/`、`docs/` 无构建文件且 `对应代码：` 路径全部有效、`AGENTS.md` 与 `CLAUDE.md` 一一对应、顶层依赖无环（DAG），以及全语言零例外的“单目录单模块”AST 门禁——M1 校验 Kotlin/Android/JVM 单模块及 `kt_android_module`/`exclude` 禁令，M2 校验容器与叶模块分离并禁止跨子目录 `srcs`，M3 校验 Gradle 9 扁平逻辑路径全局唯一，M4 校验 Rust/Go/Python 单包单模块；此外 `kt_android_module` 在 loading 阶段还内置物理哨兵 `_single_kt_android_module_guard` |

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

GitHub Actions（`.github/workflows/ci.yml`）会在推送到 `main`、提 PR 或手动触发时运行 `bazel-ci`：

1. **执行后端与工具缓存**：配置了 `secrets.BUILDBUDDY_API_KEY` 时，自动生成临时 `.bazelrc.user` 开启 RBE（`--config=rbe` + `--remote_download_outputs=minimal`），跳过本机安装 Android SDK/NDK；外部 fork PR 或未配置密钥时，则自动退回 runner 本地执行。无论哪种模式，都会无条件启用 `actions/setup-java`（JDK 21）与 `~/.gradle/{caches,wrapper}` 缓存，供 Gradle Sync 校验使用。
2. **Bazel 门禁与构建矩阵**：执行 `bazel test --build_tests_only --test_output=errors //...`（包含 QEMU ARM64 单元测试与全量产物审计），构建 `//app:rosetta_{debug,release}{,_aab}`、`rosetta_android_test`、`benchmark_apk`，并交叉编译回归 `//tests/device:device`、`//tests/ntsync:all_bins`、`//tests/bench/cpu:all`、`@box64_src//:box64_native`、`@box64_src//:official_tests_manifest` 与 `//tests/upstream:policy_json`（在 RBE 下还会同步校验 `bundle_{arm64,x86_64}`）。
3. **Gradle IDE Sync 与 AS 委托出包验证**：依次运行三步——先跑 `./gradlew -p tools/gradle-bridge check --no-daemon`（校验插件编译 `allWarningsAsErrors` 与 JUnit 单测）；再跑 `./gradlew help -Pbazel.ide.sync=true --no-daemon --stacktrace`（实际执行 `bazel/ide/project_info.bzl` Aspect，确认生成了非空的 `.ide/sync-model.json` 且 Gradle 9 全模块配置正确）；最后跑 `./gradlew :app:base:assembleDebug --no-daemon --stacktrace`（确认 `build/outputs/apk/debug/rosetta-debug.apk` 成功导出），并运行 `:app:base:{assembleRelease,bundleDebug,bundleRelease,assembleDebugAndroidTest} --dry-run` 校验任务接线。

同一个 PR 有新提交时会自动取消旧的检查任务；`main` 分支上已经启动的流水线则会完整跑完。

---

## 静态策略与例外边界

| 检查 | 范围与核心规则 |
|---|---|
| **Kotlin 编译器** | 手写源码和 `gobind` 纯 Kotlin 绑定开启 `-Wextra -Werror`；纯 UniFFI / gRPC 绑定开启 `-Werror` |
| **Qodana K2** | 按 `framework`、`runtime`、`app`、`tools_tests` 拆成 4 个并行分片（`kotlin_inspect_shards`，规则见 [qodana.yaml](../../bazel/lint/qodana.yaml)，由 `//bazel/lint:kotlin_analysis_targets_sync_test` 保证列表 100% 同步）。通过 6 平台工具链离线运行（`--air-gapped`），在 RBE 上可通过 `//bazel/platforms:rbe_qodana_image` 指向预装镜像跳过解压，强制 `sanity == 0` 且零告警。`tools/gradle-bridge` 则由 Gradle 的 `allWarningsAsErrors`、`check` 和 `ktlint_test` 共同把关 |
| **未使用符号** | `kotlin_unused_symbols_test`（`SymbolIndexerMain` 开启 Bazel JSON `--persistent_worker`，在 RBE 上配合 `--experimental_remote_mark_tool_inputs` 常驻复用）结合 Kotlin Analysis API 与 ASM，全仓扫描未引用的声明和“只写不读”的 `var` |
| **Android Lint** | 启用 `-Wall -Werror --exitcode`，通过校验 SDK `api-versions.xml` 确保 `minSdk=29` 下的 `NewApi` 规则生效。同时启用自定义的 `KotlinPolicyDetector` 11 条规则（例如生产代码禁止私建 `HandlerThread` 或线程池、禁止 `!!`、`SwallowedException`、`GlobalCoroutineUsage`、`SleepInsteadOfDelay` 等，见 [KotlinPolicyDetector.kt](../../tools/lint-bridge/checks/src/main/kotlin/buildtools/lint/checks/KotlinPolicyDetector.kt)）以及内置的 `DefaultLocale`、`StopShip` 和 `UnusedIds` |

Go 侧不设平台豁免规则；Rust 侧所有局部例外都必须在代码原地写明原因。
