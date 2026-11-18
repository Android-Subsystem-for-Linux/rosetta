# 构建

[文档目录](../README.md) · [质量检查](quality.md) · [上游测试](upstream-tests.md) · [术语表](../guide/glossary.md)

先配置工具链和子模块，再用 Gradle 构建 APK。Mac 上的 runsc 是独立的宿主命令行程序；它连接设备，不应交叉编译成 Android 可执行文件。

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| JDK | 17 及以上，须符合所用 Gradle/AGP 要求 | Gradle 运行环境，不等于各模块的 Java 字节码目标 |
| Git LFS | 当前稳定版 | 拉取 App 的 rootfs 语料与启动矢量；构建需要真实文件，不能使用 LFS 指针 |
| Android SDK / NDK | 以 [gradle.properties](../../gradle.properties) 为准 | `androidCompileSdk`、`androidTargetSdk`、`androidMinSdk` 与 `ndkVersion` 是统一来源 |
| Go | [core/go.mod](../../core/go.mod) 固定 | 构建自动编译 gomobile 与协议工具；可执行文件优先取 `local.properties` 的 `go.bin`，缺失时按构建 PATH、登录 shell 发现 |
| Rust | [rust-toolchain.toml](../../rust-toolchain.toml) 固定 | 包含所需组件与 Android/musl/guest 目标；根 [Cargo.toml](../../Cargo.toml) 是主 workspace 与锁文件。`cargo` 位置同样先取 `local.properties` 的 `cargo.bin` |
| libclang | 随系统 LLVM/Xcode 提供 | bindgen 读取 Box64 头文件与翻译单元 |
| CMake / Ninja | SDK 里的 CMake，版本为 gradle.properties 的 `cmakeVersion` | 用 SDK Manager 安装，自带 Ninja。shim 经 AGP 与 Corrosion 使用它；Gradle 把它放进 xta64 构建与 `./gradlew device` 的 PATH，Box64 的 CMakeLists 与上游 CTest 也由它执行 |
| Zig / patchelf | 构建 xta64 时需要 | Rust 经 Zig 的 clang 驱动链接 guest 程序；链接驱动用 patchelf 写入 guest 解释器与 RPATH。CI 固定 Zig 0.16.0 |
| Docker | 制备上游测试件时需要 | 须能运行 Linux ARM64 容器 |

本机工具位置与 `sdk.dir` 同层写在 `local.properties`，值必须是绝对路径：

```properties
go.bin=/opt/homebrew/bin/go
cargo.bin=/Users/<user>/.cargo/bin/cargo
```

缺省时构建按 PATH、登录 shell 依次自动发现。从 Finder 启动的 IDE 与它拉起的 daemon 继承 launchd 的最小 PATH，看不到 Homebrew 与 rustup 的目录，这时声明是唯一可靠来源。

获取源码时带上子模块:

```sh
git clone --recursive <仓库地址>
# 或在已有仓库里
git submodule update --init --recursive
git lfs install
git lfs pull
```

子模块统一放在 `third_party/`：`gvisor` 是 gVisor 分支，`corrosion` 是 CMake 的 Cargo 集成，`box64` 同时提供原版对照和新 xta64 的兼容层源码；新 xta64 只复用其 `mainobj`，不构建解释器或 dynarec，原版 Box64 仍不参与新 shim 的运行时。

## 常用命令

```sh
./gradlew :app:assembleDebug                 # 调试 APK
./gradlew :app:assembleRelease               # 发布 APK(未签名)
./gradlew qualityCheck --warning-mode fail   # 全部格式、静态检查与宿主测试，见[质量检查](quality.md)
./gradlew :shim:check --warning-mode fail    # 只跑 shim 的宿主 cargo test
./gradlew qualityFormat                      # 自动格式化
./gradlew device --args='COMMAND [flags]'    # 设备测试与诊断，见[测试](testing.md#测试层次)

# runsc CLI(在 Mac 运行，经 adb 连接指定设备)，输出 core/build/bin/runsc
./gradlew :core:buildRunsc
```

