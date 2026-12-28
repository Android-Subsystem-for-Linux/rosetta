# 第三方依赖

[文档目录](../README.md) · [构建](building.md) · [上游子模块分支](forks.md) · [术语表](../guide/glossary.md)

**本仓库执行外部依赖单一来源铁律：同一类工具链或第三方原生库在整个依赖图中只允许一份来源，由 `//bazel/lint:no_duplicate_deps` 强制门禁。** 根 [MODULE.bazel](../../MODULE.bazel) 通过 `include()` 拆分为 `bazel/overlays/{remote_deps,gfxstream}.MODULE.bazel` 与 `bazel/toolchains/{deb_packages,go,rust/rust,android_maven}.MODULE.bazel`，按三层管理全部外部依赖：

1. **未经过 fork 的 C/C++ 库**：在 `bazel/overlays/remote_deps.MODULE.bazel` 以固定版本声明官方发布归档（校验和由 Bazel 9 Bzlmod `facts` 自动锁定在 `MODULE.bazel.lock`），经 `bazel/overlays/` 构建定义直接由 Bazel 编译。
2. **预编译工具链、JVM/Python/Node.js 依赖与客体运行库**：由 Bzlmod 扩展与 `bazel/toolchains/android_versions.bzl` 统一锁定，摘要分别持久化在 `MODULE.bazel.lock`、`uv.lock`、`pnpm-lock.yaml`、`android_maven_install.json`、`build_tools_maven_install.json`、`go.sum` 与 `Cargo.lock`；C/C++ 工具链与 `libclang`/`clang-format` 统一复用单一 Android NDK。
3. **组织 fork**：留在 `3rdparty/` 子模块（工作分支统一为 `rosetta`），构建期只读、零写入。

`MODULE.bazel.lock` 禁止包含本机绝对路径；工具 `tools/stateify` 使用独立隔离的 `go.mod`。

## 单一来源禁令

1. **自动化门禁（`bazel test //bazel/lint:no_duplicate_deps`，实现见 [dep_policy.py](../../bazel/lint/dep_policy.py)）**：
   - 禁止 Bzlmod 模块：`toolchains_llvm`、`llvm-project`、`rules_foreign_cc`、`rules_android_ndk`、`rules_rust_bindgen`、`vulkan_headers`、`meson`、`pkgconf`。
   - 全仓 `rules_python` `python.toolchain(...)` 只允许声明唯一宿主 CPython 版本（当前 `3.14`）。
   - 禁止 `Cargo.lock` 引入 `protoc-bin-vendored`、`buf` 与 `cmake`（Rust 统一复用 `@protobuf//:protoc` 与 Bazel 原生 C/C++ 构建）。
   - 审计根 `uv.lock`：`cosmo-python` 闭包成员（`asl-devtools-common`、`devtools-cli`）与 `test` 组传递依赖必须全为纯 Python wheel（`py3-none-any.whl`），且全锁文件禁止 `buf`/`bufbuild`/`grpcio`/`grpcio-tools`/`mypy-protobuf`/`protoc*`。
   - 校验 `android_versions.bzl` ↔ `MODULE.bazel` 单源一致：强制 Kotlin、KSP、Hilt、AGP、gRPC、ktlint、Qodana 与跨双 Maven 仓统一的 JNA（`5.19.1`）零漂移。
2. **评审约定**：不引入 `rules_pkg`、`vcpkg`、`corrosion` 与 Zig；全仓复用唯一 `@crates//:bindgen` 搭配 NDK `libclang`。

## 固定版本依赖清单

### 1. 原生 C/C++ 叠加层与厂商预编译库

