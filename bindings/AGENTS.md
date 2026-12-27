# bindings 模块约定

本文件覆盖 `bindings/` 下的全部外部第三方原生库封装与 Prefab 桥接（`adrenotools`、`bluez/{cpp,rust}`、`game-activity`、`libtpms`、`libyuv`、`mimalloc`、`neuropilot`、`oboe`、`onnxruntime`、`pulseaudio`、`qnn`、`sqlite`、`zstd`），与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。构建与第三方来源规则见 [docs/development/third-party.md](../docs/development/third-party.md)。

## 职责与严格依赖边界

- `bindings/` 只封装**外部第三方 C/C++ 原生库或 Jetpack Prefab** 的独立共享库编译、ELF/许可证审计及最小安全 Rust 绑定（`bindgen` / `cxx.rs`），不承载业务策略、IPC 状态机或 Android Service 逻辑。
- **严禁向上依赖**：`bindings/` 只能依赖外部 `@*` 依赖与 `contracts/`，**严禁依赖** `framework/`、`runtime/`、`guest/`、`devtools/` 或 `app/`（包括 `framework/foundation/rust/core`；锁不中毒等标准库习惯用法就地使用 `.unwrap_or_else(PoisonError::into_inner)`，保持 `bindings/` 处于依赖 DAG 最底层）。
- **准入标准**：凡被 ≥ 2 个 `.so` 共用或上游原生形态为独立共享库（`.so`）的第三方 C/C++ 依赖，统一在 `bindings/<lib>/` 拆为独立共享库并集中审计，禁止重复静态编译进多个业务 `.so`。

## FFI、ELF 与许可证门禁

- **禁止手写 C FFI**：全部外部 C/C++ 接口必须经 `bindgen` 或 `cxx.rs` 生成，纳入 `//bazel/lint:no_handwritten_c_ffi` 门禁（仅极简全局分配器桥接 `bindings/mimalloc/src/lib.rs` 经显式 `--allow-file` 豁免）。
- **Android ELF 审计**：每个产出给 Android APK 的 `.so`（`libadrenotools.so`、`libhook_impl.so`、`libmain_hook.so`、`liblinkernsbypass.so`、`libbluez_shared.so`、`libcrypto.so`、`libtpms.so`、`libyuv.so`、`libmimalloc.so`、`liboboe.so`、`libonnxruntime.so`、`libonnxruntime_providers_qnn.so`/`libQnn*.so`、`libonnxruntime_providers_neuropilot.so`/`libneuron_op_capability.so`、`libpulse*.so`/`libsndfile.so`/`libspeexdsp.so`/`libprotocol-native.so`、`libsqliteJni.so`、`libzstd.so`）都必须经 `android_elf_audit` 校验全部 `PT_LOAD` 段满足 16 KB 页对齐（`p_align >= 0x4000`）且动态导入符号全部落在 Android API 29 stub 或声明的同包库范围内。`bindings/qnn/` 仅用于可选厂商分包 `split_inference_qnn`（`include_in_monolithic = False`），通过通用 `//bazel/rules:vendor_stub.bzl` 生成最小 `libcdsprpc.so` 审计桩（仅含 18 个实际导入的 FastRPC/dspqueue 符号，绝不打包进 APK）对 11 个宿主 ARM64 `.so` 实施 `android_elf_audit` 并直接打入分包 `lib/arm64-v8a/`，另通过 `//bazel/rules:zstd_tar.bzl` 将 7 个 Hexagon ELF32 Skel（127.72 MiB）以 `-19 --long=25` 固实压缩为 `skel.tar.zst`（16.91 MiB，`ZIP_STORED`）。`bindings/neuropilot/` 仅用于可选厂商分包 `split_inference_neuropilot`（`include_in_monolithic = False`），直接拉取官方 `onnxruntime-ep-neuropilot` v0.4.0 预编译双 `.so` 并校验 `CreateEpFactories`/`ReleaseEpFactory` 及 6 个 `NeuronCap*` 导出符号（运行期经 `dlopen` 打开系统 `libneuronusdk_adapter.mtk.so`，无需审计桩）。
- **SQLite 绑定（`bindings/sqlite/`）**：经 `aar_jni_libs` 从 `androidx.sqlite:sqlite-bundled:2.7.1` 提取全 APK 唯一共享库 `libsqliteJni.so`（SQLite 3.50.1）与许可证（打包至 `assets/licenses/core/androidx-sqlite-bundled-LICENSE.txt`），通过 `android_elf_audit` 校验 `JNI_OnLoad` 与全部 81 个 `mattn/go-sqlite3` 引用的 `sqlite3_*` 导出符号，并经跨平台 `alias(:sqlite_cgo)` 在 Android 复用 `//bazel/overlays/bench_sqlite.BUILD.bazel` 的 `:sqlite3_headers` 动态链接 `libsqliteJni.so`、在非 Android 宿主 `go_test` 复用 `:sqlite3_host` 静态链接。
- **Zstd 绑定（`bindings/zstd/`）**：同时封装字典单块压缩/解压（`CDict`/`DDict`/`compress_with_dict`/`decompress_with_dict`，强制无魔数帧 `ZSTD_f_zstd1_magicless` 并关闭校验/dictID/内容长度头，供 `SHC3` 持久翻译缓存使用）及标准流式解压（`StreamDecompressor`/`StreamReader<R>`，支持 `ZSTD_d_windowLogMax` 窗口上限控制，供 `ZstdTarExtractor` 解包 `--long` 固实 `.tar.zst` 归档）。
- **许可证合规**：`bindings/bluez/` 仅从上游 `@bluez`（5.88）编译 7 份 `LGPL-2.1-or-later` `src/shared/*` 源码与自研 `bindings/bluez/cpp/` epoll/timerfd 反应堆，严禁引入任何 BlueZ GPL-2.0+ 源码或头文件（由 `//bindings/bluez:bluez_license_audit_test` 门禁守护），APK 同步打包 `@bluez//:COPYING.LIB` 至 `assets/licenses/bluetooth/BlueZ-LGPL-2.1.txt`。
- **单语言与多语言布局**：仅有 Rust 绑定加 1–2 个薄 `cxx`/`bindgen` 胶水文件时直接放在 `bindings/<lib>/src/`（不套多余 `rust/`）；包含独立 C/C++ 库实现时按语言拆分为 `bindings/<lib>/{cpp,rust}/`（如 `bindings/bluez/{cpp,rust}/`）。
