# 第三方依赖

[文档目录](../README.md) · [构建](building.md) · [上游子模块分支](forks.md) · [术语表](../guide/glossary.md)

**本仓库执行外部依赖单一来源铁律：同一类底层工具链或第三方原生库在整个依赖图中只允许存在一份来源，由 `//bazel/lint:no_duplicate_deps` 强制门禁。** 第三方依赖按性质分三层管理：

1. **未经过 fork 的 C/C++ 库**：在根 `MODULE.bazel` 中以固定版本的官方发布归档声明（校验和由 Bazel 9 Bzlmod `facts` 自动锁定在 `MODULE.bazel.lock`，不手抄 SHA-256），并通过 `bazel/overlays/` 中的 Bazel 构建定义直接编译（不再使用 vcpkg、Corrosion、Meson 或 pkgconf）。
2. **预编译工具链、JVM/Python 依赖与客体运行库**：由 Bzlmod 扩展与 `bazel/toolchains/android_versions.bzl` 固定版本（Go、Rust、Kotlin、Node.js（`guest/arcane`）、golangci-lint、`cosmo-python`、`devtools/cli/uv.lock` 纯 Python wheel、Cosmocc、Buf/protoc、Debian ARM64/x86_64 sysroot、`tini`、`rules_jvm_external` 锁文件与 Android SDK/NDK/CMake），所有远端下载摘要统一持久化在 `MODULE.bazel.lock`、`devtools/cli/uv.lock`、`android_maven_install.json` 与 `build_tools_maven_install.json`；宿主构建用 LLVM/Clang/LLD、`libclang`、`clang-format` 与 Python 3.11 统一复用已安装的单一 Android NDK。
3. **组织 fork 与完整只读上游源码树**：留在 `3rdparty/` 子模块中，构建期只读、绝不向子模块写入任何文件。

Maven（`android_maven_install.json`、`build_tools_maven_install.json`）、Go（`go.work`、`runtime/core/sentry/go.mod`、`tests/devtools/go.mod` 与 `tools/*/go.mod`）、Cargo（根 `Cargo.lock` 与 `tests/bench/a64bench/Cargo.lock`）、`uv`（`devtools/cli/uv.lock`）与 Bzlmod（`MODULE.bazel.lock`）各自锁定精确版本与摘要，且 `MODULE.bazel.lock` 禁止包含本机绝对路径。

## 单一来源禁令

1. **脚本强制门禁（`bazel test //bazel/lint:no_duplicate_deps`）**：静态审计 `MODULE.bazel`、`MODULE.bazel.lock`、`Cargo.lock` 与 `devtools/cli/uv.lock`（实现见 [no_duplicate_deps.py](../../bazel/lint/no_duplicate_deps.py)）：
   - 禁止 Bzlmod 模块：`toolchains_llvm`、`llvm-project`、`rules_foreign_cc`、`rules_android_ndk`、`rules_rust_bindgen`、`vulkan_headers`、`aspect_rules_js`、`aspect_rules_esbuild`、`aspect_rules_ts`、`rules_oci`、`meson`、`pkgconf`；
   - 禁止 `rules_python` 独立下载解释器（`python.toolchain(`），宿主构建 Python 统一复用 NDK / RBE 单一解释器；
   - 禁止 `Cargo.lock` 引入 `protoc-bin-vendored`（Rust `prost-build` 统一消费 Bazel 提供的唯一 `@protobuf//:protoc`）；
   - 审计 `devtools/cli/uv.lock`：运行时包及其传递依赖必须全部提供纯 Python `*-py3-none-any.whl`，且禁止引入 `buf`/`bufbuild`/`grpcio`/`grpcio-tools`/`mypy-protobuf`/`protoc`/`protoc-bin-vendored`/`protoc-wheel-0`/`pywin32`。
2. **仓库架构约定**（依赖评审把关，不重复引入外包构建层）：
   - 不引入 `rules_pkg`、`vcpkg`、`corrosion` 与 Zig；
   - 跨仓库复用唯一 `@crates//:bindgen`（由 `rules_rust` 与 NDK `libclang` 提供），不引入重复版本的 `bindgen`。

## 固定版本 Bazel 原生覆盖库（`bazel/overlays/`）

