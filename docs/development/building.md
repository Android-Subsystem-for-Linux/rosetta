# 构建

[文档目录](../README.md) · [质量检查](quality.md) · [上游测试](../testing/upstream-tests.md) · [术语表](../guide/glossary.md)

先配置工具链和子模块，再用 Gradle 构建 APK。宿主命令行 `devtools` 是独立的程序；它连接设备，不应交叉编译成 Android 可执行文件。

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| JDK | 启动 `gradlew` 需要 17 及以上 | Gradle daemon 固定用 JDK 25（[gradle-daemon-jvm.properties](../../gradle/gradle-daemon-jvm.properties)），本机没有时由 Gradle 自动下载；它不等于各模块的 Java 字节码目标 |
| Git LFS | 当前稳定版 | 拉取启动素材与测试 rootfs 的 BusyBox；构建和测试使用真实文件，不读取 LFS 指针 |
| Android SDK / NDK | 以 [gradle.properties](../../gradle.properties) 为准 | `androidCompileSdk`（含 `androidCompileSdkMinor`，GeckoView 要求 37.2）、`androidTargetSdk`、`androidMinSdk` 与 `ndkVersion` 是统一来源 |
| Go | [core/go.mod](../../core/go.mod) 固定（≥ `1.27.4`） | 构建自动编译 gomobile 与协议工具；按 `local.properties` 的 `go.bin`、本机 PATH/登录 shell（满足版本要求时）依次发现，缺失或版本不足时由工具链按宿主平台自动下载固定归档并校验 SHA-256 缓存 |
| Rust | [rust-toolchain.toml](../../rust-toolchain.toml) 固定 | 包含所需组件与 Android/musl/guest 目标；根 [Cargo.toml](../../Cargo.toml) 是主 workspace 与锁文件。`cargo` 位置先取 `local.properties` 的 `cargo.bin`，缺失时按 PATH/登录 shell 发现 |
| libclang | 随已固定 Android NDK 提供 | `Toolchain` 自动导出 NDK 内置 `libclang` 为 `LIBCLANG_PATH`（供 `bindgen` 读取 Box64、PulseAudio、`winsys-window` 与 `wlroots-rosetta` 头文件），零额外安装 |
| CMake / Ninja | SDK 里的 CMake，版本为 gradle.properties 的 `cmakeVersion` | 用 SDK Manager 安装，自带 Ninja。shim 经 AGP 与 Corrosion 使用它；Gradle 把它放进 `:audiosys`、`:devtools`、`:xta64`、`:winsys` 与 `./gradlew device` 的 PATH |
| Bazel | `8.4.2` | `:winsys` 用它构建 `3rdparty/gfxstream` 宿主/客体库并通过 `toolchains_llvm` 对接 NDK 内置 LLVM 交叉工具链；优先使用 `local.properties` 的 `bazel.bin` 或本机 `8.4.2`，否则自动下载官方二进制并校验 SHA-256 缓存 |
| vcpkg / cosmocc | Gradle 固定版本与 SHA-256 自动缓存 | `:prepareVcpkg` 缓存 vcpkg 注册表并经官方 `bootstrap-vcpkg` 引导 `vcpkg` 可执行文件，`:devtools:prepareCosmocc` 引导 Cosmopolitan Libc 工具链（构建单一双架构 Fat APE `devtools`）；无需手工安装，亦可在 `local.properties` 用 `vcpkg.root`、`cosmocc.dir` 指向本机目录 |
| clang-format | 随已固定 Android NDK 提供 | `:devtools:clangFormatCheck` 与 `:devtools:clangFormat` 直接调用 NDK 内置 `clang-format`，零额外安装 |
| Zig | `0.16.0` | Rust 经 Zig 的 clang 驱动链接 guest 程序；`xta64-build` 在链接后就地写入 `PT_INTERP` 与 `DT_RPATH`，不再依赖宿主 `patchelf`。优先使用 `local.properties` 的 `zig.bin` 或本机同版本 `zig`，否则由工具链按宿主平台自动下载并校验 SHA-256 缓存 |
| Node.js / npx | ≥ 26（自动引导 `26.14.0` LTS） | `:app:buildArcaneImage` 与 `:devtools:pnpmInstall` 统一通过 `PnpmExec`（固定 `pnpm@12.22.0`）按锁文件安装依赖，`:devtools` 由 `NodeExec` 驱动 `esbuild` 与 `tsc`；优先使用 `local.properties` 的 `node.bin`/`npx.bin` 或本机 ≥ 26 的 `node`，否则由工具链按宿主平台自动下载并校验 SHA-256 缓存 |
| Docker | 制备上游测试件时需要 | 须能运行 Linux ARM64 容器（打包内置 Arcane 镜像不依赖宿主 Docker） |