安装与设备准备见[运行指南](../guide/running.md#1-构建与安装)。`cmd package compile -m speed -f` 是请求 Android 提前编译应用字节码（dexopt）；实际编译状态受 ROM 与 debuggable 属性影响，测量时应记录状态，不假定每次请求都有同样效果。

## 构建链

```mermaid
flowchart TB
    Xta64["xta64(Rust crate + Box64 兼容层)"] --> Files[":core:buildXta64Payload<br/>core/assets/files"]
    Files --> Runtime["AGP 静态 assets"]
    Proto["proto/src/main/proto"] --> Buf["Buf + protoc-gen-go<br/>(tools/protogen)"]
    Buf --> GoApi["core/api"]
    GoApi --> Gomobile["gomobile bind<br/>core/build/gomobile/&lt;variant&gt;"]
    Proto --> JvmProto[":proto<br/>Java / gRPC Kotlin"]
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
```

| 部分 | 位置 | 说明 |
|---|---|---|
| Go 工具 | `tools/protogen`、`tools/golangci` | 独立 Go 模块固定 buf、protoc 插件与 golangci-lint 版本,不污染 `core/go.mod`;编译到 `core/build/go-tools` |
| gomobile | `:core` 的 `bind<Variant>Gomobile` | 每个变体生成一份 AAR 与源码 Jar;Java、JNI 与 consumer ProGuard 由 AGP 公开 API 接入 |
| Rust workspace | 根 `Cargo.toml`、`Cargo.lock` | 主 workspace：`shim`、`shim/abi`、shim 的生成工具、`xta64` 与 `xta64/tools/xta64-build`；`tests/bench/a64bench` 是独立客体基准，保留自己的锁与 profile。Cargo target 在仓库根 `target/`；`xta64` profile 使用 `panic = "abort"`，其余沿用 release |
| Rust（shim） | `shim/Cargo.toml`、`shim/build.gradle.kts`、`shim/CMakeLists.txt` | CMake/Corrosion 构建 `libshim.so` 进入 workers。`build.rs` 运行 `shim/tools/hosted-abi`，从 Go systrap 副本的类型信息生成共享布局常量；`check` 运行宿主 `cargo test` |
| xta64 | `xta64/build.rs`、`xta64/build_script/`、`xta64/cmake/`、`xta64/tools/xta64-build` | `build.rs` 复制只读 Box64 源码、驱动其 CMakeLists 构建 `mainobj`，bindgen 从真实头文件与翻译单元生成 Rust 绑定，cbindgen 生成 Rust 导出签名头并在 Box64 的编译单元里核对；Rust 构建驱动把 Rust 静态库与 `mainobj` 按 Box64 的链接设置链接成 `loader`（Box64 的 C `main` 为进程入口；`xta64_floating_test` 只链接 Rust 转换函数）。`:core:buildXta64Payload` 把 `loader` 与校验过 SHA-256 的 Debian glibc 运行库放进 `core/assets/files/xta64/`，随 APK 发布，binfmt 的 x64 入口指向它 |
| UniFFI | `shim/CMakeLists.txt` | 复用 Corrosion 选定的 Cargo 与 rustc，在宿主上从同一个 `libshim.so` 读取元数据生成 Kotlin 绑定 |
| KSP | `annotations/`、`ksp/` | 生成普通 Service 子类、进程名、索引与 manifest 片段 |
| Protobuf | `proto/` | 单一 schema 源,见 [Protobuf 生成](protobuf.md) |
| assets | `core/assets/files` | 构建生成的运行资源（xta64，见 [Box64](../x64/box64.md#资源与固定版本)）；APK 打包同一目录，非 mobile 程序以 `go:embed` 读取 |

## 发布构建

| 产物 | Debug | Release |
|---|---|---|
| `libgojni.so`(gomobile) | 保留调试信息 | Go linker `-s -w` |
| `libshim.so` | Cargo dev profile(`opt-level = 2`) | Cargo release:`lto = true`、`codegen-units = 1`、`strip = "debuginfo"`;保留符号表,UniFFI 运行时要读 |

两种变体都按 arm64、API 26、`rosetta_mobile_assets` 标签和 16 KiB ELF 对齐构建。CMake/Corrosion 按 Android 变体选择 Cargo profile;AGP 的 RelWithDebInfo 名称不影响 Rust 的 release 配置。

debuggable 会影响 Android 运行时和 Worker 出生成本。报告性能时必须注明 APK 变体和实际 dexopt 状态；当前已测范围见[性能结果](../results/shim.md#覆盖缺口)。16 KiB ELF 对齐不表示支持 16 KiB 宿主页，运行页大小限制见[运行指南](../guide/running.md#需要什么)。

## 生成物

生成物都由构建产生，不随源码提交（见 `.gitignore`）。core 编译所需的 Go 源码与资源统一由 `:core:generateGoSources` 产生，gomobile、`goLint` 与 `./gradlew device` 都依赖它。直接用 `go build` 编译 core 前先运行一次 `generateGoSources`。

`shim/build.rs` 经 `shim/tools/hosted-abi` 生成 systrap 共享布局。生成器按 `android/arm64` 和 `rosetta_mobile_assets` 选择源文件，从六个共享结构体与执行端使用的常量收集关联的类型、常量和 import；常量组整体保留，以保持 `iota` 与省略表达式的语义。裁剪后的声明经过严格 Go 类型检查，布局由 `types.SizesFor("gc", "arm64")` 计算；外部声明使用 `go list -export -deps` 提供的真实导出数据。当前布局依赖标准库 `structs`、gVisor 的 `hostarch` 与 `abi/linux`，shim 构建无需等待 core 的代码生成。ABI 声明缺失或非法时直接失败；完整 core 实现的编译与检查仍归 gomobile 和 `goLint`。新增常量消费者时同步更新生成器的常量入口清单。

| 路径 | 任务 | 来源与用途 |
|---|---|---|
| `core/api/` | `:core:generateGoProto` | 顶层 proto 的 Go Protobuf/gRPC 绑定 |
| `core/pkg/sentry/extensions/shim/abi_generated.go` | `:core:generateExecutionConstants` | `/dev/shim` 执行接口的尺寸、偏移与常量，由 `shim/tools/xta64-bindings go` 从契约源生成 |
| 树外 Sentry 包的 `*_state_autogen.go` | `:core:generateStateify` | checkpoint/restore 的保存代码，由 `tools/stateify` 按 gVisor `go_library` 的分组规则生成；生成器固定在 `tools/stateify/go.mod` 的分支基线 |
| `core/assets/files/` | `:core:buildXta64Payload` | xta64 loader 与 A64 glibc 运行库 |
| Cargo `OUT_DIR` 里的 `hosted_arm64.rs` | `shim/build.rs` | systrap 的 Go ABI 布局常量，由 `shim/tools/hosted-abi` 生成 |

`shim/abi/execution.rs` 是 `/dev/shim` 执行接口的契约源：`shim-abi` crate 直接以它为库根供 xta64 使用，shim 以 `include!` 使用同一文件；C 头文件与 Go 常量由它生成。systrap 副本里的 `*_state_autogen.go` 与 sighandler 二进制是上游 go 分支的生成文件，随副本提交，不由本仓库重新生成。其余构建输出位于各模块 `build/`、Cargo `target/` 等目录；生成代码不手改。入口见[Protobuf 生成](protobuf.md)与 [shim 工具](../../shim/tools/README.md)。