| 仓库 / 坐标 | 版本 | 用途与产物边界 |
|---|---|---|
| `@bluez` | `5.88` | 仅编译 7 份 `LGPL-2.1-or-later` `src/shared/*` 搭配自研反应堆编为独立 `libbluez_shared.so`（受 `bluez_license_audit_test` 零 GPL-2.0+ 门禁），经 `bindgen` 供 `libasl.bluetooth.so` 调用。 |
| `@box64_src` | `v0.4.4`（`2f130fab`） | 原版 `ptitSeb/box64`（启用 `BOX32`），供 `guest/xta64` 构建、官方 34 项 64 位与 24 项 32 位测试清单及原版对照二进制消费。 |
| `@oboe` | `1.11.2` | Google Oboe（`bazel/patches/oboe.patch`）编为独立 `liboboe.so`，由 `//bindings/oboe` 经 `cxx.rs` 供音频域调用。升级时须核对回调并发、格式协商与设备关闭。 |
| `@pulseaudio` | `17.0` | 纯 Bazel 编译嵌入式 PulseAudio 4 个独立 `.so`（`libpulse`、`libpulsecommon-17.0`、`libpulsecore-17.0`、`libprotocol-native`），禁用 NLS 与动态模块装载，由 `//bindings/pulseaudio` 封装。 |
| `@libsndfile` | `1.2.2` | 采样文件解析（禁用外置编解码器），编为独立 `libsndfile.so` 供 PulseAudio 共用。 |
| `@speexdsp` | `1.2.1` | PulseAudio 重采样器，编为独立 `libspeexdsp.so`。 |
| `@mimalloc` | `3.7.2` | `MI_SHARED_LIB` + `-ftls-model=local-dynamic` 编为独立 `libmimalloc.so`，供 `libasl.executor.so` 作为 `#[global_allocator]`。 |
| `@zstd` | `1.6.0` | 编译为独立 `libzstd.so`（`licenses/core/zstd-LICENSE.txt`），经 `//bindings/zstd` 提供字典单块压缩/解压（`SHC3` 缓存）与流式 `.tar.zst` 解包，另含宿主 `zstd_dictbuilder` 与 `zstd_cli`。 |
| `@libyuv` | `1994`（`21e4fed9`） | Android ARM64 开启 NEON/SVE2 编为独立 `libyuv.so`（`licenses/core/libyuv-LICENSE.txt`），供显示、编解码与摄像头完成像素格式与旋转缩放转换。 |
| `@liblinkernsbypass` | `aa397589` | 独立 `liblinkernsbypass.so`（仅导出 9 个公开符号），供 `libadrenotools.so` 与 `libhook_impl.so` 共用；默认路径零加载。 |
| `@libadrenotools` | `8fae8ce2` | 编为 `libadrenotools.so`、`libhook_impl.so`、`libmain_hook.so`；经 `//bindings/adrenotools` 惰性 `dlopen`，仅在声明 `dev.asl.graphics.vulkan-driver` 时加载。 |
| `@turnip_driver` | `v1.3.1`（`turnip_faux123_v1.3.1-turbo.adpkg.zip`，zip SHA-256 `b1c473f9…18157180`；`.so` SHA-256 `c82ca60b…781600e2`） | MIT 开源 `faux123/turnip-faux123-driver`（Mesa `26.3.0-devel` `git-32dfa03f0d` + 回移补丁，统一覆盖 Adreno 6xx/7xx/8xx，`libvulkan_freedreno.so` `14,312,904` B，导出 `HMI`，需 API 30+ `@LIBC_R`）；单包替代旧分拆双驱动并压为 `turnip.tar.zst`（`1.99 MiB` / `2,089,197` B）随 `split_graphics` 按需解压（不采用 GPL-3.0 仓库的 `StevenMXZ` 发行版以保持 MIT 许可洁净）。 |
| `@panvk_kbase_driver` | `panvk-kbase-v27.0.0`（`521d5e60aa`，zip SHA-256 `6b0dc967…d4d73c67`；`.so` SHA-256 `96529f74…70f63388`） | MIT 开源 Mesa PanVK `27.0.0-devel`（Arm Mali v6–v14 Bifrost/Valhall/CSF `mali_kbase`，`libvulkan_panfrost.so` `31,221,680` B，导出 `vk_icdGetInstanceProcAddr` / `HMI`，API 29+ `LIBC_P`）；与 Bifrost 驱动固实压缩为 `panvk.tar.zst`（`5.23 MiB` / `5,487,608` B）随 `split_graphics` 按需解压。 |
| `@panvk_bifrost_driver` | `v1.0.004`（`soulexit-panvk-1.0.004.zip`，zip SHA-256 `71613fec…b1114961`；`.so` SHA-256 `1abdad41…493a67c9`） | MIT 开源 Mesa PanVK `27.0.0-devel`（`c99ebca8a1`）/ `soulexit/panvk-bifrost-soulexit`（Arm Mali Bifrost JM G76/G72/G52，含华为 Kirin 适配，`libvulkan_panfrost_bifrost.so` `27,937,304` B，`DT_SONAME=libvulkan_panfrost.so`，导出 `vk_icdGetInstanceProcAddr` / `HMI`，API 29+ `LIBC_P`，16 KB 对齐）；与 `@panvk_kbase_driver` 同包 `panvk.tar.zst`。 |
| `@radv_xclipse_driver` | `v1.9.5`（`radv-xclipse-27.0.0-devel-1fb017b.zip`，zip SHA-256 `fb3e499f…d141f216`；`.so` SHA-256 `20325746…60274bfe`） | MIT / 宽松许可 `JimVulkan/radv-xclipse`（Mesa `27.0.0-devel` `1fb017b`，Samsung Exynos Xclipse 920/530/940/540/950/550/960 `sgpu`，`vulkan.radeon.so` `19,600,008` B，`DT_SONAME=libvulkan_radeon.so`，导出 `vk_icdGetInstanceProcAddr` / `HMI`，实际 ELF 下限 API 30+ `@LIBC_R`，相对 `meta.json` 声明的 `34`）；压为 `radv.tar.zst`（`4.00 MiB` / `4,194,467` B）并打包 `assets/licenses/graphics/radv-xclipse-NOTICE.txt` 随 `split_graphics` 分发。 |
| `@openssl` | `4.1.1.bcr.2` | BCR 官方模块（预生成 ARMv8 汇编，零 Perl 依赖），打包为独立 `libcrypto.so`（`licenses/tpm/openssl-LICENSE.txt`）专供 `libtpms.so`。 |
| `@libtpms` | `v0.10.3` | 仅编译 TPM 2.0 与 OpenSSL 后端为独立 `libtpms.so`（`licenses/tpm/libtpms-LICENSE.txt`），经 `//bindings/libtpms` 生成 Rust 封装。 |
| `@libdrm` | `2.4.134` | 经 `gfxstream.MODULE.bazel` 编译唯一客体共享库 `libdrm.so.2`，供 Mesa/Zink、gfxstream 客体库与 `libva-drm.so.2` 链接。 |
| `@onnxruntime_android_aar` / `@triton_common` | `1.32.0` / `82f8bc7e` | Maven `onnxruntime-android`（MIT，`libonnxruntime.so`）与 Triton KServe v2 `.proto`，打入 `split_inference`。 |
| `@onnxruntime_android_qnn_aar` / `@qnn_runtime_aar` | `2.9.0` / `2.53.0` | 高通 ORT QNN EP 与 QNN HTP 运行库（11 个 ARM64 `.so` + 7 个 Hexagon Skel 压为 `skel.tar.zst` 16.91 MiB），仅打入 `split_inference_qnn`（适用 [AGPL-3.0 §7 例外](../../LICENSE-EXCEPTION)，不进单体包）。 |
| `@onnxruntime_ep_neuropilot` | `v0.4.0` | 官方联发科 NeuroPilot EP 预编译双 `.so`（`libonnxruntime_providers_neuropilot.so`、`libneuron_op_capability.so`），仅打入 `split_inference_neuropilot`（适用 §7 例外，不进单体包）。 |