本机工具位置覆盖可与 `sdk.dir` 同层写在 `local.properties`，值必须是绝对路径（`go`、`node`、`zig`、`bazel` 缺失或版本不满足时会自动下载缓存，无需手工填写）：

```properties
go.bin=/opt/homebrew/bin/go
cargo.bin=/Users/<user>/.cargo/bin/cargo
zig.bin=/opt/homebrew/bin/zig
node.bin=/opt/homebrew/bin/node
bazel.bin=/opt/homebrew/bin/bazel
```

缺省时构建按 PATH、登录 shell 依次自动发现。从 Finder 启动的 IDE 与它拉起的 daemon 继承 launchd 的最小 PATH，看不到 Homebrew 与 rustup 的目录，这时声明是唯一可靠来源。

获取源码时带上子模块：

```sh
git clone --recursive https://github.com/Android-Subsystem-for-Linux/rosetta.git
# 或在已有仓库里
git submodule update --init --recursive
git lfs install
git lfs pull
```

第三方源码、vcpkg Manifest 与固定二进制依赖的分层与补丁规则见[第三方依赖](third-party.md)。

## 常用命令

```sh
./gradlew :app:assembleDebug                 # 调试 APK
./gradlew :app:assembleRelease               # 发布 APK（未签名）
./gradlew qualityCheck --warning-mode fail   # 全部格式、静态检查与宿主测试
./gradlew :devtools:check --warning-mode fail    # 只跑 devtools 的 clang-format、TypeScript 类型检查与宿主 APE 测试
./gradlew :shim:check --warning-mode fail    # 只跑 shim 的宿主 cargo test
./gradlew qualityFormat                      # 自动格式化（Kotlin/Go/Rust/C++）
./gradlew device --args='COMMAND [flags]'    # 设备测试与诊断

# 宿主命令行（单一跨平台 x86_64 + aarch64 Fat APE），输出到 devtools/build/bin/devtools
./gradlew :devtools:assemble
```

