# 第三方依赖

[文档目录](../README.md) · [构建](building.md) · [上游子模块分支](forks.md) · [术语表](../guide/glossary.md)

**本仓库执行外部依赖单一来源铁律：同一类底层工具链或第三方原生库在整个依赖图中只允许存在一份来源，由 `//bazel/lint:no_duplicate_deps` 强制门禁。** 第三方依赖按性质分三层管理：

1. **未经过 fork 的 C/C++ 库**：在根 `MODULE.bazel` 中以固定版本的官方发布归档声明（校验和由 Bazel 9 Bzlmod `facts` 自动锁定在 `MODULE.bazel.lock`，不手抄 SHA-256），并通过 `bazel/overlays/` 中的 Bazel 构建定义直接编译（不再使用 vcpkg、Corrosion、Meson 或 pkgconf）。
2. **预编译工具链、JVM/Python/Node.js 依赖与客体运行库**：由 Bzlmod 扩展与 `bazel/toolchains/android_versions.bzl` 固定版本（Go、Rust、Kotlin、Node.js、`aspect_rules_js`/`aspect_rules_esbuild`/`aspect_rules_ts` 与根 `pnpm-lock.yaml`、`rules_oci`、golangci-lint、Ruff、唯一宿主 CPython 3.14（`rules_python`）、`cosmo-python`（专供 `devtools` Fat APE 分发底座）、根 `uv.lock` wheel、`protoc`、Debian ARM64/x86_64 sysroot、`tini`、`rules_jvm_external` 锁文件与 Android SDK/NDK），所有远端下载摘要统一持久化在 `MODULE.bazel.lock`、`uv.lock`、`pnpm-lock.yaml`、`android_maven_install.json` 与 `build_tools_maven_install.json`；宿主构建用 LLVM/Clang/LLD、`libclang` 与 `clang-format` 统一复用已安装的单一 Android NDK。
3. **组织 fork**：留在 `3rdparty/` 子模块中（工作分支统一为 `rosetta`），构建期只读、绝不向子模块写入任何文件。

Maven（`android_maven_install.json`、`build_tools_maven_install.json`）、Go（根 `go.mod`/`go.sum` 与独立隔离的 `tools/stateify/go.mod`）、Cargo（根 `Cargo.lock`）、`uv`（根 `uv.lock`）、pnpm（根 `package.json`/`pnpm-workspace.yaml`/`pnpm-lock.yaml`）与 Bzlmod（`MODULE.bazel.lock`）各自锁定精确版本与摘要，且 `MODULE.bazel.lock` 禁止包含本机绝对路径。

## 单一来源禁令

1. **脚本强制门禁（`bazel test //bazel/lint:no_duplicate_deps`）**：静态审计 `MODULE.bazel`、`MODULE.bazel.lock`、`Cargo.lock` 与根 `uv.lock`（实现见 [no_duplicate_deps.py](../../bazel/lint/no_duplicate_deps.py)）：
   - 禁止 Bzlmod 模块：`toolchains_llvm`、`llvm-project`、`rules_foreign_cc`、`rules_android_ndk`、`rules_rust_bindgen`、`vulkan_headers`、`meson`、`pkgconf`；
   - 限制 `rules_python` `python.toolchain(...)` 全仓只允许声明**唯一一个**宿主 CPython 版本（当前 `3.14.10`），禁止多版本并存；
   - 禁止 `Cargo.lock` 引入 `protoc-bin-vendored`（Rust `prost-build` 统一消费 Bazel 提供的唯一 `@protobuf//:protoc`）；
   - 审计根 `uv.lock`：`cosmo-python` 分发闭包成员（`asl-devtools-common`、`devtools-cli`）与 `test` 组传递依赖必须全部提供纯 Python `*-py3-none-any.whl` / `*-py2.py3-none-any.whl`（宿主 CPython 工具如 `tests/device` 及 `dev` 组 `mypy` 可按平台拉取原生 wheel），且全锁文件禁止引入 `buf`/`bufbuild`/`grpcio`/`grpcio-tools`/`mypy-protobuf`/`protoc`/`protoc-bin-vendored`/`protoc-wheel-0`；
   - 校验 `bazel/toolchains/android_versions.bzl` ↔ `MODULE.bazel` 单源版本一致：强制 Kotlin、KSP、Hilt、AGP、gRPC、ktlint、Qodana 与跨 `@android_maven` / `@build_tools_maven` 双仓统一的 JNA（`JNA_VERSION = "5.19.1"`）零漂移。
