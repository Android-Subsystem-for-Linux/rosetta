# 第三方依赖管理

[文档目录](../README.md) · [构建指南](building.md) · [质量检查](quality.md) · [上游子模块分支](forks.md) · [术语表](../guide/glossary.md)

**本仓库执行外部依赖单一来源铁律：同一类工具链或第三方原生库在全仓依赖图中只允许一份来源，由 `//bazel/lint:no_duplicate_deps` 强制门禁。** 根 [MODULE.bazel](../../MODULE.bazel) 按职责拆分并引入 `bazel/overlays/{remote_deps,gfxstream}.MODULE.bazel` 与 `bazel/toolchains/{deb_packages,go,rust/rust,android_maven}.MODULE.bazel`，将外部依赖分为三层：

1. **未 fork 的 C/C++ 库**：在 `bazel/overlays/remote_deps.MODULE.bazel` 固定官方归档版本（摘要由 Bazel 9 `facts` 自动锁在 `MODULE.bazel.lock`），由就近内聚在 `bindings/<lib>/overlay.BUILD.bazel`（及 `bazel/overlays/` 中的客体/基准叠加层）由 Bazel 直接编译。
2. **预编译工具链、JVM/Python/Node.js 依赖与客体运行库**：由 Bzlmod 扩展与 `bazel/toolchains/android_versions.bzl` 统一锁定，摘要持久化在 `MODULE.bazel.lock`、`uv.lock`、`pnpm-lock.yaml`、`android_maven_install.json`、`build_tools_maven_install.json`、`go.sum` 与 `Cargo.lock`；全仓 C/C++ 工具链复用单一 Android NDK。
3. **组织 fork 子模块**：8 个只读子模块位于 `3rdparty/`（统一工作分支 `rosetta`），基线与补丁清单单一维护于[上游子模块分支](forks.md#当前分支基线总览)。

`MODULE.bazel.lock` 禁止含本机绝对路径；`tools/stateify` 使用独立 `go.mod` 避免与本地 gVisor fork 冲突。

---

## 单一来源禁令

- **自动化门禁**（`bazel test //bazel/lint:no_duplicate_deps`，实现见 [dep_policy.py](../../bazel/lint/dep_policy.py)）：
  - 禁止 Bzlmod 模块：`toolchains_llvm`、`llvm-project`、`rules_foreign_cc`、`rules_android_ndk`、`rules_rust_bindgen`、`vulkan_headers`、`meson`、`pkgconf`。
  - `rules_python` `python.toolchain(...)` 全仓只允许声明唯一宿主 CPython 版本（当前 `3.14`）。
  - `Cargo.lock` 禁止 `protoc-bin-vendored`、`buf` 与 `cmake`（统一复用 `@protobuf//:protoc` 与 Bazel 原生 C/C++ 构建）。
  - `uv.lock` 要求 `cosmo-python` 闭包（`asl-devtools-common`、`devtools-cli`）与 `test` 组全为纯 Python wheel（`py3-none-any.whl`），且全锁文件禁 `buf`/`grpcio`/`mypy-protobuf`/`protoc*`。
  - `android_versions.bzl` ↔ `MODULE.bazel` 单源一致：强制 Kotlin、KSP、Hilt、AGP、gRPC、ktlint、Qodana 与跨双 Maven 仓的 JNA（`5.19.1`）零漂移。
- **评审约定**：不引入 `rules_pkg`、`vcpkg`、`corrosion` 与 Zig；全仓复用唯一 `@crates//:bindgen` 搭配 NDK `libclang`。

---

## 固定版本依赖清单

精确下载 URL、归档 SHA-256 与字节大小单一记录在 `bazel/overlays/remote_deps.MODULE.bazel` 与 `MODULE.bazel.lock`，本文仅维护版本、许可证与产物边界。

### 1. 原生 C/C++ 叠加层、Vulkan 驱动与厂商预编译库

| 仓库 / 坐标 | 版本 | 产物与许可边界 |
|---|---|---|
| `@bluez` | `5.88` | 仅编译 7 份 `LGPL-2.1-or-later` `src/shared/*` 产独立 `libbluez_shared.so`（受 `bluez_license_audit_test` 门禁） |
| `@box64_src` | `v0.4.4`（`2f130fab`） | `ptitSeb/box64`（启用 `BOX32`，附最小上游缺陷补丁 `bazel/patches/box64_x64_abi_and_xcb.patch`），供 `guest/xta64` 构建与官方 34+24 项一致性测试共用 |
| `@oboe` | `1.11.2` | Google Oboe（`bazel/patches/oboe.patch`）编为独立 `liboboe.so`，经 `cxx.rs` 供音频域调用 |
| `@pulseaudio` | `17.0` | 纯 Bazel 编为 4 个独立 `.so`（`libpulse`/`pulsecommon`/`pulsecore`/`protocol-native`），禁用 NLS 与动态模块 |
| `@libsndfile` / `@speexdsp` | `1.2.2` / `1.2.1` | 独立 `libsndfile.so` 与 `libspeexdsp.so` 供 PulseAudio 复用 |
| `@mimalloc` | `3.7.2` | `MI_SHARED_LIB` + `-ftls-model=local-dynamic` 产独立 `libmimalloc.so`，作 `libasl.executor.so` 全局分配器 |
| `@zstd` | `1.6.0` | 独立 `libzstd.so`（供 `SHC3` 字典压缩与 `runtime/inference/rust` 按需流式解压 `skel.tar.zst` 至 `memfd`）及宿主 `zstd_dictbuilder`/`zstd_cli` |
| `@libyuv` | `1994`（`21e4fed9`） | ARM64 NEON/SVE2 独立 `libyuv.so`，供显示、编解码与摄像头完成像素转换与缩放 |
| `@liblinkernsbypass` / `@libadrenotools` | `aa397589` / `8fae8ce2` | 独立 `liblinkernsbypass.so`、`libadrenotools.so`、`libhook_impl.so`、`libmain_hook.so`（附 `bazel/patches/libadrenotools_apk_zip_path.patch` 支持 `apk!/lib/arm64-v8a/` 直映）；惰性 `dlopen`，仅自定义 Vulkan 驱动时加载 |
| `@turnip_driver` | `v1.3.1`（Mesa `26.3.0-devel`） | MIT `faux123/turnip-faux123-driver`（Adreno 6xx/7xx/8xx，API 30+），`libvulkan_freedreno.so` 归属独立可选 `split_graphics_turnip`（零落盘直映） |
| `@panvk_kbase_driver` / `@panvk_bifrost_driver` | `v27.0.0` / `v1.0.004`（Mesa `27.0.0-devel`） | MIT Mesa PanVK（Arm Mali `mali_kbase` v6–v14 与 Bifrost JM，API 29+），`libvulkan_panfrost.so` 与 `libvulkan_panfrost_bifrost.so` 归属独立可选 `split_graphics_panvk`（零落盘直映） |
| `@radv_xclipse_driver` | `v1.9.5`（Mesa `27.0.0-devel`） | MIT `JimVulkan/radv-xclipse`（Samsung Exynos Xclipse `sgpu`，ELF 实际 API 30+），重命名为 `libvulkan_radeon.so` 并附 `NOTICE` 归属独立可选 `split_graphics_radv`（零落盘直映） |
| `@openssl` / `@libtpms` | `4.1.1.bcr.2` / `v0.10.3` | 独立 `libcrypto.so`（BCR 预生成 ARMv8 汇编）与 `libtpms.so`（TPM 2.0），专供 `split_tpm` |
| `@libdrm` | `2.4.134` | 唯一客体共享库 `libdrm.so.2`，供 Mesa/Zink、gfxstream 客体库与 `libva-drm.so.2` 链接 |
| `com.bytedance:bytehook` / `com.bytedance.android:shadowhook` | `1.1.2` / `2.0.1` | Maven Central 官方 AAR（零源码编译），经 `android_maven` + `aar_jni_libs` 提供 `ByteHook.init()`、Prefab `bytehook.h` 与 3 份审计 `.so`（`libbytehook.so`、`libshadowhook.so`、`libshadowhook_nothing.so`），MIT 许可，打入 `split_inference` |
| `@onnxruntime_android_aar` / `@triton_common` | `1.32.0` / `82f8bc7e` | MIT `libonnxruntime.so` 与 Triton KServe v2 `.proto`，打入 `split_inference` |
| `@onnxruntime_android_qnn_aar` / `@qnn_runtime_aar` | `2.9.0` / `2.53.0` | 高通 ORT QNN EP 与 HTP 运行库（11 个 `.so` + `skel.tar.zst` 经 ByteHook + `memfd` 零落盘流式解压），仅打入 `split_inference_qnn`（适用 [§7 例外](../../LICENSE-EXCEPTION)） |
| `@onnxruntime_ep_neuropilot` | `v0.4.0` | 官方联发科 NeuroPilot EP 双 `.so`，仅打入 `split_inference_neuropilot`（适用 [§7 例外](../../LICENSE-EXCEPTION)） |

### 2. 运行库、字体与客体载荷

| 仓库 / 坐标 | 版本 | 用途 |
|---|---|---|
| `google/go-tpm` / `tpm2-protocol` | `v0.9.8` / `1.7.2` | Go 侧 `/dev/tpmrm0` 帧解析；Rust 侧 `TPM2_Startup` 与帧解析 |
| `erofs/go-erofs` / `erofs-rs` | `v0.3.2` / `0.3.0` | `tools/erofs-packer` 确定性 16 KiB EROFS 生成；`framework/foundation` 随机只读访问 |
| `no.nordicsemi.android:ble{,-ktx}` | `2.11.0` | `GattClientManager` 串行 GATT 队列与协程扩展 |
| `androidx.lifecycle:lifecycle-service` | `2.11.1` | `SupervisorService`、`EmployeeService` 与 `WebUiService` 的 `LifecycleOwner` |
| `androidx.camera:camera-{core,camera2,lifecycle}` | `1.7.0` | `CameraService` CPU/HW 采集通路及其 2 个 16 KiB 对齐 JNI 库 |
| `androidx.games:games-activity` | `4.4.2` | 前台 `DisplayActivity` 原生输入、软键盘、触控与生命周期桥接 |
| `androidx.sqlite:sqlite-bundled` | `2.7.1` | 提取全 APK 唯一 `libsqliteJni.so`（SQLite 3.50.1），由 Room 2.8.5 与 `app/webui/go` 共用 |
| `mattn/go-sqlite3` / `gorm.io/driver/sqlite` | `v1.14.55` / `v1.6.0` | 经 `go_sqlite3_shared_lib.patch`（`-DUSE_LIBSQLITE3`）与 `francis_sqlite3.patch` 在 Android 动态链接 `libsqliteJni.so`、宿主 `go_test` 静态链接 `@bench_sqlite//:sqlite3_host` |
| `net.java.dev.jna:jna{,-platform}` / `kotlinpoet{,-ksp}` | `5.19.1` / `2.5.0` | `framework/gobind`、UniFFI 0.33、`.os` NDK 调用与代码生成 |
| `@protobuf-ts/{plugin,runtime,runtime-rpc}` | `2.11.1` | 经 `pnpm-lock.yaml` 与 `aspect_rules_js` 锁定，生成 WebView gRPC TypeScript 桩 |
| `@harmonyos_sans` / `@jetbrains_mono` | 官方包 / `v2.304` | 裁剪后打入 `lib/arm64-v8a/libasl.erofs.fonts.so`（逻辑名 `fonts.erofs`），宿客同源复用 |
| `@tini` | `v0.19.0` | 静态 ARM64 二进制打入 `core.erofs` 的 `opt/init/tini`，`--init` 时 bind 至 `/sbin/docker-init` |
| `kit.getarcane.app/*`、`getarcane.dev/copacetic` | 见根 `go.mod` | `app/webui/go` 使用的外部 Go 工具库 |

`app/webui/` 衍生自 BSD 3-Clause 项目 [getarcaneapp/arcane](https://github.com/getarcaneapp/arcane)，许可声明保留在 [app/webui/LICENSE.upstream](../../app/webui/LICENSE.upstream) 并打包至 `assets/licenses/app/webui-upstream-BSD-3-Clause.txt`。客体桌面代理 `asl-guest-agent` 为纯 Rust 依赖，无额外 C 库或 fork。

### 3. 宿主工具链与仅测试依赖（不打包进 APK）

| 仓库 / 工具链 | 版本 / 基线 | 用途 |
|---|---|---|
| `rules_python` CPython / `@cosmo_python` | `3.14` / `3.12.12` | 唯一宿主构建/测试运行时 / 专供 `devtools` 双架构单文件 Fat APE |
| `@host_pypi` / `@cosmo_pypi` / `@ruff_tools` / `@qodana_jvm_community_*` | `uv.lock`（`rules_python` 原生 `pip.parse`，`dev` 组含 `pyelftools`） / `0.17.8` / `2026.3` | 宿主脚本与 `devtools` 纯 Python 依赖、Python Lint 与离线 Qodana K2 分析 |
| `@expat` / `@wayland` / `@wayland_protocols` | `2.11.0` / `1.26.0` / `1.50` | 仅编译宿主 `wayland-scanner` 生成客体 Vulkan WSI 协议代码 |
| `@qemu_user_linux_x86_64` | `11.1.1+ds-1` | Linux/RBE 下运行 `qemu_aarch64_test` |
| `@guest_busybox` / `@guest_libstdcxx` | Debian `20260929` | 仪器测试与推理测试客体运行库 |
| `@gvisor_upstream_tests` / `@linux_ntsync_selftests` | `release-20261214.0` / `0fcb05b7` | 未修改上游 syscall 与 `ntsync` 一致性测试源码 |
| `@bench_{coremark,scimark2,7zip_*,sqlite*,net_bins}` | CoreMark `96a71e47` / SciMark2 `1c` / 7-Zip `26.06` / SQLite `3.50.1` / `iperf3 3.20` / `netperf 2.7.0` | CPU（`cpubench`）与网络（`netbench`）公开基准；`@bench_sqlite` 与 `bindings/sqlite` 严格同版，兼供 cgo 头文件与宿主 `go_test` |
| `@kishonti_gfxbench` / `@vkmark` / `@glm` / `@assimp` | `89aa956f` / `83a128d6` / `1.0.3` / `6.0.6` | GFXBench 4.0/5.0 与 `vkmark` 离屏 GPU 基准（`gpubench`） |
| `@test_mobilenetv2_{fp32,int8}` / `@guest_tritonclient_wheels` | `c5cae0f1` / `tritonclient 2.76.0` | 推理 E2E 验证模型与 ARM64 `cp314` `tritonclient[grpc]` wheel |

---

## Android 音频发布材料与子模块

- **音频开源许可包**：`//runtime/audio/assets:licenses_tree` 自动收集 16 份授权文本与补丁说明至 `assets/licenses/audio/`，覆盖 Google Oboe（Apache-2.0 + `oboe.patch`）、PulseAudio 17.0（LGPL-2.1）、`libsndfile` 1.2.2、`libspeexdsp` 1.2.1、NDK `libc++_shared.so` 与 Rust 音频依赖（PulseAudio/libsndfile/speexdsp 均为独立 `.so` 动态链接）。
- **8 个组织 fork 子模块**：`3rdparty/{gvisor,moby,buildkit,platforms,sys,mobileglues,gfxstream,mesa}` 的精确基线、补丁清单与升级流程见[上游子模块分支与补丁维护](forks.md#当前分支基线总览)，协作规范见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。