质量检查的范围见[质量检查](quality.md)，设备测试见[测试](../testing/overview.md#测试层次)，安装与设备准备见[运行指南](../guide/running.md#1-构建与安装)。`cmd package compile -m speed -f` 是请求 Android 提前编译应用字节码（dexopt）；实际编译状态受 ROM 与 debuggable 属性影响，测量时应记录状态，不假定每次请求都有同样效果。

## 构建脚本的组织

每个组件是一个 Gradle 项目，跨项目只经声明的产物依赖：`:app` → `:core` → `:arch`、`:proto`、`:shim`（`:annotations` 与 `:ksp` 服务 `:arch`），`:app` → `:audiosys` → `:arch`，`:app` → `:displaysys` → `:arch`、`:proto` 与 `:winsys`（Android 宿主渲染库及 Linux ARM64 客体图形包），`:app` → `:devtools` → `:core`，`:core` 的运行资源取自 `:sysroot` 与 `:xta64` 的 payload，宿主 CLI 由 `:devtools` 自己打包为 `assets/host/devtools`。`:winsys` 负责 Android 宿主 `libgfxstream_backend` 与跨平台自动交叉编译的 Linux ARM64 客体图形包（`winsys-guest-bundle`）。

同一类构建只有一份实现，放在 included build `toolchains/`；各模块脚本只写声明。

| 类型 | 用途 |
|---|---|
| `rosetta.android.library` / `rosetta.android.application` | SDK 级别、NDK、arm64、Java 17、Lint 口径与 Kotlin 警告即错误 |
| `rosetta.jvm` | 运行在构建里的 Kotlin 库（KSP 处理器与注解），class 文件目标 Java 11 |
| `rosetta.toolchain` / `Toolchain` / `ToolArchive` | 按需惰性解析 go、cargo、node/npx、zig、bazel、SDK CMake/Ninja、NDK（含 `clang-format`、`libclang` 与 Unix `python3`）及可选 `vcpkg.root`/`cosmocc.dir`；`go`、`node`、`zig`、`bazel` 优先本机满足版本要求的可执行文件，否则自动下载官方归档/二进制并 SHA-256 校验缓存在 `${GRADLE_USER_HOME}/caches/rosetta-toolchains/` |
| `GoExec`、`CargoExec`、`PnpmExec`、`NodeExec`、`CMakeBuild`、`CMakeScript` | 以工具链 PATH 与环境变量运行 Go、Cargo、固定版本的 pnpm、Node、CMake 构建与独立 CMake 脚本（支持 Bazel、vcpkg Manifest、overlay triplets/ports、cosmocc、Zig 与 Corrosion 串联）；`GoExec` 支持 `--args` 与 android/arm64 目标 |
| `PrepareVcpkg`、`PrepareCosmocc`、`DebianSysroot`、`ApeLink`、`ClangFormat` | 引导固定版 vcpkg 与 cosmocc、纯 JVM 校验解包固定 Debian ARM64 `.deb` sysroot、融合双架构 Fat APE 并执行 `pecheck`、调用 NDK `clang-format` |
| `GomobileBind`、`GoLint`、`SysrootPayload`、`Xta64Payload`、`VerifiedBinary`、`RuntimeAssets`、`ModuleRuntimeAssets`、`OciImage`、`GenerateSplashPortraits` 等 | 各自一类产物的打包与检查 |

## 构建链

```mermaid
flowchart TB
    Xta64[":xta64:payload<br/>Rust crate + Box64 兼容层"] --> Files[":core:stageRuntimeAssets<br/>core/assets/files"]
    SysrootPayload[":sysroot:payload<br/>AArch64 glibc / 加载器 / libgcc"] --> Files
    Tini[":core:dockerInit<br/>krallin/tini Release (arm64)"] --> Files
    Files --> Runtime["AGP 静态 assets"]
    Proto["proto/src/main/proto"] --> Buf["Buf + protoc-gen-go<br/>(tools/protogen)"]
    Buf --> GoApi["core/api"]
    GoApi --> Gomobile["gomobile bind<br/>core/build/gomobile/&lt;variant&gt;"]
    Proto --> JvmProto[":proto<br/>Java / gRPC Kotlin"]
    Proto --> DevToolsProto[":devtools:generateProto<br/>@bufbuild/buf + protoc-gen-ts"]
    DevToolsProto --> DevToolsBundle[":devtools:bundleMain<br/>esbuild"]
    DevToolsBundle --> DevToolsBuild[":devtools:buildX64 / buildArm64<br/>cosmocc + vcpkg (quickjs-ng / nghttp2)"]
    DevToolsBuild --> DevToolsApe[":devtools:linkApe<br/>Fat APE devtools"]
    DevToolsApe --> HostAssets[":devtools:stageHostAssets<br/>assets/host/devtools"]
    Proto --> Prost["执行端 build.rs<br/>prost-build"]
    Systrap["systrap / sysmsg 的 ABI 声明"] --> HostedAbi["hosted-abi<br/>Go 类型检查与布局计算"]
    HostedAbi --> Shim
    Shim["shim(Rust crate)"] --> Corrosion["CMake + Corrosion<br/>libshim.so"]
    Prost --> Shim
    Corrosion --> UniFFI["uniffi-bindgen<br/>Kotlin 绑定"]
    KSP["annotations + ksp"] --> Services["512 个 Worker Service<br/>+ manifest"]
    Gomobile --> App["app APK"]
    JvmProto --> App
    UniFFI --> App
    Corrosion --> App
    Services --> App
    Runtime --> App
    HostAssets --> App
```

| 部分 | 位置 | 说明 |
|---|---|---|
| Go 工具 | `tools/protogen`、`tools/golangci` | 独立 Go 模块固定 buf、protoc 插件与 golangci-lint 版本，不污染 `core/go.mod`；编译到 `core/build/go-tools` |
| gomobile | `:core` 的 `bind<Variant>Gomobile` | 一个进程只能有一个 Go 运行时，所有导出的 Go 包一次绑定成 `libgojni.so`；每个变体生成一份 AAR 与源码 Jar；Java、JNI 与 consumer ProGuard 由 AGP 公开 API 接入 |
| Rust workspace | 根 `Cargo.toml`、`Cargo.lock` | 主 workspace 包含 `audiosys`、`displaysys`、`shim`、`shim-abi` 和 shim 的生成工具、`xta64`、`xta64/tools/xta64-build` 和 `winsys` 的四个 crate（`winsys`、`winsys-platform`、`winsys-window`、`wlroots-rosetta`）。`tests/bench/a64bench` 是独立客体基准，保留自己的锁与 profile。Cargo target 在仓库根 `target/`。`xta64` profile 使用 `panic = "abort"`，其余沿用 release |
| audiosys | `audiosys/src/main/assets/mnt/files/audio/`、`audiosys/build.gradle.kts`、`audiosys/CMakeLists.txt`、`cmake/vcpkg/ports/pulseaudio/` | App 依赖可选的 audiosys AAR，AGP 合并客户端配置到 APK，通过已有挂载提供给 guest 的 `/mnt/asl/audio/`。`:audiosys:buildAudio` 通过 vcpkg（自定义 `pulseaudio` overlay port，自动使用 `vcpkg-tool-meson`、宿主 `pkgconf` 与纯 CMake 的 `libsndfile`/`speexdsp`，Unix 复用 NDK 内置 Python 3.11）、NDK 和 Corrosion 构建 arm64 release 宿主库并命中 vcpkg 二进制缓存，APK 将 Rust、PulseAudio 与协议库一起交付到 `lib/arm64-v8a/`，构建主机无需安装 Meson、pkg-config、GNU Autotools、m4 或 patchelf。 |
| displaysys | `displaysys/src/main/assets/mnt/files/graphics/`、`displaysys/build.gradle.kts`、`displaysys/CMakeLists.txt`、`winsys/native/guest/`、`winsys/native/bundle.cmake` | 宿主侧通过 NDK + Corrosion 编译 `librosetta_display.so`（含 `magma-gpu` Kumquat、控制面 memfd 合成池与 `AChoreographer` VSYNC）并静态链接未分叉 `3rdparty/gfxstream` 与树外 `android_window_bridge.cpp`。客体侧由 `:winsys:guestSysroot`（Debian ARM64 sysroot 与 `libc++ 18` 运行库）与 `:winsys:prepareGuestToolchain`（直接复用 NDK 内置 Clang/LLD/LLVM 工具，零额外下载）在 macOS/Linux 宿主上自动交叉编译并经 `llvm-readelf`/`llvm-nm` 校验 `winsys-guest-bundle`（含 Rust 版 `libwlroots-rosetta.so`、`libmobileglues.so`、gfxstream 客体库、`libc++.so.1` 及无符号链接 ELF 转发库）；`:displaysys:stageDisplayAssets` 强制依赖 `:winsys:guestGraphics`，经 `ModuleRuntimeAssets` 打包至 `assets/mnt/files/graphics/` 并生成 `assets/mnt/manifests/graphics.json`，在容器内自动挂载至 `/mnt/asl/graphics/`。 |
| Rust（shim） | `shim/Cargo.toml`、`shim/build.gradle.kts`、`shim/CMakeLists.txt` | CMake/Corrosion 构建 `libshim.so` 进入 workers。`build.rs` 运行 `shim/tools/hosted-abi`，从 Go systrap 副本的类型信息生成共享布局常量；`check` 运行宿主 `cargo test` |
| xta64 | `xta64/build.gradle.kts`、`xta64/build.rs`、`xta64/build_script/`、`xta64/cmake/`、`xta64/tools/xta64-build` | `build.rs` 复制只读 Box64 源码、驱动其 CMakeLists 构建 `mainobj`，bindgen 从真实头文件与翻译单元生成 Rust 绑定，cbindgen 生成 Rust 导出签名头并在 Box64 的编译单元里核对；Rust 构建驱动把 Rust 静态库与 `mainobj` 按 Box64 的链接设置链接成 `boot`（Box64 的 C `main` 为进程入口；`xta64_floating_test` 只链接 Rust 转换函数）。`:xta64:payload` 生成 `boot`、Box64 配置与许可证，经 `xta64Payload` 配置交给 `:core:stageRuntimeAssets`，放入 `core/assets/files/mnt/files/xta64/`，随 APK 发布，binfmt 的 x64 入口指向它 |
| sysroot | `sysroot/build.gradle.kts` | `:sysroot:payload` 从固定的 Debian arm64 包提取一份 glibc、`ld-linux-aarch64.so.1` 与 `libgcc_s.so.1`，连同许可证与 `SHA256SUMS` 经 `sysrootPayload` 配置交给 `:core:stageRuntimeAssets`，放入 `core/assets/files/mnt/files/sysroot/`；xta64 的 `boot` 以它为解释器与 RPATH 目标，Guest 中两个组件共用这一份库 |
| UniFFI | `shim/CMakeLists.txt`、`audiosys/CMakeLists.txt` | 复用 Corrosion 选定的 Cargo 与 rustc 和工作区 `uniffi-bindgen-local`，在宿主上分别从 `libshim.so` 与 `librosetta_audio.so` 读取元数据生成 Kotlin 绑定 |
| KSP | `annotations/`、`ksp/` | 生成普通 Service 子类、进程名、索引与 manifest 片段 |
| Protobuf | `proto/` | 单一 schema 源，见 [Protobuf 生成](protobuf.md) |
| devtools | `devtools/`、`cmake/vcpkg/` | TypeScript 逻辑经 `esbuild` 打包；`:devtools:buildX64` 与 `:devtools:buildArm64` 使用 `cosmocc` 与 vcpkg（`nghttp2` 及 `cmake/vcpkg/ports/quickjs-ng` 同源提供的宿主 `qjsc` 与目标 `libqjs.a`）编译字节码并静态构建宿主 CLI 及测试 ELF，`:devtools:linkApe` 经 `apelink` 融合为单一双架构 Fat APE `devtools/build/bin/devtools` 并用 `pecheck` 校验，再由 `:devtools:stageHostAssets` 打包为 `assets/host/devtools`；同一模块的 Android 库提供 `DevToolsProvider` 与 runsc 会话 |
| assets | `core/assets/files` | 构建生成的运行资源：`mnt/mainfest.json` 清单与 `mnt/files/` 下的 `xta64/`（见 [Box64](../x64/box64.md#资源与固定版本)）与 `docker/docker-init`（`:core:dockerInit` 从固定的 `krallin/tini` GitHub Release 校验 SHA-256 并打包 `tini-static-arm64`，许可证位于 `core/src/main/assets/mnt/files/docker/licenses/tini`）；APK 打包同一目录，非 mobile 程序以 `go:embed` 读取 |

## 发布构建

| 产物 | Debug | Release |
|---|---|---|
| `libgojni.so`（gomobile） | 保留调试信息 | Go linker `-s -w` |
| `libshim.so` | Cargo dev profile（`opt-level = 2`） | Cargo release：`lto = true`、`codegen-units = 1`、`strip = "debuginfo"`；保留符号表，UniFFI 运行时要读 |

两种变体都按 arm64、API 26、`rosetta_mobile_assets` 标签和 16 KiB ELF 对齐构建。gomobile 以 `-trimpath` 构建，同一源码得到同一个 `libgojni.so`，源码不变时 jniLibs 合并与 APK 打包保持最新。CMake/Corrosion 按 Android 变体选择 Cargo profile；AGP 的 RelWithDebInfo 名称不影响 Rust 的 release 配置。

debuggable 会影响 Android 运行时和 Worker 出生成本。报告性能时必须注明 APK 变体和实际 dexopt 状态；当前已测范围见[性能结果](../results/shim.md#覆盖缺口)。16 KiB ELF 对齐不表示支持 16 KiB 宿主页，运行页大小限制见[运行指南](../guide/running.md#需要什么)。

## 生成物

生成物都由构建产生，不随源码提交（见 `.gitignore`）。core 编译所需的 Go 源码与资源统一由 `:core:generateGoSources` 产生，gomobile、`goLint` 与 `./gradlew device` 都依赖它。直接用 `go build` 编译 core 前先运行一次 `generateGoSources`。

`shim/build.rs` 经 `shim/tools/hosted-abi` 生成 systrap 共享布局。生成器只取共享结构体和执行端所用常量的声明及其依赖，按 android/arm64 做类型检查并计算布局，因此 shim 构建不等待 core 的代码生成。Rust 开始使用新的 systrap 常量时，把它加进生成器的清单。

| 路径 | 任务 | 来源与用途 |
|---|---|---|
| `core/api/` | `:core:generateGoProto` | 顶层 proto 的 Go Protobuf/gRPC 绑定 |
| `core/pkg/sentry/extensions/shim/abi_generated.go` | `:core:generateExecutionConstants` | `/dev/shim` 执行接口的尺寸、偏移与常量，由 `shim/tools/xta64-bindings go` 从契约源生成 |
| 树外 Sentry 包的 `*_state_autogen.go` | `:core:generateStateify` | checkpoint/restore 的保存代码，由 `tools/stateify` 按 gVisor `go_library` 的分组规则生成；生成器固定在 `tools/stateify/go.mod` 的分支基线 |
| `core/assets/files/` | `:core:stageRuntimeAssets` | 执行权限清单 `mnt/mainfest.json`、`mnt/files/sysroot/` 的 A64 glibc 运行库（`:sysroot:payload`）、`mnt/files/xta64/` 的 `boot` 与配置（`:xta64:payload`）、`mnt/files/docker/docker-init`（`:core:dockerInit`） |
| `app/build/generated/arcaneAssets/` | `:app:buildArcaneImage` | 内置 Arcane `linux/arm64` OCI 镜像 `rosetta/ui` 的镜像包（`ui-image.tar`）与清单（`ui-image.json`），随 APK assets 打包；tag 取 manifest 摘要前 12 位，镜像内容变了 tag 就变，App 启动时发现容器用的不是这个 tag 就导入新镜像、重建容器并删除旧镜像 |
| `devtools/build/generated/proto/` 与 `devtools/build/bin/devtools` | `:devtools:generateProto` / `:devtools:linkApe` | `:devtools` 的 TypeScript 消息类生成物与单一跨平台 Fat APE 可执行文件 |
| Cargo `OUT_DIR` 里的 `hosted_arm64.rs` | `shim/build.rs` | systrap 的 Go ABI 布局常量，由 `shim/tools/hosted-abi` 生成 |

`shim/abi/src/lib.rs` 定义 `/dev/shim` 的执行接口。shim、xta64 与绑定生成器通过 Cargo 依赖 `shim-abi`，C 头文件与 Go 常量来自同一契约。systrap 副本里的 `*_state_autogen.go` 与 sighandler 二进制是上游 go 分支的生成文件，随副本提交，不由本仓库重新生成。其余构建输出位于各模块 `build/`、Cargo `target/` 等目录；生成代码不手改。入口见[Protobuf 生成](protobuf.md)与 [shim 工具](../../shim/tools/README.md)。
