# 第三方依赖管理

[文档目录](../README.md) · [构建指南](building.md) · [质量检查](quality.md) · [上游子模块分支](forks.md) · [术语表](../guide/glossary.md)

**本仓库管理第三方依赖遵循两条硬规则：第一，所有语言都优先复用成熟开源库或官方预编译产物，不手写已有标准设施；第二，同一类工具链或第三方原生库在整个依赖图里只能有一份来源，由 `//bazel/lint:no_duplicate_deps` 自动拦截。** 精确的版本号、下载地址与 SHA-256 摘要一律以锁文件和 Bzlmod 声明为准，本文只维护分层原则、事实源索引与许可证边界。

---

## 三层依赖架构与唯一事实源索引

根 [MODULE.bazel](../../MODULE.bazel) 按职责引入 `bazel/overlays/{remote_deps,gfxstream}.MODULE.bazel` 和 `bazel/toolchains/{deb_packages,go,rust/rust,android_maven}.MODULE.bazel`，将外部依赖分成三层：

| 层级 | 适用范围 | 唯一版本与摘要事实源 |
|---|---|---|
| **1. 官方预编译产物与包仓（首选）** | Maven Central / Google Maven AAR 与 Prefab、crates.io、Go module、`uv` Python wheel、npm/pnpm、宿主机 CPython、`cosmo-python`、Debian sysroot、NDK/SDK、`tini` | [MODULE.bazel](../../MODULE.bazel)、[MODULE.bazel.lock](../../MODULE.bazel.lock)、[android_versions.bzl](../../bazel/toolchains/android_versions.bzl)、[Cargo.lock](../../Cargo.lock)、[go.mod](../../go.mod)、[uv.lock](../../uv.lock)、[pnpm-lock.yaml](../../pnpm-lock.yaml)、`android_maven_install.json`、`build_tools_maven_install.json` |
| **2. 未 fork 的 C/C++ 源码归档（仅在无可用官方 AAR，或必须打补丁/裁剪时）** | 独立共享库（`bindings/<lib>/`）与客体/基准构建叠加层 | [remote_deps.MODULE.bazel](../../bazel/overlays/remote_deps.MODULE.bazel)（Bazel 9 `facts` 摘要自动锁进 `MODULE.bazel.lock`）；构建定义就近放在 `bindings/<lib>/overlay.BUILD.bazel`，客体与基准叠加层放在 `bazel/overlays/` |
| **3. 组织 fork 子模块** | 必须携带树内补丁的 6 个只读上游项目（统一维护在 `rosetta` 分支） | `3rdparty/` 子模块指针，改动主题与升级流程见[上游子模块分支](forks.md#当前分支基线总览) |

- **共享原生库不重复打包**：只要某个第三方原生库被 2 个及以上 `.so` 共用，或上游本身就是独立共享库，就统一放进 `bindings/<lib>/` 编成独立 `.so`，并走 `android_elf_audit` 审计（详见 [bindings/AGENTS.md](../../bindings/AGENTS.md)）。例如 `bindings/sqlite/` 通过 `androidx.sqlite:sqlite-bundled` 提供整个 APK 唯一的 `libsqliteJni.so`，并与头文件、宿主机 `go_test`、`speedtest1` 四处锁定同一个 SQLite 版本。
- **`mimalloc` 的 TLS 编译避坑**：`@mimalloc` 作为 `libasl.executor.so` 的全局分配器编成独立 `libmimalloc.so` 时，必须同时开启 `MI_SHARED_LIB` 并显式加上 `-ftls-model=local-dynamic`；否则产物会带上 `DF_STATIC_TLS` 标志，在 Android Bionic 上执行 `dlopen` 时直接失败。
- **干净锁文件与隔离模块**：`MODULE.bazel.lock` 严禁写入本机绝对路径；`tools/stateify` 保留独立的 `go.mod`，防止与本地 `3rdparty/gvisor` fork 的模块路径冲突；本地 macOS 编译使用声明式动态工具链 `bazel/toolchains/macos_cc/`，不需要打补丁，也不硬编码本机 SDK 路径。

---

## 树外第三方补丁台账（`bazel/patches/`）

对未 fork 的外部依赖，只有在遇到明确硬障碍时才打上最小树外补丁；一旦上游合入修复并完成升级，必须立刻删除对应补丁：

| 补丁文件 | 目标模块 / 依赖 | 用途与根因 |
|---|---|---|
| `acfs_android_seccomp_openat2.patch` | `kit.getarcane.app/acfs` | Android App 的 seccomp 拦截 `openat2(2)` 时会直接发 `SIGSYS` 杀进程，而不是返回 `ENOSYS`；补丁在检测到 `Seccomp != 0` 时跳过该探测 |
| `box64_x64_abi_and_xcb.patch` | `@box64_src` | 修复 SysV AMD64 初始栈在 `argc+envc` 奇偶变化时未按 16 B 对齐的问题，以及 `xcb_disconnect` 包装层的释放后使用（UAF）缺陷 |
| `containerd_platforms_android_default_os.patch` | `github.com/containerd/platforms` | 在 `GOOS=android` 下将容器默认 OS 设为 `linux`（由 `go_deps.module_override` 注入，取代独立子模块） |
| `dbus_codegen_go_signal_store.patch` | `dbus-codegen-go` | 信号解码改用 `dbus.Store(...)` 替代单值类型断言，以支持复合类型与 FD 信号参数 |
| `francis_sqlite3.patch` | `github.com/italypaleale/francis` | 把 `modernc.org/sqlite` 切到 `mattn/go-sqlite3`，复用全 APK 唯一的 `libsqliteJni.so`；并在 `MaxHosts==1` 单机模式下跳过每 10 s 一次的租约写盘心跳和 UDP `3551` 端口监听 |
| `go_sqlite3_shared_lib.patch` | `github.com/mattn/go-sqlite3` | 通过 `-DUSE_LIBSQLITE3` 在 Android 上动态链接 `libsqliteJni.so`，在宿主机 `go_test` 中静态链接 `@bench_sqlite//:sqlite3_host` |
| `godbus_unix_fd_array.patch` | `github.com/godbus/dbus/v5` | 支持 `[]UnixFD` 和嵌套 `SCM_RIGHTS` FD 数组，并在丢弃或出错路径上自动回收未消费的 FD |
| `http_rfc3986_pct_encoded_host.patch` | Rust `http` crate | 允许 RFC 3986 reg-name 包含 `%XX` 百分号编码，以支持 gRPC over UDS 的 `:authority` 头 |
| `kishonti_gfxbench_headless_vk.patch` | `@kishonti_gfxbench` | 补齐 Linux `libGLESv2.so.2` 自动退回逻辑和无头离屏 Vulkan/GLES 基准支持（供 `gpubench` 使用） |
| `libadrenotools_apk_zip_path.patch` | `@libadrenotools` | 支持校验 `<apkPath>!/lib/arm64-v8a/<lib>` 形式的 ZIP 偏移路径，使 Split APK 里的驱动直接内存映射，无需解压落盘 |
| `moby_sys_mount_android.patch` | `github.com/moby/sys/mount` | 在 `GOOS=android` 下使 `Mount` 返回 `EPERM`、`Unmount`/`RecursiveUnmount` 返回 `nil`，避免触发 Android seccomp 杀进程（由 `go_deps.module_override` 注入，取代独立子模块） |
| `oboe.patch` | `@oboe` | 在 `oboe::AudioStream` 暴露 `getDeviceSampleRate()` 和 `isMMapUsed()`，供音频子系统采集硬件遥测 |
| `pulseaudio_srbchannel_nonblock.patch` | `@pulseaudio` | 在 `src/pulsecore/fdsem.c` 消费待决唤醒前将 `pa_fdsem` 底层 `eventfd` 设为 `O_NONBLOCK` 并以带 `EINTR` 重试的 `poll()` 阻塞，替代此前在 `3rdparty/gvisor` 内的非阻塞探测接缝 |
| `rules_android_bootclasspath.patch` | `rules_android` | 新增 `core_for_system_modules_jar` `label_flag`，让自定义 Android SDK 工具链可以覆盖 bootclasspath |
| `rules_android_dex_min_sdk.patch` | `rules_android` | 让 D8 在 dexing 与 desugaring 阶段遵守显式指定的 `min_sdk_version` 下限 |
| `rules_jvm_external_android.patch` | `rules_jvm_external` | 在 Gradle 解析器中支持 Android AAR 产物解析（`rje.android` / `RJE_ANDROID`） |
| `rules_kotlin_extra_warnings.patch` | `rules_kotlin` | 增加 `extra_warnings` 开关，把 `-Wextra` 透传给 `kotlinc` |

---

## 单一来源自动化门禁与评审红线

运行 `bazel test //bazel/lint:no_duplicate_deps`（实现见 [dep_policy.py](../../bazel/lint/dep_policy.py)）会自动检查下列规则，违规时输出结构化 `[CODE]` 报错：

- **禁止重复工具链 Bzlmod 模块**：不允许引入 `toolchains_llvm`、`llvm-project`、`rules_foreign_cc`、`rules_android_ndk`、`rules_rust_bindgen`、`vulkan_headers`、`meson` 或 `pkgconf`；全仓统一复用 Android NDK 自带的 LLVM/Clang/`libclang` 和唯一的 `@crates//:bindgen`。
- **Python 唯一宿主运行时与纯 Python 分发闭环**：全仓只允许通过 `rules_python` 的 `python.toolchain(...)` 声明唯一一份宿主 CPython 版本；再由 `rules_python` 原生 `pip.parse(uv_lock = "//:uv.lock")` 拆成两套依赖——`@host_pypi` 供宿主机脚本、`mypy`、`pyelftools` 和 `tests/device` 使用，`@cosmo_pypi`（`cosmo_pure` 平台）供 `devtools` Fat APE 使用，且严格只允许 `py3-none-any` / `py2.py3-none-any` 纯 Python wheel。此外，整个 `uv.lock` 禁止出现 `buf`、`grpcio`、`mypy-protobuf` 和 `protoc*`。
- **Cargo 与跨仓版本同步**：`Cargo.lock` 禁止引入 `protoc-bin-vendored`、`buf` 或 `cmake`；[android_versions_sync.py](../../bazel/lint/android_versions_sync.py) 强制保证 `android_versions.bzl` 与 `MODULE.bazel` 之间的 Kotlin、KSP、Hilt、AGP、gRPC、ktlint、Qodana、跨双 Maven 仓 JNA 以及 SQLite 版本完全一致、零漂移。
- **评审约定**：不引入 `rules_pkg`、`vcpkg`、`corrosion` 或 Zig。

---

## 许可证隔离与特别例外

| 领域 / 依赖 | 许可类型与隔离机制 | APK 随包许可产物 |
|---|---|---|
| **主仓代码** | [AGPL-3.0](../../LICENSE) + 面向未修改专有硬件加速库的 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION) | `assets/licenses/app/Rosetta-AGPL-3.0*.txt` |
| **厂商 NPU 分包（QNN / NeuroPilot）** | 专有 / 厂商许可；独立打包为可选分包（`include_in_monolithic = False`，受 `forbidden_monolithic_entries` 守卫），适用 §7 链接例外；QNN Skel 通过 `ByteHook` + `memfd` 直接加载，不解压落盘 | `assets/licenses/inference/{qnn,neuropilot}/` |
| **开源 Vulkan 驱动（Turnip / PanVK / RADV）** | MIT / 宽松许可；按 GPU 家族拆为 3 个纯原生分包（`hasCode="false"`、`include_in_monolithic = False`），直接从 APK 内存映射，无需落盘 | `assets/licenses/graphics/{turnip,panvk,radv}/` |
| **BlueZ 蓝牙协议栈** | **严格限定 `LGPL-2.1-or-later`**：`bindings/bluez/` 只编译 7 份 `src/shared/*`，`//bindings/bluez:bluez_license_audit_test` 门禁会拦截任何 GPL-2.0+ 源码或头文件 | `assets/licenses/bluetooth/BlueZ-LGPL-2.1.txt` |
| **音频栈（Oboe / PulseAudio / libsndfile / speexdsp）** | Apache-2.0（含 `oboe.patch`）+ LGPL-2.1 + BSD；PulseAudio 等全部以独立 `.so` 动态链接，由 `//runtime/audio/assets:licenses_tree` 汇总全部授权文本与补丁说明 | `assets/licenses/audio/` |
| **宿主 WebUI（`app/webui/`）** | 衍生自 BSD-3-Clause 上游项目 [getarcaneapp/arcane](https://github.com/getarcaneapp/arcane)；`kit.getarcane.app/*` 和 `copacetic` 作为普通 Go 依赖维护 | `assets/licenses/app/webui-upstream-BSD-3-Clause.txt` |
| **基础与外设库（libyuv / mimalloc / zstd / sqlite-bundled / libtpms / OpenSSL / ByteHook / ORT）** | MIT / Apache-2.0 / BSD / OpenSSL；`app/packaging.bzl` 会把授权文件随对应分包一并打包 | `assets/licenses/{core,graphics,inference,tpm}/` |

6 个组织 fork 子模块的改动要点与升级流程见[上游子模块分支与补丁维护](forks.md#当前分支基线总览)，协作规范见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。