### 2. 运行库、字体与客体载荷

| 仓库 / 坐标 | 版本 | 用途 |
|---|---|---|
| `github.com/google/go-tpm` / `tpm2-protocol` | `v0.9.8` / `1.7.2` | Go 侧供 Sentry `vtpm` 解析 `/dev/tpmrm0` 命令响应；Rust 侧供 `runtime/tpm/rust` 构造 `TPM2_Startup` 与帧解析。 |
| `github.com/erofs/go-erofs` / `erofs-rs` | `v0.3.2` / `0.3.0` | Go `go-erofs` 供 `//tools/erofs-packer` 生成确定性 16 KiB 无压缩 EROFS；Rust `erofs-rs` 供 `framework/foundation` 随机读取 EROFS 资产。 |
| `no.nordicsemi.android:ble{,-ktx}` | `2.11.0` | 为 `runtime/bluetooth/kotlin` 的 `GattClientManager` 提供串行 GATT 队列与协程挂起扩展。 |
| `androidx.lifecycle:lifecycle-service` | `2.11.1` | 为 `SupervisorService` 与 `EmployeeService` 提供标准 `LifecycleOwner` 与 `lifecycleScope`。 |
| `androidx.camera:camera-{core,camera2,lifecycle}` | `1.7.0` | 为 `CameraService` 提供 `ImageAnalysis`（CPU）与 `Preview`（HW AHB）采集通路，保留其 2 个 16 KB 对齐 JNI 库。 |
| `androidx.games:games-activity` | `4.4.2` | 为前台显示客户端 `DisplayActivity` 与 `bindings/game-activity` 提供原生输入、软键盘、触控与生命周期桥接。 |
| `androidx.sqlite:sqlite-bundled` | `2.7.1` | 经 `//bindings/sqlite` 提取全 APK 唯一 `libsqliteJni.so`（SQLite 3.50.1，`licenses/core/androidx-sqlite-bundled-LICENSE.txt`），由 Room 2.8.5（`BundledSQLiteDriver()`）与 `app/webui/go`（`libasl.webui.so`）共用；`android_elf_audit` 校验 `JNI_OnLoad` 与全部 81 个 `sqlite3_*` 导出符号。 |
| `net.java.dev.jna:jna{,-platform}` | `5.19.1` | 跨 `@android_maven` 与 `@build_tools_maven` 统一锁定，支撑 `framework/gobind/kotlin`、UniFFI 0.33、`framework/foundation/kotlin` `.os` NDK 调用与宿主集成测试。 |
| `com.squareup:kotlinpoet{,-ksp}` | `2.5.0` | 供 `//tools/gobind/kotlin` 生成纯 Kotlin JNA 绑定，以及 KSP2 处理器生成源码。 |
| `@protobuf-ts/{plugin,runtime,runtime-rpc}` | `2.11.1` | 经根 `pnpm-lock.yaml` 与 `aspect_rules_js` 锁定，配合 `@protobuf//:protoc` 与 `//tools/ts-proto` 生成 WebView gRPC TypeScript 桩。 |
| `@harmonyos_sans` / `@jetbrains_mono` | 官方发布包 / `v2.304` | 裁剪后的 HarmonyOS Sans SC（6 字重）与 JetBrains Mono 可变字体，由 `//app/fonts:fonts_erofs` 与 `//app/fonts:fonts_erofs_so` 封装为 `lib/arm64-v8a/libasl.erofs.fonts.so`（逻辑名 `fonts.erofs`）供宿主与容器共用。 |
| `@tini` | `v0.19.0` | 官方静态 ARM64 二进制（按 `.sha256sum` 校验），打入 `core.erofs` 的 `opt/init/tini`，`--init` 时只读 bind 至 `/sbin/docker-init`。 |
| `github.com/mattn/go-sqlite3` / `gorm.io/driver/sqlite` | `v1.14.55` / `v1.6.0` | 供 `app/webui/go` 与 `francis` 访问 SQLite；`bazel/patches/go_sqlite3_shared_lib.patch` 注入确定性 `BUILD.bazel`（`-DUSE_LIBSQLITE3`，排除内置 amalgamation），经 `//bindings/sqlite:sqlite_cgo` 在 Android 动态链接 `libsqliteJni.so`、在非 Android 宿主 `go_test` 静态链接 `@bench_sqlite//:sqlite3_host`；`bazel/patches/francis_sqlite3.patch` 同步更新 `francis` 源码与生成的 `BUILD.bazel`，改为接收调用方注入的 `*sql.DB`（标准 `"sqlite3"` 驱动）并以 `errors.Is(err, sqlite3.ErrConstraint)` 判断约束错误。 |
| `kit.getarcane.app/*`、`getarcane.dev/copacetic` | 见根 `go.mod` | 供 `app/webui/go` 使用的普通外部第三方 Go 工具依赖（已移除 `kit.getarcane.app/sys/cgroup`），不作为 fork 维护。 |

