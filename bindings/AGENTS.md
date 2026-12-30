# bindings 模块约定

本文件覆盖 `bindings/` 下全部 14 个外部第三方原生库封装与 Prefab 桥接，与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。依赖策略见 [docs/development/third-party.md](../docs/development/third-party.md)。

## 职责与严格依赖边界

- 只承载第三方 C/C++ 原生库/Prefab 的独立 `.so` 编译、ELF/许可审计与薄 Rust 绑定（`bindgen`/`cxx.rs`），不写业务策略、IPC 状态机或 Android Service。
- **零向上依赖**：仅可依赖外部 `@*` 与 `contracts/`，**严禁依赖** `framework/`、`runtime/`、`guest/`、`devtools/` 或 `app/`（含 `asl_foundation`；锁不中毒直接用 `.unwrap_or_else(PoisonError::into_inner)`）。
- **独立 `.so` 与就近 overlay**：凡 ≥ 2 个 `.so` 共用或上游为独立 `.so` 的库必须在此拆为独立共享库，禁重复静态编入多份业务 `.so`。每个 `bindings/<lib>/` 的构建叠加层就近放在 `bindings/<lib>/overlay.BUILD.bazel`（及伴生 `*.BUILD.bazel`），直接以 `@@//bindings/...` 引用同仓垫片（零 `build_file_substitutions`）。
- 单语言薄绑定放 `bindings/<lib>/src/`；含独立 C/C++ 源码实现时拆 `bindings/<lib>/{cpp,rust}/`（如 `bluez`）。`cxx.rs` 构建脚本脚手架复用 `//tools/rust-build-support`。

## 关键门禁与雷区

- **禁手写 C FFI**：全部外部 C/C++ 接口必须走 `bindgen` 或 `cxx.rs`，受 `//bazel/lint:no_handwritten_c_ffi` 门禁（仅 `bindings/mimalloc/src/lib.rs` 豁免）。
- **Android ELF 审计**：所有产出给 APK 的 `.so` 必过 `android_elf_audit`（16 KiB `PT_LOAD` 对齐、零 `DF_STATIC_TLS`、仅导入 API 29 或同包符号）。
- **`bindings/sqlite/` 单版本四方对齐**：`bazel/toolchains/android_versions.bzl` 单源锁定 `ANDROIDX_SQLITE_VERSION = "2.7.1"` 与 `SQLITE_VERSION = "3.50.1"`；`sqlite_header_abi_test` 强校验 `sqlite3.h` == `SQLITE_VERSION` == `libsqliteJni.so` `sqlite3_version`，并使头文件、宿主 `go_test`、`libsqliteJni.so` 与 `speedtest1` 四方同版。
- **`bindings/bluez/` 许可红线**：仅从 `@bluez` 编译 7 份 `LGPL-2.1-or-later` `src/shared/*` 与自研 epoll 反应堆，严禁任何 GPL-2.0+ 源码或头文件（由 `//bindings/bluez:bluez_license_audit_test` 门禁守护），APK 随包打包 `COPYING.LIB`。
- **`bindings/bhook/`**：直接消费官方 Maven `bytehook` + `shadowhook` AAR（零 C++ 源码重编），经 `cxx.rs` 封装 14 个 POSIX 文件 I/O 局部 Hook。
- **`bindings/qnn/` & `neuropilot/`**：仅进可选厂商分包（`include_in_monolithic = False`）；`qnn` 用 `vendor_stub.bzl` 生成最小 `libcdsprpc.so` 审计桩（绝不进 APK），并以 `zstd_tar.bzl` + `file_size_manifest.bzl` 生成 `skel.tar.zst` 与尺寸清单。
- **`bindings/zstd/`**：字典接口强制 `ZSTD_f_zstd1_magicless`（供 `SHC3`）；流式接口支持 `ZSTD_d_windowLogMax`（供 `skel.tar.zst` 流式解压至 `memfd`）。