| 外部仓库 | 版本 | 用途 |
|---|---|---|
| `@pulseaudio` | `17.0` | 嵌入式宿主 PulseAudio 核心与 Native Protocol（4 个 16 KB 对齐 `.so`：`libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`libprotocol-native.so`），纯 Bazel `cc_library`/`cc_binary` 编译，禁用 NLS 与动态模块装载，动态链接 `libsndfile.so` / `libspeexdsp.so`，复用共享 Bionic API 29–32 兼容模块（`//framework/bionic-compat:execinfo`） |
| `@libsndfile` | `1.2.2` | 采样文件解析（关闭外置编解码器，按上游 `create_symbols_file.py` 版本脚本编为独立 16 KB 对齐 `libsndfile.so`，供 `libpulsecommon-17.0.so` 与 `libpulsecore-17.0.so` 共用） |
| `@speexdsp` | `1.2.1` | PulseAudio 重采样器（按上游可见性编为独立 16 KB 对齐 `libspeexdsp.so`） |
| `@mimalloc` | `3.7.2` | 微软 `microsoft/mimalloc` 内存分配器（`MI_SHARED_LIB` + `-ftls-model=local-dynamic` 编为独立 16 KB 对齐 `libmimalloc.so` / 宿主测试 `.dylib`，经 `//framework/mimalloc` 供 `libshim.so`、`librosetta_display.so` 与 `librosetta_audio.so` 共同作为 `#[global_allocator]` 复用） |
| `@cosmo_python` | `3.12.12`（`metaist/cosmo-python`） | `devtools/cli` 的跨平台双架构（`x86_64` + `aarch64`）Cosmopolitan Python Fat APE 底座，经 `remote_deps.file` 固定并由 `//bazel/rules:cosmo_python.bzl` 裁剪重打包 |
| `@devtools_py` | 见 `devtools/cli/uv.lock` | 经 `//bazel/rules:uv_lock.bzl` 离线精确筛选的纯 Python `*-py3-none-any.whl` 依赖：运行时为 `protobuf`（7.37.x）、`grpclib`（含 `h2`/`hpack`/`hyperframe`/`multidict`）、`click`、`prometheus-client`，仅测试期含 `mypy` 与 `types-protobuf` |
| `@expat` | `2.11.0` | 供编译期主机工具 `@wayland//:wayland_scanner` 解析 Wayland XML 协议使用，不链接进 Android 产物 |
| `@liblinkernsbypass` | `aa397589` | 原版零补丁 `bylaws/liblinkernsbypass`（BSD-2-Clause，独立 16 KB 对齐 `liblinkernsbypass.so`，仅导出 `android_linker_ns.h` 9 个公开符号，供 `libadrenotools.so` 与 `libhook_impl.so` 共用；默认路径零加载） |
| `@libadrenotools` | `8fae8ce2` | 原版零补丁 `bylaws/libadrenotools`（BSD-2-Clause，3 个 16 KB 对齐 `.so`：`libadrenotools.so`、`libhook_impl.so`、`libmain_hook.so`，动态链接 `liblinkernsbypass.so` 与 `libc++_shared.so`，与两份 `LICENSE` 打包入 APK `licenses/display/`）；仅在容器显式声明 `dev.rosetta.display.vulkan-driver` 时由 `DisplayRole` 按需 `dlopen` |
| `@libxkbcommon` | `1.13.3` | 宿主 Wayland 键盘映射纯 C 核心库（`bazel/overlays/xkbcommon.BUILD.bazel`，无 `pkgconf`/`meson`、不编译 X11/Wayland CLI，按上游 `xkbcommon.map` 编为独立 16 KB 对齐 `libxkbcommon.so` 与 macOS `libxkbcommon.dylib` 供 `librosetta_display.so` 与宿主 `host_test` 动态链接，经内嵌 `keymap_us.xkb` 构造键位图，无需打包 `xkeyboard-config`） |
| `@wayland` | `1.26.0` | 仅在构建期编译主机端 `wayland-scanner` 工具，为客体 Vulkan Wayland WSI 生成客户端协议头与源码；宿主 `DisplayRole` 不链接 C `libwayland` |
| `@wayland_protocols` | `1.50` | 为客体 Vulkan Wayland WSI 提供标准 Wayland 扩展协议 XML（`linux-dmabuf-v1`、`linux-drm-syncobj-v1`、`presentation-time`、`tearing-control-v1`、`fifo-v1`、`commit-timing-v1`、`color-management-v1`） |
| `@mesa` | `6e4a7708` | 经 `bazel/overlays/gfxstream.MODULE.bazel` 固定；搭配 `bazel/overlays/mesa_guest_vulkan.patch` 与 `bazel/overlays/mesa_linux_vulkan.BUILD.frag` 交叉编译 Linux ARM64 客体硬件 Vulkan ICD（`libasl-vulkan.so`）与无 LLVM Mesa Zink 桌面 GL 4.6 后端（动态链接 `libdrm.so.2` 与 Debian sysroot `libz.so.1`） |
| `@libdrm` | `2.4.124` | 按上游可见性编译唯一客体共享库 `libdrm.so.2`（打包至 `lib/private/libdrm.so.2` 并软链至 `lib/xta64/`），供 Mesa Vulkan/Zink、gfxstream 客体库与 `libva-drm.so.2` 动态链接 |
| `@xwayland_satellite` | `v0.8.3` | 无根 X11-to-Wayland 桥接器（MPL-2.0，原版零补丁源码），经隔离 `xsat_crate`（`@xwayland_satellite_crates`）与 `override_target_build_script` 复用仓内唯一 `@crates//:bindgen` 和 NDK `libclang` 交叉编译 Linux ARM64 二进制，打包至 `/mnt/asl/opt/graphics/bin/xwayland-satellite` 与 `licenses/xwayland-satellite-LICENSE.txt`（配套在 `@linux_arm64_gnu_sysroot` 中引入 `libxcb-{composite,res,cursor,render-util,image,util}`） |
| `@harmonyos_sans` | 官方发布包 | Huawei HarmonyOS Sans / HarmonyOS Sans SC 原版未修改 TTF 字库与官方 `LICENSE.txt`，单份打包于 APK `assets/mnt/opt/graphics/share/fonts/harmonyos-sans/`，由 Android Compose UI、Arcane WebUI、宿主纯 Rust SSD 标题栏（`tiny-skia 0.12` + `fontdue 0.9`）与客体桌面共享 |
| `@tini` | `v0.19.0` | `krallin/tini` 官方静态 ARM64 发布二进制（经 `remote_deps.file` 直接下载并按官方 `.sha256sum` 校验，零源码编译），打包为 `assets/mnt/opt/init/tini`（随 `assets/mnt/` 1:1 只读挂入 `/mnt/asl/opt/init/tini`，并在 `--init` 时由 Sentry 从源命名空间只读 bind 到 `/sbin/docker-init`） |
| `@guest_busybox` / `@mozilla_cacerts` | 见 `MODULE.bazel` | 固定版本的 ARM64 静态 BusyBox（仅测试夹具使用，不进入正式 APK）与内置 Arcane 镜像使用的根证书包 |