2. **仓库架构约定**（依赖评审把关，不重复引入外包构建层）：
   - 不引入 `rules_pkg`、`vcpkg`、`corrosion` 与 Zig；
   - 跨仓库复用唯一 `@crates//:bindgen`（由 `rules_rust` 与 NDK `libclang` 提供），不引入重复版本的 `bindgen`。

## 固定版本 Bazel 原生覆盖库（`bazel/overlays/`）

| 外部仓库 | 版本 | 用途 |
|---|---|---|
| `@bluez` | `5.88` | 原版零补丁官方 BlueZ 发布归档（`bazel/overlays/bluez.BUILD.bazel`），**仅编译 7 份 `LGPL-2.1-or-later` `src/shared/{att,gatt-db,gatt-server,gatt-client,gatt-helpers,queue,util}.{c,h}`** 搭配自研 C/C++ epoll/timerfd 反应堆编为独立 16 KB 对齐 `libbluez_shared.so`（动态链接 `libc++_shared.so`，随 APK 打包 `licenses/bluetooth/BlueZ-LGPL-2.1.txt`），由 `//bindings/bluez:bluez_license_audit_test` 强制零 GPL-2.0+ 门禁并经 `bindgen` 供 `libasl.bluetooth.so` 消费 |
| `@box64_src` | `v0.4.4`（`2f130fab`） | 原版零补丁 `ptitSeb/box64` 源码归档（`bazel/overlays/box64.BUILD.bazel`，启用 `BOX32`），供 `guest/xta64` x86/x64 兼容层构建、官方 34 项 64 位与 24 项 32 位测试集清单/语料（`@box64_src//:official_tests{,32}_manifest`）及原版对照可执行文件（`@box64_src//:box64_native`）消费 |
| `@oboe` | `1.11.2` | Google Oboe Android 低延迟音频库（`bazel/overlays/oboe.BUILD.bazel` + `bazel/patches/oboe.patch`，编为独立 16 KB 对齐 `liboboe.so` 动态链接 `libc++_shared.so`，由 `//bindings/oboe` 经 `cxx.rs` 薄桥接与审计后供音频域调用） |
| `@pulseaudio` | `17.0` | 嵌入式宿主 PulseAudio 核心与 Native Protocol（4 个 16 KB 对齐 `.so`：`libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`libprotocol-native.so`），纯 Bazel `cc_library`/`cc_binary` 编译，禁用 NLS 与动态模块装载，动态链接 `libsndfile.so` / `libspeexdsp.so`，由 `//bindings/pulseaudio` 承载 `ltdl.h` 桩、6 个 `.so` 审计与 `bindgen` 绑定 |
| `@libsndfile` | `1.2.2` | 采样文件解析（关闭外置编解码器，按上游 `create_symbols_file.py` 版本脚本编为独立 16 KB 对齐 `libsndfile.so`，供 `libpulsecommon-17.0.so` 与 `libpulsecore-17.0.so` 共用） |
| `@speexdsp` | `1.2.1` | PulseAudio 重采样器（按上游可见性编为独立 16 KB 对齐 `libspeexdsp.so`） |
| `@mimalloc` | `3.7.2` | 微软 `microsoft/mimalloc` 内存分配器（`MI_SHARED_LIB` + `-ftls-model=local-dynamic` 编为独立 16 KB 对齐 `libmimalloc.so` / 宿主测试 `.dylib`，经 `//bindings/mimalloc` 供 `libasl.executor.so` 作为 `#[global_allocator]` 使用） |
| `@zstd` | `1.6.0` | Meta `facebook/zstd`（BSD-3-Clause / GPLv2 双许可），仅编译 `lib/{common,compress,decompress}/*.c` 为独立 16 KB 对齐 `libzstd.so`（宿主提供 `.dylib`/`.so` 供单测）并随 APK 打包 `licenses/core/zstd-LICENSE.txt`；经 `//bindings/zstd`（`bindgen` + NDK `libclang`，零手写 FFI）同时提供字典单块压缩/解压（供 `SHC3` 持久翻译缓存使用）与标准流式解压 `StreamDecompressor`/`StreamReader`（供 `ZstdTarExtractor` 解包 `--long` 固实 `.tar.zst` 归档），另提供宿主专用 `zstd_dictbuilder` 与 `zstd_cli` |
| `@onnxruntime_android_aar` / `@triton_common` | `1.32.0` / `82f8bc7e` | Maven Central `com.microsoft.onnxruntime:onnxruntime-android:1.32.0`（MIT，`libonnxruntime.so`）与 `triton-inference-server/common`（BSD-3-Clause，KServe v2 `.proto`），由 `//bindings/onnxruntime` 与 `//runtime/inference` 打包入 `split_inference` |
| `@onnxruntime_android_qnn_aar` / `@qnn_runtime_aar` | `2.9.0` / `2.53.0` | Maven Central `com.qualcomm.qti:onnxruntime-android-qnn:2.9.0`（MIT，`libonnxruntime_providers_qnn.so`）与 `com.qualcomm.qti:qnn-runtime:2.53.0`（Qualcomm AI Stack License，10 个 ARM64 HTP 运行库、7 个 Hexagon ELF32 Skel 及 `LICENSE.pdf`/`NOTICE.txt`），由 `//bindings/qnn` 对全部 11 个 ARM64 `.so` 执行 `android_elf_audit` 并直接打入 `split_inference_qnn` `lib/arm64-v8a/`，7 个 Skel 固实压缩为 `skel.tar.zst`（16.91 MiB，`ZIP_STORED`），仅打包入可选分包 `split_inference_qnn`（适用 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION)，当前设 `include_in_monolithic = False` 不进入单体 APK） |
| `@onnxruntime_ep_neuropilot` / `@onnxruntime_ep_neuropilot_license` | `v0.4.0` | 官方 `onnxruntime/onnxruntime-ep-neuropilot` v0.4.0 Android ARM64 预编译包（`libonnxruntime_providers_neuropilot.so` 与 `libneuron_op_capability.so`）及 MIT `LICENSE`，由 `//bindings/neuropilot` 审计并仅打包入可选分包 `split_inference_neuropilot`（适用 [AGPL-3.0 §7 链接例外](../../LICENSE-EXCEPTION)，当前设 `include_in_monolithic = False` 不进入单体 APK） |
| `@openssl` | `4.1.1.bcr.2` | Bazel Central Registry 官方 OpenSSL 模块（Apache-2.0，自带预生成 ARMv8 汇编与头文件，零 Perl 构建依赖），经 `//bindings/libtpms:libcrypto_so` 打包为独立 16 KB 对齐 `libcrypto.so`（并随 APK 打包 `licenses/tpm/openssl-LICENSE.txt`），专供 `libtpms.so` 动态链接 |
| `@libtpms` | `v0.10.3` | 原版零补丁 `stefanberger/libtpms`（BSD-3-Clause，仅编译 TPM 2.0 与 OpenSSL 后端，`bazel/overlays/libtpms.BUILD.bazel`），经 `//bindings/libtpms` 编译为独立 16 KB 对齐 `libtpms.so`（动态链接 `libcrypto.so`，随 APK 打包 `licenses/tpm/libtpms-LICENSE.txt`）并经 `bindgen` 生成安全 Rust 封装 |
| `github.com/google/go-tpm` / `tpm2-protocol` | `v0.9.8` / `1.7.2` | 官方 TPM 2.0 协议类型库：Go 侧 `go-tpm` 供 Sentry `vtpm` 解析 `/dev/tpmrm0` 资源管理器命令/响应码；Rust 侧零依赖 `tpm2-protocol` 供 `runtime/tpm/rust` 构造 `TPM2_Startup` 与帧解析 |
| `no.nordicsemi.android:ble{,-ktx}` | `2.11.0` | Nordic Semiconductor Android BLE 库（BSD-3-Clause，固定于 `android_maven_install.json`），为 `runtime/bluetooth/kotlin` 的 `GattClientManager` 提供串行 GATT 请求队列、API 29–37 兼容层与 Kotlin 协程挂起扩展 |
| `androidx.lifecycle:lifecycle-service` | `2.11.1` | AndroidX 官方 `LifecycleService`（Apache-2.0，固定于 `android_maven_install.json`），为 `BossService` 与 `EmployeeService` 提供标准 `LifecycleOwner` 与 `lifecycleScope` |
| `androidx.camera:camera-{core,camera2,lifecycle}` | `1.7.0` | AndroidX CameraX（Apache-2.0，固定于 `android_maven_install.json`），为 `runtime/camera/kotlin` 的 `CameraRole` 提供相机生命周期管理、`ImageAnalysis`（CPU）与 `Preview`（HW AHB）通路，完整保留其 16 KB 对齐原生库 `libimage_processing_util_jni.so` 与 `libsurface_util_jni.so` |
| `net.java.dev.jna:jna{,-platform}` | `5.19.1`（`JNA_VERSION`） | Java Native Access（Apache-2.0 / LGPL-2.1），由 `android_versions.bzl` 与 `no_duplicate_deps` 跨 `@android_maven`（Android AAR）与 `@build_tools_maven`（桌面 JVM，含 Linux 与 Apple Silicon `darwin-aarch64` 原生 `libjnidispatch`）统一锁定，同时支撑 `//framework/gobind/kotlin`（Kotlin ↔ Go Direct Mapping + 5-callback）、UniFFI 0.33（Kotlin ↔ Rust）、`//framework/foundation/kotlin`（`.os` NDK 系统库调用）与 RBE/macOS 宿主集成测试 |
| `com.squareup:kotlinpoet{,-ksp}` | `2.5.0` | Square KotlinPoet（Apache-2.0，固定于 `android_maven_install.json`），供 `//tools/gobind/kotlin` 生成 100% 纯 Kotlin JNA 绑定与共享运行时，以及 KSP2 处理器（`framework/{binder,process,startup}/ksp`）生成 Kotlin 源码 |
| `rules_python` 宿主 CPython | `3.14.10`（`python.toolchain`） | 全仓唯一的宿主构建、脚本、`tests/device` 与 `mypy`/`pytest` 封闭 CPython 运行时（macOS / Linux / RBE / Windows 同版本同 ABI），与 `devtools` 的 `cosmo-python` 分发底座按职责解耦 |
| `@cosmo_python` | `3.12.12`（`metaist/cosmo-python`） | 专供 `devtools/python/cli` 跨平台双架构（`x86_64` + `aarch64`）单文件 Fat APE 打包与 APE 宿主验证的 Cosmopolitan Python 分发底座，经 `remote_deps.file` 固定 |
| `@py_deps` | 见根 `uv.lock` | 经 `//bazel/rules:uv_lock.bzl` 按角色离线解析：`devtools/python/common`（`h2`）、`devtools/python/cli`（`protobuf`、`grpclib`、`click`、`prometheus-client`）与 `test` 组（`pytest`）强制纯 Python `py3-none-any.whl` 以适配 `cosmo-python`；宿主 CPython 工具（`tests/device` 及 `dev` 组 `mypy 2.5.0`/`librt`/`ast-serialize`/`types-*`）按平台与 ABI 惰性拉取原生 wheel |
| `@ruff_tools` | `0.17.8` | 跨平台 6 架构固定摘要的独立 Ruff 二进制工具链（`bazel/toolchains/ruff/`），负责全仓 Python 代码检查与格式化 |
| `@qodana_jvm_community_*` | `2026.3`（`263.8789.51`） | 跨平台 6 架构（Linux / macOS / Windows × `amd64` / `arm64`）官方 JetBrains Qodana JVM Community 工具链（`bazel/toolchains/qodana/`，经 `remote_deps.file` 惰性拉取并自动校验官方 `.sha256`），负责 `//bazel/lint:kotlin_inspect_test` 全仓 Kotlin K2 语义与数据流分析 |
| `@protobuf-ts/{plugin,runtime,runtime-rpc}` | `2.11.1` | 经根 `pnpm-workspace.yaml`（`catalog:`）与 `pnpm-lock.yaml` 跨 `framework/grpcjsb/ts`（`@asl/grpcjsb`）、`app/shell-bridge`（`@rosetta/shell-bridge`）与 `tools/ts-proto` 统一锁定，并由 `aspect_rules_js` `npm_translate_lock` 原生翻译为细粒度 Bazel 目标（`3rdparty/arcane/pnpm-lock.yaml` 独立经 `@arcane_npm` 锁定 Arcane 前端），配合全仓唯一 `@protobuf//:protoc` 与 `//tools/ts-proto:protoc_gen_ts` 生成 TS 桩并经 `npm_package` 链接 `@asl/grpcjsb` |
| `@expat` | `2.11.0` | 供编译期主机工具 `@wayland//:wayland_scanner` 解析 Wayland XML 协议使用，不链接进 Android 产物 |
| `@liblinkernsbypass` | `aa397589` | 原版零补丁 `bylaws/liblinkernsbypass`（BSD-2-Clause，独立 16 KB 对齐 `liblinkernsbypass.so`，仅导出 `android_linker_ns.h` 9 个公开符号，由 `//bindings/adrenotools` 审计供 `libadrenotools.so` 与 `libhook_impl.so` 共用；默认路径零加载） |
| `@libadrenotools` | `8fae8ce2` | 原版零补丁 `bylaws/libadrenotools`（BSD-2-Clause，3 个 16 KB 对齐 `.so`：`libadrenotools.so`、`libhook_impl.so`、`libmain_hook.so`，动态链接 `liblinkernsbypass.so` 与 `libc++_shared.so`，与两份 `LICENSE` 打包入 APK `licenses/display/`）；由 `//bindings/adrenotools` 统一审计并经 `bindgen` + 惰性 `dlopen` 封装，仅在容器显式声明 `dev.asl.display.vulkan-driver` 时按需加载 |
| `@libyuv` | `1994`（`21e4fed9`） | Chromium `libyuv`（BSD-3-Clause，不含 `libjpeg_turbo`），Android ARM64 开启 NEON/SVE2 编为独立 16 KB 对齐 `libyuv.so` 并打包入 APK（`licenses/display/libyuv-LICENSE.txt`），宿主提供 `.so`/`.dylib` 供单测；由 `//bindings/libyuv` 经 `bindgen` 生成安全 Rust 封装与宿主单测，供 `libasl.display.so`、`libasl.codec.so` 与 `libasl.camera.so` 完成 BGRA↔RGBA 通道交换、`YUV_420_888 → NV12/YU12/YUYV` 旋转裁切缩放镜像转换 |
| `@wayland` | `1.26.0` | 仅在构建期编译主机端 `wayland-scanner` 工具，为客体 Vulkan Wayland WSI 生成客户端协议头与源码；宿主 `DisplayRole` 不链接 C `libwayland` |
| `@wayland_protocols` | `1.50` | 为客体 Vulkan Wayland WSI 提供标准 Wayland 扩展协议 XML（`linux-dmabuf-v1`、`linux-drm-syncobj-v1`、`presentation-time`、`tearing-control-v1`、`fifo-v1`、`commit-timing-v1`、`color-management-v1`） |
| `@libdrm` | `2.4.134` | 经 `bazel/overlays/gfxstream.MODULE.bazel` 引入，按上游可见性编译唯一客体共享库 `libdrm.so.2`（打包至 `lib/private/libdrm.so.2` 并软链至 `lib/xta64/`），供 Mesa Vulkan/Zink、gfxstream 客体库与 `libva-drm.so.2` 动态链接 |
| `@harmonyos_sans` | 官方发布包 | Huawei HarmonyOS Sans / HarmonyOS Sans SC 原版未修改 TTF 字库（裁剪保留 6 个字重：SC Regular/Medium/Bold 与 3 个 Italic）与官方 `LICENSE.txt`（`assets/licenses/app/harmonyos-sans-LICENSE.txt`），由 `//app/fonts:fonts_erofs` 与 JetBrains Mono 一起打入 `assets/fonts.erofs`，供宿主 Compose/WebView 与开启字体共享的容器共用 |
| `@jetbrains_mono` | `v2.304` | JetBrains Mono 官方可变字体（`JetBrainsMono[wght].ttf`，SIL OFL 1.1，`assets/licenses/app/jetbrains-mono-LICENSE.txt`），与 `@harmonyos_sans` 及 `60-asl-host-fonts.conf` 一起打入 `assets/fonts.erofs`，供宿主 Compose/WebView 与开启字体共享的容器共用 |
| `@tini` | `v0.19.0` | `krallin/tini` 官方静态 ARM64 发布二进制（经 `remote_deps.file` 直接下载并按官方 `.sha256sum` 校验，零源码编译），由 `//guest/init:payload` 打入 `assets/core.erofs` 的 `opt/init/tini`（随镜像只读挂入 `/mnt/asl/opt/init/tini`，并在 `--init` 时由 Sentry 只读 bind 到 `/sbin/docker-init`） |
| `github.com/erofs/go-erofs` / `erofs-rs` | `v0.3.2` / `0.3.0` | 官方纯 Go EROFS 库 `go-erofs` 供构建期工具 `//tools/erofs-packer` 生成确定性 16 KiB 块无压缩 `core.erofs`、`fonts.erofs` 与 `features/{display,codec,audio,inference}.erofs` 镜像；纯 Rust crate `erofs-rs`（无 `unsafe`）供 `framework/foundation` 的 `ErofsArchive` 在宿主侧按路径随机读取无压缩 EROFS 资产 |
| `@guest_busybox` / `@mozilla_cacerts` | 见 `MODULE.bazel` | 固定版本的 ARM64 静态 BusyBox（仅测试夹具使用，不进入正式 APK）与内置 Arcane 镜像使用的根证书包 |
| `@qemu_user_linux_x86_64` | Debian `20260929T000000Z` 快照（`qemu-user 11.1.1+ds-1`） | 预编译 static-pie `qemu-aarch64`（经 `deb_packages.members` 惰性拉取，零源码编译，不进入正式 APK）；供 `//bazel/rules:qemu_test.bzl` 在 Linux x86_64 / BuildBuddy RBE 上直接运行 ARM64 交叉编译单测（`hosted_qemu_test`、`boot_qemu_test`、`shim_qemu_test`） |
| `@bench_net_bins` | Debian `20260929T000000Z` 快照（`iperf3 3.20`、`netperf 2.7.0`） | 预编译 ARM64 网络基准二进制与依赖共享库（复用 `@guest_glibc`，仅 `//tests/device -- netbench` 惰性使用，不进入正式 APK） |
| `@kishonti_gfxbench` | `89aa956f`（GFXBench 4.0 / 5.0） | 开源 Kishonti GFXBench 4.0 与 5.0（BSD-3-Clause 代码 + CC-BY-4.0 资产，经 `git_repository` 稀疏拉取 + `bazel/patches/kishonti_gfxbench_headless_vk.patch` + `bazel/overlays/kishonti_gfxbench.BUILD.bazel` 静态编为无窗口执行器：4.0 覆盖 5 项 1920×1080 离屏 GLES 3.0/3.1 与 ETC2 资产；5.0 以 C++11 标准库 Poco shim 零外部依赖覆盖 4 项 Aztec Ruins 1080p/1440p 离屏 ES 3.2 与 Headless Vulkan 及 ASTC 资产，仅设备基准测试消费，不进入正式 APK） |
| `@vkmark` | `83a128d6`（2025.01） | 开源 Vulkan 图形基准（`bazel/overlays/vkmark.BUILD.bazel`，复用 `@gfxstream` 单源 Vulkan 头文件与 `vk.xml`，搭配 `tests/bench/gpu/vkmark/` 离屏 WSI 插件，不进入正式 APK） |
| `@glm` | `1.0.3` | 头文件数学库（`bazel/overlays/glm.BUILD.bazel`，供 `@vkmark` 基准编译使用，不进入正式 APK） |
| `@assimp` | `6.0.6` | 3D 模型导入库（`bazel/overlays/assimp.BUILD.bazel`，仅启用 `3DS` 与 `PLY` 导入器并链接系统 `-lz`，供 `@vkmark` 加载模型资产使用，不进入正式 APK） |
| `@gvisor_upstream_tests` | `release-20261214.0`（`f1cf95c5`） | 经 `bazel/overlays/gvisor_upstream.bzl` 惰性拉取的未修改上游 gVisor 源码树（搭配 `@com_google_absl`、`@com_google_googletest`、`@com_google_benchmark` 与 `@upstream_rootfs_{arm64,x86_64}`），由 `//tests/upstream:bundle_{arm64,x86_64}` 与 `//tests/upstream:policy_json` 直接经 Bazel/RBE 交叉编译原版 266 项 ARM64/x86_64 syscall 测试与冻结策略（不进入正式 APK，零 Docker 依赖） |