`app/webui/` 衍生自上游 BSD 3-Clause 项目 [getarcaneapp/arcane](https://github.com/getarcaneapp/arcane)，其版权与许可声明保留在 [app/webui/LICENSE.upstream](../../app/webui/LICENSE.upstream)（`Copyright (c) 2025, Kyle Mendell`），随 APK 打包至 `assets/licenses/app/webui-upstream-BSD-3-Clause.txt`。

客体桌面代理 `asl-guest-agent`（`guest/graphics/agent/`）以纯 Rust 消费 `wayland-client`、`wayland-protocols{,-wlr,-misc}`、`zbus`、`x11rb`、`xim` 与 `tokio`，无额外 C 依赖或上游 fork。

### 3. 宿主构建与质量工具链

| 仓库 / 工具链 | 版本 | 用途 |
|---|---|---|
| `rules_python` 宿主 CPython | `3.14` | 全仓唯一宿主构建脚本、`tests/device`、`mypy` 与 `pytest` 封闭运行时，跨平台同版本同 ABI。 |
| `@cosmo_python` | `3.12.12` | 专供 `devtools/python/cli` 打包跨平台双架构（`x86_64` + `aarch64`）单文件 Fat APE 与 APE 宿主验证。 |
| `@py_deps` | 见根 `uv.lock` | 经 `uv_lock.bzl` 按角色解析：`devtools` 与 `test` 组强制纯 Python wheel，宿主工具（`tests/device`、`mypy`）惰性拉取平台原生 wheel。 |
| `@ruff_tools` | `0.17.8` | 6 架构固定摘要 Ruff 工具链，负责全仓 Python 检查与格式化。 |
| `@qodana_jvm_community_*` | `2026.3`（`263.8789.51`） | 6 架构官方 JetBrains Qodana JVM Community 工具链，驱动 `kotlin_inspect_test` 离线 K2 分析。 |
| `@expat` / `@wayland` / `@wayland_protocols` | `2.11.0` / `1.26.0` / `1.50` | 仅编译主机端 `wayland-scanner` 生成客体 Vulkan Wayland WSI 协议代码，不链接进 Android 产物。 |

### 4. 仅测试与基准依赖（不打包进 APK）

| 仓库 | 版本 / 基线 | 用途 |
|---|---|---|
| `@guest_busybox` / `@guest_libstdcxx` | Debian `20260929` 快照 | ARM64 静态 BusyBox（仪器测试与上游 rootfs）与 `libstdc++.so.6`（支撑容器内 C++ Python wheel 推理测试）。 |
| `@qemu_user_linux_x86_64` | `qemu-user 11.1.1+ds-1` | 预编译 static-pie `qemu-aarch64`，供 `qemu_test.bzl` 在 Linux x86_64 / RBE 上运行 ARM64 单测。 |
| `@gvisor_upstream_tests` | `release-20261214.0`（`f1cf95c5`） | 未修改上游 gVisor 源码树（搭配 `absl`/`googletest`/`benchmark` 与 `@upstream_rootfs_{arm64,x86_64}`），经 `//tests/upstream` 交叉编译 266 项 syscall 测试与冻结策略。 |
| `@linux_ntsync_selftests` | `0fcb05b7` | 8 份固定提交的 Linux 内核 `ntsync` 源码与 selftests，供 `//tests/ntsync:all_bins` 交叉编译静态 ARM64 musl ELF。 |
| `@bench_{coremark,scimark2,7zip_*,sqlite*}` | CoreMark `96a71e47` / SciMark2 `1c` / 7-Zip `26.06` / SQLite `3.55.0` | 公开 CPU 基准源码与预编译包，供 `//tests/bench/cpu` 四路对照（A64 原生 / shim A64 / 原版 Box64 / shim x64）；`bazel/overlays/bench_sqlite.BUILD.bazel` 另复用 `@bench_sqlite` 提供 `:sqlite3_headers`（Android cgo 头文件，不打包 `sqlite3.c`）与 `:sqlite3_host`（非 Android 宿主 `go_test` 静态库）。 |
| `@bench_net_bins` | `iperf3 3.20` / `netperf 2.7.0` | 预编译 ARM64 网络基准二进制（复用 `@guest_glibc`），供 `//tests/device -- netbench` 使用。 |
| `@kishonti_gfxbench` | `89aa956f`（4.0 / 5.0） | 稀疏拉取开源 GFXBench 4.0（5 项 1080p 离屏 GLES 3.0/3.1，ETC2）与 5.0 Aztec Ruins（4 项 1080p/1440p ES 3.2 + Headless Vulkan，ASTC），供 `gpubench` 使用。 |
| `@vkmark` / `@glm` / `@assimp` | `83a128d6` / `1.0.3` / `6.0.6` | 开源 Vulkan 图形基准及数学/模型库依赖（复用 `@gfxstream` Vulkan 头文件），搭配离屏 WSI 插件供 `gpubench` 使用。 |
| `@test_mobilenetv2_{fp32,int8}` / `@guest_tritonclient_wheels` | ONNX Models `c5cae0f1` / `tritonclient 2.76.0` | MobileNetV2 FP32/INT8 验证模型与 ARM64 `cp314` `tritonclient[grpc]` wheel 闭包，供 `//tests/inference:rootfs_tar` 与 `//tests/device -- inference` 使用。 |

## Android 音频发布材料

宿主 APK 在 `assets/licenses/audio/` 提供 16 份音频授权文本、作者声明与补丁说明，由 `runtime/audio/assets`（`//runtime/audio/assets:licenses_tree`）的 Bazel 目标从源码与归档自动收集：

| 链接组件 | 宿主授权文件来源 |
|---|---|
| Google Oboe（`liboboe.so`） | Apache-2.0 正文（`Oboe-LICENSE.txt`）、原作者署名与 `bazel/patches/oboe.patch` 说明。[Oboe 许可证](https://github.com/google/oboe/blob/1.11.2/LICENSE) |
| PulseAudio 17.0 | 上游 `LICENSE`、`LGPL`、`src/pulsecore/filter/LICENSE.WEBKIT` 与 `src/pulsecore/g711.c` Sun 声明。[上游许可说明](https://github.com/pulseaudio/pulseaudio/blob/v17.0/LICENSE) |
| `libsndfile.so`（1.2.2）、`libspeexdsp.so`（1.2.1） | 上游 `COPYING` 以及 libsndfile 内的 Apple ALAC、GSM 06.10 与 Sun G.72x 声明。[libsndfile 源码说明](https://github.com/libsndfile/libsndfile/blob/1.2.2/README) |
| `libc++_shared.so` 与 Rust 运行时依赖 | NDK `NOTICE.toolchain` 运行时声明；`Rust-runtime.txt` 记录音频 crate 的 Android 目标 Rust 依赖许可正文。[LLVM 许可证](https://llvm.org/LICENSE.txt) |

分发 AGPL/LGPL 组件时须同步提供对应 APK 的源码、固定依赖、补丁与构建材料（PulseAudio、libsndfile 与 speexdsp 均已拆为独立 `.so` 动态链接）。Guest 配置模板使用发行版标准客户端与插件，其二进制与许可随 Guest 镜像分发。[LGPL 2.1 正文](https://github.com/pulseaudio/pulseaudio/blob/v17.0/LGPL)

## 子模块

各 fork 的精确上游基线、补丁明细与升级流程维护在[上游子模块分支与补丁维护](forks.md#当前分支基线总览)，提交、分支改写与推送规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)：

| 子模块 | 上游 | 用途 | 维护入口 |
|---|---|---|---|
| `gvisor` | gvisor/gvisor | Sentry 用户态内核 | [gVisor 补丁](forks.md#gvisor-补丁系列) |
| `moby` | moby/moby | 进程内 dockerd 与 containerd | [moby 补丁](forks.md#3rdpartymoby) |
| `buildkit` | moby/buildkit | `docker build` | [buildkit 补丁](forks.md#3rdpartybuildkitplatforms-与-sys) |
| `platforms` | containerd/platforms | 镜像平台匹配 | [platforms 补丁](forks.md#3rdpartybuildkitplatforms-与-sys) |
| `sys` | moby/sys | mount 库（只替换 `moby/sys/mount`） | [sys 补丁](forks.md#3rdpartybuildkitplatforms-与-sys) |
| `mobileglues` | MobileGL-Dev/MobileGlues | 客体桌面 GL 默认后端与 `glslangValidator` | [mobileglues 补丁](forks.md#3rdpartymobileglues) · [渲染栈](../subsystems/graphics/rendering.md) |
| `gfxstream` | google/gfxstream | 客体 GLES 客户端与 16 KB 宿主 GLES/Vulkan 渲染库 | [gfxstream 补丁](forks.md#3rdpartygfxstream) · [渲染栈](../subsystems/graphics/rendering.md) |
| `mesa` | mesa/mesa | Linux ARM64 硬件 Vulkan ICD、无 LLVM Zink GL 4.6 与 `mesa_glcpp_standalone` | [mesa 补丁](forks.md#3rdpartymesa) · [渲染栈](../subsystems/graphics/rendering.md) |

`3rdparty/mobileglues` 经原生 Bzlmod 模块 `@mobileglues` 接入，自带上游固定版本的 `glslang`/`SPIRV-Cross`/`xxhash`/`flat_hash_map` 子模块；分支已删除仅用于 `-DPROFILING=ON` 的 `perfetto` 子模块，避免递归拉取时触发无效克隆。