Android 音频输出使用子模块 `3rdparty/oboe-rs`（组织维护的 [oboe-rs 分支](https://github.com/Android-Subsystem-for-Linux/oboe-rs/tree/rosetta)），通过 `MODULE.bazel` 原生 Bzlmod 模块 `@oboe_rs` 直接编译 `sys/oboe`（[Google Oboe 1.11.2](https://github.com/google/oboe/releases/tag/1.11.2)）为独立 16 KB 对齐的 `liboboe.so`。升级 Oboe 时，从同一 NDK 与新头文件重新生成 Android ABI 绑定，再验证回调并发、格式协商与设备关闭。

宿主 Wayland 协议状态机直接引用上游 [Smithay](https://github.com/Smithay/smithay)（固定提交 `18f064c3`，仅启用 `wayland_frontend`、`default-features = false`，不 fork 至 `3rdparty/`）与 `xkbcommon 0.9`。`xkbcommon` crate 保留上游 `#[link(name = "xkbcommon")]`，`MODULE.bazel` 的 `link_deps` 只提供 Bazel 编译的 `@libxkbcommon` 搜索路径；rustc 把该声明的 `-l` 放在引用它的 rlib 之后，GNU ld `--as-needed` 才不会丢弃这个库。另以最小 `crate.annotation(patches = [...])` 挂载两处隔离补丁（待上游合入后移除）：

- `bazel/overlays/smithay_android.patch`（上游 PR 跟进项）：新增 `Seat::add_keyboard_from_string`（免磁盘 `xkeyboard-config`）、Android `<v7` `KeymapFile` `memfd_create` 匿名回退、`TextInputActivation::cursor_rectangle_changed` 与 `compositor_input_method` 绑定期自动 `enter`、`Output::set_physical_size` 实时物理尺寸更新、`SelectionSource::client` 剪贴板属主识别、macOS `security_context` `socket_type` 兼容，以及修复上游 `impl Source for WlDataSource` 缺失的 `accepted -> wl_data_source.target` 转发；
- `bazel/overlays/reis_macos.patch`（上游 PR 跟进项）：在 `target_vendor = "apple"` 上将 `reis/src/util.rs` 中 Linux 专有的 `SendFlags::NOSIGNAL` / `RecvFlags::CMSG_CLOEXEC` 替换为 `empty()` 并在 `recvmsg` 后通过 `fcntl_setfd` 补设 `FD_CLOEXEC`，使其通过 macOS 宿主测试编译。

## Android 音频发布材料

宿主 APK 在 `assets/licenses/audio/` 提供 16 份音频授权文本、作者声明与 fork 修改说明，由 `runtime/audio/native` 的 Bazel 目标从源码与归档直接收集，版本由 `Cargo.lock`、`MODULE.bazel`、`3rdparty/oboe-rs` 与 `bazel/toolchains/android_versions.bzl` 固定：

| 链接组件 | 宿主授权文件的来源 |
|---|---|
| oboe、oboe-sys、Google Oboe（`liboboe.so`） | Apache-2.0 正文（`Oboe-LICENSE.txt`）、原作者署名以及组织 fork 的修改说明。[Oboe 许可证](https://github.com/google/oboe/blob/1.11.2/LICENSE) |
| PulseAudio 17.0 | 上游 `LICENSE`、`LGPL`、`src/pulsecore/filter/LICENSE.WEBKIT` 及 `src/pulsecore/g711.c` 开头的 Sun 声明。[上游许可说明](https://github.com/pulseaudio/pulseaudio/blob/v17.0/LICENSE) |
| `libsndfile.so`（1.2.2）、`libspeexdsp.so`（1.2.1） | 上游归档中的 `COPYING` 以及 libsndfile 包含的 Apple ALAC（`src/ALAC/LICENSE`）、GSM 06.10（`src/GSM610/COPYRIGHT`）和 Sun G.72x（`src/G72x/g72x.c`）声明。[libsndfile 源码说明](https://github.com/libsndfile/libsndfile/blob/1.2.2/README) |
| 动态 C++ 运行时（`libc++_shared.so`）、Rust 运行时依赖 | NDK `NOTICE.toolchain` 中 libc++、libc++abi 等实际链接运行时的声明；`Rust-runtime.txt` 记录音频 crate 的 Android 目标 Rust 依赖署名与许可正文。[LLVM 许可证](https://llvm.org/LICENSE.txt) |

分发 GPL/LGPL 组件时，同时提供与该 APK 对应的源码、固定依赖、补丁及构建材料（PulseAudio、libsndfile 与 speexdsp 均已编译为独立 `.so` 动态链接）。Guest 配置模板使用发行版提供的标准客户端与插件，客户端二进制及其许可随 Guest 镜像分发。[LGPL 2.1 正文](https://github.com/pulseaudio/pulseaudio/blob/v17.0/LGPL)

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
| `mobileglues` | MobileGL-Dev/MobileGlues | fork | 客体桌面 GL 默认后端与 `glslangValidator` | [mobileglues 补丁](forks.md#3rdpartymobileglues) · [渲染栈](../subsystems/media/rendering.md) |
| `gfxstream` | google/gfxstream | fork | 客体 GLES 客户端与 Android 16 KB 宿主 GLES/Vulkan 渲染库 | [gfxstream 补丁](forks.md#3rdpartygfxstream) · [渲染栈](../subsystems/media/rendering.md) |
| `oboe-rs` | katyo/oboe-rs | fork | Android 音频 Oboe 绑定与独立 `liboboe.so` 构建 | [oboe-rs 补丁](forks.md#3rdpartyoboe-rs) · [音频系统](../subsystems/media/audio.md) |
| `box64` | ptitSeb/box64 | 原版（`v0.4.4`） | `guest/xta64` 的兼容层源码与官方测试集 | [x64 验收](../testing/x64-validation.md) |

MobileGlues 的 `rosetta` 分支经 `MODULE.bazel` 原生 Bzlmod 模块 `@mobileglues` 接入，自带 glslang、SPIRV-Cross、xxhash 与 flat_hash_map 子模块（版本由上游固定，同时提供主机端 `@mobileglues//:glslangValidator` 与无 GPU 宿主单测）。上游还有一个只在 `-DPROFILING=ON` 时编译的 perfetto 子模块，分支里已删除：`update = none` 挡不住 `submodule.recurse` 下的 `git pull`/`git checkout`，它们仍会去 android.googlesource.com 克隆整个 perfetto。

取得源码：

```sh
git clone --recursive git@github.com:Android-Subsystem-for-Linux/rosetta.git
# 已有仓库
git submodule update --init --recursive
```

设备基准的公开语料（coremark、scimark2、7-Zip、SQLite、ntsync 用的 Linux 头文件）不是构建依赖，由 `tools/device` 按 SHA-256 下载到 `tests/build/`。

补丁、提交与分支改写的规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。

## fork 的提交与推送

子模块的 `origin` 是 HTTPS 地址，推送走 SSH。主仓推送前子模块提交必须已在 fork 上：

```sh
git -C 3rdparty/<名字> push git@github.com:Android-Subsystem-for-Linux/<仓库>.git rosetta
git push --recurse-submodules=check origin main
```

各 fork 的补丁系列与升级步骤见对应页面；新增 fork 时在组织下 `gh repo fork <上游> --org Android-Subsystem-for-Linux`，以固定的上游提交建 `rosetta` 分支，再登记到本页与 `.gitmodules`。
