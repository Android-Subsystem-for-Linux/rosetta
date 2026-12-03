# 第三方依赖

[文档目录](../README.md) · [构建](building.md) · [gVisor 分支](../gvisor/fork.md) · [moby、buildkit、platforms、sys 与 arcane 分支](../engine/fork.md)

**第三方依赖按性质分三层管理：未经过 fork 的 C/C++ 库优先经仓库统一的 vcpkg（Manifest 模式 + 固定 `builtin-baseline` + Gradle 自包含引导）集成；预编译二进制工具链与客体运行库包（如 `bazel`、`zig`、`cosmocc`、`:sysroot` 的 Debian ARM64 glibc、`:winsys` 的 Debian ARM64 sysroot 与 `libc++1-18` 运行库、`:core` 的 `tini` 静态 ARM64 二进制、NDK）由 Gradle 固定版本与 SHA-256 缓存；打过补丁的组织 fork（`rosetta` 分支）以及包管理器未收录或滞后的完整上游源码树/构建脚本放在 `3rdparty/` 子模块。** Maven、Go、Cargo、pnpm 与 Bazel 模块由各自的锁文件固定。

Android 输出使用组织维护的 [oboe-rs 分支](https://github.com/Android-Subsystem-for-Linux/oboe-rs/tree/rosetta)。Cargo 的 `rev` 固定 Rust 包和 oboe-sys 的提交，oboe-sys 的 gitlink 固定 [Google Oboe 1.11.2](https://github.com/google/oboe/releases/tag/1.11.2)。升级 Oboe 时，从同一 NDK 与新头文件重新生成四种 Android ABI 的绑定，再验证回调并发、格式协商与设备关闭。

## Android 音频发布材料

宿主 APK 在 `assets/licenses/audio/` 提供音频实现的授权文本、作者声明和 fork 修改说明。对应版本由 Cargo 锁、PulseAudio overlay port、vcpkg 基线和 NDK 版本固定。

| 链接组件 | 宿主授权文件的来源 |
|---|---|
| oboe、oboe-sys、Google Oboe | Apache-2.0 正文（Oboe 的 `LICENSE`）、原作者署名以及组织 fork 的修改说明。[Oboe 许可证](https://github.com/google/oboe/blob/1.11.2/LICENSE) |
| PulseAudio 17.0 | 上游 `LICENSE`、`LGPL`、`src/pulsecore/filter/LICENSE.WEBKIT` 及 `src/pulsecore/g711.c` 开头的 Sun 声明。由 `cmake/vcpkg/ports/pulseaudio/` 经 vcpkg 下载固定 `v17.0` 归档构建，使用 simple 数据库、Speex 重采样器，禁用 NLS 与动态模块装载，内置纯 C Bionic API 26–32 兼容层。[上游许可说明](https://github.com/pulseaudio/pulseaudio/blob/v17.0/LICENSE) |
| libsndfile、speexdsp | vcpkg 安装目录中各包的 `share/<包名>/copyright`。libsndfile 的实际链接还包含 Apple ALAC、GSM 06.10 和 Sun G.72x，分别收集其源码的 `src/ALAC/LICENSE`、`src/GSM610/COPYRIGHT` 和 `src/G72x/g72x.c` 开头的声明。[libsndfile 源码说明](https://github.com/libsndfile/libsndfile/blob/1.2.2/README) |
| 静态 C++ 运行时、Rust 运行时依赖 | NDK `NOTICE.toolchain` 中 libc++、libc++abi 等实际链接运行时的声明；`Rust-runtime.txt` 按 Cargo 的 Android 目标依赖记录 `uniffi`（MPL-2.0）与 `num-traits`、`libc`、`bytes`、`once_cell`、`anyhow`、`static_assertions` 的署名与许可正文。[LLVM 许可证](https://llvm.org/LICENSE.txt) |

分发 GPL/LGPL 组件时，同时提供与该 APK 对应的源码、固定依赖、补丁及构建材料，使接收方可以重建并重新链接静态 LGPL 依赖。Guest 配置模板使用发行版提供的标准客户端与插件，客户端二进制及其许可随 Guest 镜像分发。[LGPL 2.1 正文](https://github.com/pulseaudio/pulseaudio/blob/v17.0/LGPL)

## vcpkg（未 fork 的 C/C++ 库）

根任务 `:prepareVcpkg` 按固定 commit（声明于 `gradle/libs.versions.toml`）与 SHA-256 缓存 vcpkg 注册表归档，并调用归档自带的官方 `bootstrap-vcpkg` 脚本按其上游内置的 `vcpkg-tool-metadata.txt` 校验并缓存 `vcpkg` 可执行文件（可通过 `local.properties` 的 `vcpkg.root` 覆盖）。共享的 triplets（`x64-cosmo`、`arm64-cosmo`、`arm64-android-api26`、`arm64-linux-gnu`）、工具链与 overlay ports（`cmake/vcpkg/ports/pulseaudio`、`cmake/vcpkg/ports/quickjs-ng`）位于 `cmake/vcpkg/`，二进制缓存位于 `${GRADLE_USER_HOME}/caches/rosetta-vcpkg/archives`。

`audiosys` 通过 `cmake/vcpkg/ports/pulseaudio/` overlay port 构建嵌入式 PulseAudio 17.0 服务端核心与 Native Protocol 库：上游 vcpkg 端口仅构建桌面客户端并排除 Android，本仓库的 overlay port 在固定 `v17.0` 归档上禁用 NLS（移除 `gettext-libintl`/`libiconv`）和动态模块加载（移除 `libltdl` 与全部 GNU Autotools 宿主依赖）、嵌入 Bionic API 26–32 兼容层、通过 vcpkg 自带的 `vcpkg-tool-meson` 与宿主 `pkgconf` 端口构建并自动命中二进制缓存。

devtools 不使用 protobuf C++ 运行时：协议在 TypeScript 侧由 `protobuf-ts` 的静态消息类处理，`devtools/scripts/gen-proto.mjs`（任务 `:devtools:generateProto`）通过 npm 锁定的 `@bufbuild/buf` 与 `@protobuf-ts/plugin`（`protoc-gen-ts`）从 `proto/` 与 `3rdparty/gvisor` 提取出的 `SandboxOptions` 描述符生成 TypeScript 代码。QuickJS-NG 因上游 vcpkg 端口滞后在 `0.16.2`（存在多 fd `poll()` 派发缺陷，上游已在 `v0.18.0` 修复），通过 `cmake/vcpkg/ports/quickjs-ng/` overlay port 升级至固定 `v0.18.0`，由 vcpkg 同源提供宿主 `qjsc` 与目标 `libqjs.a` 并命中二进制缓存。

| 模块 Manifest | 依赖库 | 用途 |
|---|---|---|
| `audiosys/vcpkg.json` | `pulseaudio`（overlay port）、`libsndfile`（关闭默认编解码特性）、`speexdsp` | arm64 API 26 宿主嵌入式 PulseAudio 核心与 Native Protocol，以及采样文件解析与重采样；`libsndfile`/`speexdsp` 静态链接进宿主音频库 |
| `winsys/vcpkg.json` | `vulkan-headers` | 编译 MobileGlues 所需的 Vulkan 头文件 |
| `devtools/vcpkg.json` | `nghttp2`、`quickjs-ng`（overlay port `v0.18.0`，含 `libc` 与宿主 `qjsc`） | `:devtools` Fat APE 的 HTTP/2 帧引擎与 QuickJS 运行时/字节码编译器；协议、加密、路径、事件与 CLI 解析由 TypeScript 层的 pnpm 依赖承担 |

## 子模块

| 子模块 | 上游 | 来源 | 基线 | 用途 | 补丁 |
|---|---|---|---|---|---|
| `gvisor` | gvisor/gvisor | fork | `go` 分支上 `release-20261109.0` 的合并点 | Sentry 用户态内核 | [gVisor 分支](../gvisor/fork.md#补丁系列) |
| `moby` | moby/moby | fork | `docker-v29.10.0` | 进程内 dockerd 与 containerd | [moby 补丁](../engine/fork.md#moby-补丁系列) |
| `buildkit` | moby/buildkit | fork | `v0.35.0` | `docker build` | [buildkit 补丁](../engine/fork.md#buildkit-补丁系列) |
| `platforms` | containerd/platforms | fork | `v1.0.0-rc.5` | 镜像平台匹配 | [platforms 补丁](../engine/fork.md#platforms-补丁) |
| `sys` | moby/sys | fork | `mount/v0.3.5` | mount 库（只替换 `moby/sys/mount`） | [sys 补丁](../engine/fork.md#sys-补丁) |
| `arcane` | getarcaneapp/arcane | fork | `v3.1.1` | App 内置的容器管理界面 | [arcane 补丁](../engine/fork.md#arcane-补丁系列) |
| `mobileglues` | MobileGL-Dev/MobileGlues | fork | `97558a69` | winsys 的桌面 GL 前端 | [winsys](../graphics/winsys.md) |
| `box64` | ptitSeb/box64 | 原版 | `v0.4.4` | xta64 的兼容层源码与原版对照 | — |
| `corrosion` | corrosion-rs/corrosion | 原版 | `v0.6` | shim 的 CMake ↔ Cargo 集成 | — |
| `gfxstream` | google/gfxstream | 原版 | `5c921810` | winsys 的 GLES 客户端与 Android 渲染库 | — |

MobileGlues 的 `rosetta` 分支自带 glslang、SPIRV-Cross、xxhash 与 flat_hash_map 子模块，版本由上游固定。上游还有一个只在 `-DPROFILING=ON` 时编译的 perfetto 子模块，分支里已删除：`update = none` 挡不住 `submodule.recurse` 下的 `git pull`/`git checkout`，它们仍会去 android.googlesource.com 克隆整个 perfetto。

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
