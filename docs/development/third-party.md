# 第三方依赖管理

[文档目录](../README.md) · [构建指南](building.md) · [质量检查](quality.md) · [上游子模块分支](forks.md) · [术语表](../guide/glossary.md)

**本仓库执行两项铁律：① 全语言优先复用成熟开源库与官方预编译产物；② 外部依赖单一来源——同一类工具链或第三方原生库在全仓依赖图中只允许一份来源，由 `//bazel/lint:no_duplicate_deps` 强制门禁。** 所有精确版本号、URL 与 SHA-256 摘要一律以锁文件与 Bzlmod 声明为唯一事实源，本文只维护分层原则、锁文件索引与许可证边界。

---

## 三层依赖架构与唯一事实源索引

根 [MODULE.bazel](../../MODULE.bazel) 按职责引入 `bazel/overlays/{remote_deps,gfxstream}.MODULE.bazel` 与 `bazel/toolchains/{deb_packages,go,rust/rust,android_maven}.MODULE.bazel`，将外部依赖分为三层：

| 层级 | 适用范围 | 唯一版本与摘要事实源 |
|---|---|---|
| **1. 官方预编译产物与包仓（首选）** | Maven Central / Google Maven AAR & Prefab、crates.io、Go module、`uv` Python wheel、npm/pnpm、宿主 CPython、`cosmo-python`、Debian sysroot、NDK/SDK、`tini` | [MODULE.bazel](../../MODULE.bazel)、[MODULE.bazel.lock](../../MODULE.bazel.lock)、[android_versions.bzl](../../bazel/toolchains/android_versions.bzl)、[Cargo.lock](../../Cargo.lock)、[go.mod](../../go.mod)、[uv.lock](../../uv.lock)、[pnpm-lock.yaml](../../pnpm-lock.yaml)、`android_maven_install.json`、`build_tools_maven_install.json` |
| **2. 未 fork 的 C/C++ 归档（仅在无可用官方 AAR 或须打补丁/裁剪时）** | 独立共享库（`bindings/<lib>/`）与客体/基准构建叠加层 | [remote_deps.MODULE.bazel](../../bazel/overlays/remote_deps.MODULE.bazel)（Bazel 9 `facts` 摘要自动锁于 `MODULE.bazel.lock`），构建定义就近置于 `bindings/<lib>/overlay.BUILD.bazel`（客体/基准位于 `bazel/overlays/`） |
| **3. 组织 fork 子模块** | 必须携带树内补丁的 8 个只读上游项目（统一 `rosetta` 分支） | `3rdparty/` 子模块指针，核心接缝与升级流程见[上游子模块分支](forks.md#当前分支基线总览) |

- **零重复动态库与构建避坑**：凡被 ≥ 2 个 `.so` 共用或上游为独立共享库的第三方原生依赖，均在 `bindings/<lib>/` 拆分为独立 `.so` 并经 `android_elf_audit` 审计（例如 `bindings/sqlite/` 经 `androidx.sqlite:sqlite-bundled` 提供全 APK 唯一 `libsqliteJni.so`，并与头文件、宿主 `go_test`、`speedtest1` 四方锁定同一 SQLite 版本，详见 [bindings/AGENTS.md](../../bindings/AGENTS.md)）。其中 `@mimalloc` 须启用 `MI_SHARED_LIB` 并显式加 `-ftls-model=local-dynamic` 编译为独立 `libmimalloc.so`（作 `libasl.executor.so` 全局分配器），防止 Bionic `dlopen` 命中 `DF_STATIC_TLS`。
- **干净锁文件与隔离模块**：`MODULE.bazel.lock` 禁止包含本机绝对路径；`tools/stateify` 保留独立 `go.mod` 以避免与本地 `3rdparty/gvisor` fork 模块路径冲突；本地 macOS 编译采用声明式动态工具链 `bazel/toolchains/macos_cc/`（无补丁、无硬编码 SDK 路径）。

---

## 树外第三方补丁台账（`bazel/patches/`）

对未 fork 的外部依赖仅在存在明确硬障碍时施加最小树外补丁，上游合入修复并完成升级后应立刻删除对应补丁：

| 补丁文件 | 目标模块 / 依赖 | 用途与根因 |
|---|---|---|
| `acfs_android_seccomp_openat2.patch` | `kit.getarcane.app/acfs` | Android App seccomp 拦截 `openat2(2)` 直接发 `SIGSYS` 而非 `ENOSYS`，在 `Seccomp != 0` 时跳过探测 |
| `box64_x64_abi_and_xcb.patch` | `@box64_src` | 修复 SysV AMD64 初始栈奇偶 `argc+envc` 16 B 未对齐及 `xcb_disconnect` 包装层 UAF |
| `dbus_codegen_go_signal_store.patch` | `dbus-codegen-go` | 信号解码改用 `dbus.Store(...)` 替代单值类型断言，支持复合体与 FD 信号参数 |
| `francis_sqlite3.patch` | `github.com/italypaleale/francis` | 将 `modernc.org/sqlite` 切至 `mattn/go-sqlite3` 共享全 APK 唯一 `libsqliteJni.so`，并在 `MaxHosts==1` 单机模式跳过 10 s 租约写盘心跳与 UDP `3551` 监听 |
| `go_sqlite3_shared_lib.patch` | `github.com/mattn/go-sqlite3` | 以 `-DUSE_LIBSQLITE3` 在 Android 动态链接 `libsqliteJni.so`、宿主 `go_test` 静态链接 `@bench_sqlite//:sqlite3_host` |
| `godbus_unix_fd_array.patch` | `github.com/godbus/dbus/v5` | 支持 `[]UnixFD`/嵌套 `SCM_RIGHTS` FD 数组并在丢弃/错误路径回收未消费 FD |
| `http_rfc3986_pct_encoded_host.patch` | Rust `http` crate | 允许 RFC 3986 reg-name 中的 `%XX` 百分号编码，支持 gRPC over UDS `:authority` |
| `kishonti_gfxbench_headless_vk.patch` | `@kishonti_gfxbench` | 补齐 Linux `libGLESv2.so.2` 回退与无头离屏 Vulkan/GLES 基准支持（供 `gpubench`） |
| `libadrenotools_apk_zip_path.patch` | `@libadrenotools` | 支持 `<apkPath>!/lib/arm64-v8a/<lib>` ZIP 偏移路径校验，实现 Split APK 驱动零落盘直映 |
| `oboe.patch` | `@oboe` | 在 `oboe::AudioStream` 暴露 `getDeviceSampleRate()` 与 `isMMapUsed()` 供音频域遥测 |
| `rules_android_bootclasspath.patch` | `rules_android` | 新增 `core_for_system_modules_jar` `label_flag` 以支持自定义 Android SDK 工具链覆盖 bootclasspath |
| `rules_android_dex_min_sdk.patch` | `rules_android` | 在 D8 dexing/desugaring 中尊重显式 `min_sdk_version` 下限 |
| `rules_jvm_external_android.patch` | `rules_jvm_external` | 在 Gradle 解析器中支持 Android AAR 产物解析（`rje.android` / `RJE_ANDROID`） |
| `rules_kotlin_extra_warnings.patch` | `rules_kotlin` | 增加 `extra_warnings` 选项向 `kotlinc` 透传 `-Wextra` |

---

## 单一来源自动化门禁与评审红线

`bazel test //bazel/lint:no_duplicate_deps`（实现见 [dep_policy.py](../../bazel/lint/dep_policy.py)）以结构化 `[CODE]` 报错强制校验：

- **禁止重复工具链 Bzlmod 模块**：`toolchains_llvm`、`llvm-project`、`rules_foreign_cc`、`rules_android_ndk`、`rules_rust_bindgen`、`vulkan_headers`、`meson`、`pkgconf`；全仓复用唯一 Android NDK 的 LLVM/Clang/`libclang` 与唯一 `@crates//:bindgen`。
- **Python 单一宿主运行时与纯 Python 分发闭环**：`rules_python` `python.toolchain(...)` 全仓只允许声明唯一宿主 CPython 版本；经 `rules_python` 原生 `pip.parse(uv_lock = "//:uv.lock")` 拆分为 `@host_pypi`（宿主脚本、`mypy`、`pyelftools`、`tests/device`）与 `@cosmo_pypi`（`cosmo_pure` 平台，严格仅允许 `py3-none-any`/`py2.py3-none-any` 纯 Python wheel 供 `devtools` Fat APE）；全 `uv.lock` 禁 `buf`/`grpcio`/`mypy-protobuf`/`protoc*`。
- **Cargo 与跨仓版本同步**：`Cargo.lock` 禁 `protoc-bin-vendored`/`buf`/`cmake`；[android_versions_sync.py](../../bazel/lint/android_versions_sync.py) 强制 `android_versions.bzl` ↔ `MODULE.bazel` 之间的 Kotlin、KSP、Hilt、AGP、gRPC、ktlint、Qodana、跨双 Maven 仓 JNA 与 SQLite 版本零漂移。
- **评审约定**：不引入 `rules_pkg`、`vcpkg`、`corrosion` 或 Zig。

---

## 许可证隔离与特别例外

| 领域 / 依赖 | 许可类型与隔离机制 | APK 随包许可产物 |
|---|---|---|
| **主仓代码** | [AGPL-3.0](../../LICENSE) + 面向未修改专有硬件加速库的 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION) | `assets/licenses/app/Rosetta-AGPL-3.0*.txt` |
| **厂商 NPU 分包（QNN / NeuroPilot）** | 专有 / 厂商许可；独立可选分包（`include_in_monolithic = False`，受 `forbidden_monolithic_entries` 守卫），适用 §7 链接例外；QNN Skel 经 `ByteHook` + `memfd` 零落盘加载 | `assets/licenses/inference/{qnn,neuropilot}/` |
| **开源 Vulkan 驱动（Turnip / PanVK / RADV）** | MIT / 宽松许可；按 GPU 家族拆分为 3 个纯原生分包（`hasCode="false"`、`include_in_monolithic = False`），APK 内直映零落盘 | `assets/licenses/graphics/{turnip,panvk,radv}/` |
| **BlueZ 蓝牙协议栈** | **严格 `LGPL-2.1-or-later`**：`bindings/bluez/` 仅编译 7 份 `src/shared/*`，`//bindings/bluez:bluez_license_audit_test` 门禁禁止引入任何 GPL-2.0+ 源码或头文件 | `assets/licenses/bluetooth/BlueZ-LGPL-2.1.txt` |
| **音频栈（Oboe / PulseAudio / libsndfile / speexdsp）** | Apache-2.0（含 `oboe.patch`）+ LGPL-2.1 + BSD；PulseAudio 等均以独立 `.so` 动态链接，`//runtime/audio/assets:licenses_tree` 收集全部授权文本与补丁说明 | `assets/licenses/audio/` |
| **宿主 WebUI（`app/webui/`）** | 衍生自 BSD-3-Clause 上游 [getarcaneapp/arcane](https://github.com/getarcaneapp/arcane)；`kit.getarcane.app/*` 与 `copacetic` 作为普通 Go 依赖维护 | `assets/licenses/app/webui-upstream-BSD-3-Clause.txt` |
| **基础与外设库（libyuv / mimalloc / zstd / sqlite-bundled / libtpms / OpenSSL / ByteHook / ORT）** | MIT / Apache-2.0 / BSD / OpenSSL；`app/packaging.bzl` 随对应分包一并打包授权文件 | `assets/licenses/{core,graphics,inference,tpm}/` |

8 个组织 fork 子模块的接入点与升级流程见[上游子模块分支与补丁维护](forks.md#当前分支基线总览)，协作规范见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。