Android 音频输出直接消费 `MODULE.bazel` 固定版本的官方 [Google Oboe 1.11.2](https://github.com/google/oboe/releases/tag/1.11.2) 归档（`@oboe` + `bazel/patches/oboe.patch` + `bazel/overlays/oboe.BUILD.bazel`）编译独立 16 KB 对齐的 `liboboe.so`，由 `bindings/oboe/`（`src/{lib.rs,bridge.{hpp,cc}}`）经 `cxx.rs`（`#[cxx::bridge]`）对接 Rust，无需维护第三方 Rust wrapper fork。升级 Oboe 时，更新 `MODULE.bazel` 版本并核对 `bazel/patches/oboe.patch`，再验证回调并发、格式协商与设备关闭。

客体桌面会话代理 `asl-guest-agent`（`guest/graphics/agent/`）以纯 Rust 消费上游 `wayland-client`、`wayland-protocols{,-wlr,-misc}`、`zbus`、`x11rb`、`xim` 与 `tokio`，运行在容器内部对接未修改原生桌面合成器（Phosh / Plasma Mobile / GNOME Shell）与 Xwayland，不引入额外 C 依赖或上游 fork。

## Android 音频发布材料

宿主 APK 在 `assets/licenses/audio/` 提供 16 份音频授权文本、作者声明与补丁说明，由 `runtime/audio/rust` 的 Bazel 目标从源码与归档直接收集，版本由 `Cargo.lock`、`MODULE.bazel` 与 `bazel/toolchains/android_versions.bzl` 固定：

| 链接组件 | 宿主授权文件的来源 |
|---|---|
| Google Oboe（`liboboe.so`） | Apache-2.0 正文（`Oboe-LICENSE.txt`）、原作者署名以及 `bazel/patches/oboe.patch` 修改说明。[Oboe 许可证](https://github.com/google/oboe/blob/1.11.2/LICENSE) |
| PulseAudio 17.0 | 上游 `LICENSE`、`LGPL`、`src/pulsecore/filter/LICENSE.WEBKIT` 及 `src/pulsecore/g711.c` 开头的 Sun 声明。[上游许可说明](https://github.com/pulseaudio/pulseaudio/blob/v17.0/LICENSE) |
| `libsndfile.so`（1.2.2）、`libspeexdsp.so`（1.2.1） | 上游归档中的 `COPYING` 以及 libsndfile 包含的 Apple ALAC（`src/ALAC/LICENSE`）、GSM 06.10（`src/GSM610/COPYRIGHT`）和 Sun G.72x（`src/G72x/g72x.c`）声明。[libsndfile 源码说明](https://github.com/libsndfile/libsndfile/blob/1.2.2/README) |
| 动态 C++ 运行时（`libc++_shared.so`）、Rust 运行时依赖 | NDK `NOTICE.toolchain` 中 libc++、libc++abi 等实际链接运行时的声明；`Rust-runtime.txt` 记录音频 crate 的 Android 目标 Rust 依赖署名与许可正文。[LLVM 许可证](https://llvm.org/LICENSE.txt) |

分发 AGPL/LGPL 组件时，同时提供与该 APK 对应的源码、固定依赖、补丁及构建材料（PulseAudio、libsndfile 与 speexdsp 均已编译为独立 `.so` 动态链接）。Guest 配置模板使用发行版提供的标准客户端与插件，客户端二进制及其许可随 Guest 镜像分发。[LGPL 2.1 正文](https://github.com/pulseaudio/pulseaudio/blob/v17.0/LGPL)

## 子模块

各 fork 的精确上游基线提交、补丁明细与升级流程统一在[上游子模块分支与补丁维护](forks.md#当前分支基线总览)维护，本表只列职责索引：

| 子模块 | 上游 | 来源 | 用途 | 维护入口 |
|---|---|---|---|---|
| `gvisor` | gvisor/gvisor | fork | Sentry 用户态内核 | [gVisor 补丁](forks.md#gvisor-补丁系列) |
| `moby` | moby/moby | fork | 进程内 dockerd 与 containerd | [moby 补丁](forks.md#3rdpartymoby) |
| `buildkit` | moby/buildkit | fork | `docker build` | [buildkit 补丁](forks.md#3rdpartybuildkitplatforms-与-sys) |
| `platforms` | containerd/platforms | fork | 镜像平台匹配 | [platforms 补丁](forks.md#3rdpartybuildkitplatforms-与-sys) |
| `sys` | moby/sys | fork | mount 库（只替换 `moby/sys/mount`） | [sys 补丁](forks.md#3rdpartybuildkitplatforms-与-sys) |
| `arcane` | getarcaneapp/arcane | fork | App 内置的容器管理界面（原生 Bzlmod 构建） | [arcane 补丁](forks.md#3rdpartyarcane) |
| `mobileglues` | MobileGL-Dev/MobileGlues | fork | 客体桌面 GL 默认后端与 `glslangValidator` | [mobileglues 补丁](forks.md#3rdpartymobileglues) · [渲染栈](../subsystems/display/rendering.md) |
| `gfxstream` | google/gfxstream | fork | 客体 GLES 客户端与 Android 16 KB 宿主 GLES/Vulkan 渲染库 | [gfxstream 补丁](forks.md#3rdpartygfxstream) · [渲染栈](../subsystems/display/rendering.md) |
| `mesa` | mesa/mesa | fork | Linux ARM64 客体硬件 Vulkan ICD（`libasl.graphics.vulkan.so`）、无 LLVM Mesa Zink 桌面 GL 4.6 后端与独立 `mesa_glcpp_standalone` | [mesa 补丁](forks.md#3rdpartymesa) · [渲染栈](../subsystems/display/rendering.md) |

MobileGlues 的 `rosetta` 分支经 `MODULE.bazel` 原生 Bzlmod 模块 `@mobileglues` 接入，自带 glslang、SPIRV-Cross、xxhash 与 flat_hash_map 子模块（版本由上游固定，同时提供主机端 `@mobileglues//:glslangValidator` 与无 GPU 宿主单测）。上游还有一个只在 `-DPROFILING=ON` 时编译的 perfetto 子模块，分支里已删除：`update = none` 挡不住 `submodule.recurse` 下的 `git pull`/`git checkout`，它们仍会去 android.googlesource.com 克隆整个 perfetto。

取得源码：

```sh
git clone --recursive git@github.com:Android-Subsystem-for-Linux/rosetta.git
# 已有仓库
git submodule update --init --recursive
```

补丁、提交与分支改写的规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。

## fork 的提交与推送

子模块的 `origin` 是 HTTPS 地址，推送走 SSH。主仓推送前子模块提交必须已在 fork 上：

```sh
git -C 3rdparty/<名字> push git@github.com:Android-Subsystem-for-Linux/<仓库>.git rosetta
git push --recurse-submodules=check origin main
```

各 fork 的补丁系列与升级步骤见对应页面；新增 fork 时在组织下 `gh repo fork <上游> --org Android-Subsystem-for-Linux`，以固定的上游提交建 `rosetta` 分支，再登记到本页与 `.gitmodules`。
