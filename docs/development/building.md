# 构建

[文档目录](../README.md) · [质量检查](quality.md) · [上游测试](upstream-tests.md) · [术语表](../guide/glossary.md)

先配置工具链和子模块，再用 Gradle 构建 APK。Mac 上的 runsc 是独立的宿主命令行程序；它连接设备，不应交叉编译成 Android 可执行文件。

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| JDK | 17 及以上，须符合所用 Gradle/AGP 要求 | Gradle 运行环境，不等于各模块的 Java 字节码目标 |
| Android SDK / NDK | 以 [gradle.properties](../../gradle.properties) 为准 | `androidCompileSdk`、`androidTargetSdk`、`androidMinSdk` 与 `ndkVersion` 是统一来源 |
| Go | [core/go.mod](../../core/go.mod) 固定 | 构建自动编译 gomobile 与协议工具 |
| Rust | [rust-toolchain.toml](../../rust-toolchain.toml) 固定 | 包含所需组件和 Android/musl 目标 |
| CMake / Ninja | CMake 构建链所需 | 通过 Corrosion 调用 Cargo |
| Zig / patchelf | 制备 xta64 资源时需要 | 交叉编译兼容层并设置 guest ELF 解释器路径 |
| Docker | 制备上游测试件时需要 | 须能运行 Linux ARM64 容器 |

获取源码时带上子模块:

```sh
git clone --recursive <仓库地址>
# 或在已有仓库里
git submodule update --init --recursive
```

子模块统一放在 `third_party/`：`gvisor` 是 gVisor 分支，`corrosion` 是 CMake 的 Cargo 集成，`box64` 同时提供原版对照和新 xta64 的兼容层源码；新 xta64 只复用其 `mainobj`，不构建解释器或 dynarec，原版 Box64 仍不参与新 shim 的运行时。

## 常用命令

```sh
./gradlew :app:assembleDebug                 # 调试 APK
./gradlew :app:assembleRelease               # 发布 APK(未签名)
./gradlew qualityCheck --warning-mode fail   # 全部格式与静态检查（含 :shim:check）
./gradlew :shim:check --warning-mode fail    # 只检查 shim：宿主 cargo test 与 ABI 一致性
./gradlew qualityFormat                      # 自动格式化

# runsc CLI(在 Mac 运行，经 adb 连接指定设备)
(cd core && go build -o ../tests/build/runsc ./cmd/runsc)
```

安装与设备准备见[运行指南](../guide/running.md#1-构建与安装)。`cmd package compile -m speed -f` 是请求 Android 提前编译应用字节码（dexopt）；实际编译状态受 ROM 与 debuggable 属性影响，测量时应记录状态，不假定每次请求都有同样效果。

## 构建链

```mermaid
flowchart TB
    Files["core/assets/files<br/>固定预编译资源"] --> Runtime["AGP 静态 assets"]
    Proto["proto/src/main/proto"] --> Buf["Buf + protoc-gen-go<br/>(tools/protogen)"]
    Buf --> GoApi["core/api(随源码提交)"]
    GoApi --> Gomobile["gomobile bind<br/>core/build/gomobile/&lt;variant&gt;"]
    Proto --> JvmProto[":proto<br/>Java / gRPC Kotlin"]
    Proto --> Prost["执行端 build.rs<br/>prost-build"]
    Shim["shim(Cargo workspace)"] --> Corrosion["CMake + Corrosion<br/>libshim.so"]
    Shim --> ShimCheck[":shim:check<br/>宿主 cargo test 与 ABI 生成核对"]
    Xta64["shim/xta64(Box64 兼容层 + 执行入口)"] --> Xta64Check[":shim:xta64Build<br/>C 构建与状态布局断言"]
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
| Rust（shim） | `shim/Cargo.toml`、`shim/build.gradle.kts`、`shim/CMakeLists.txt` | workspace 包含产品 crate `shim`、`tools/uniffi-bindgen` 与 `tools/xta64-bindings`，共用一份 `Cargo.lock`；CMake/Corrosion 构建 `libshim.so` 进入 workers。`check` 运行宿主 `cargo test`、`tools/abi/generate.py --check` 与 `/dev/shim` Go 常量的生成核对 |
| C（xta64） | `shim/xta64/tools/build.py`、`cmake/` | 复制只读 Box64 源码到构建目录，复用其 CMake 的 `mainobj`，链接 `src/` 的执行入口生成动态链接 A64 glibc 的 `loader`；`:shim:xta64Build` 完成实际 C 构建，`x64emu_t` 与公开状态的对应由编译期静态断言检查，`tools/build-test-input.py` 生成 Hosted 输入。资源随 APK 发布，binfmt 的 x64 入口指向它 |
| UniFFI | `shim/CMakeLists.txt` | 从同一个 `libshim.so` 读取元数据生成 Kotlin 绑定 |
| KSP | `annotations/`、`ksp/` | 生成普通 Service 子类、进程名、索引与 manifest 片段 |
| Protobuf | `proto/` | 单一 schema 源,见 [Protobuf 生成](protobuf.md) |
| assets | `core/assets/files` | 直接打包固定预编译资源（含 [Box64](../x64/box64.md#资源与固定版本)）；没有构建时资源生成 |

## 发布构建

| 产物 | Debug | Release |
|---|---|---|
| `libgojni.so`(gomobile) | 保留调试信息 | Go linker `-s -w` |
| `libshim.so` | Cargo dev profile(`opt-level = 2`) | Cargo release:`lto = true`、`codegen-units = 1`、`strip = "debuginfo"`;保留符号表,UniFFI 运行时要读 |

两种变体都按 arm64、API 26、`rosetta_mobile_assets` 标签和 16 KiB ELF 对齐构建。CMake/Corrosion 按 Android 变体选择 Cargo profile;AGP 的 RelWithDebInfo 名称不影响 Rust 的 release 配置。

debuggable 会影响 Android 运行时和 Worker 出生成本。报告性能时必须注明 APK 变体和实际 dexopt 状态；当前已测范围见[性能结果](../results/shim.md#覆盖缺口)。16 KiB ELF 对齐不表示支持 16 KiB 宿主页，运行页大小限制见[运行指南](../guide/running.md#需要什么)。

## 仓库里的生成物

以下生成绑定随源码提交，修改契约后由相应工具重新生成：

| 路径 | 来源与用途 |
|---|---|
| `core/api/` | 顶层 proto 的 Go Protobuf/gRPC 绑定，供普通 `go build` 使用 |
| `shim/abi/hosted_arm64.rs` | systrap 的 Go ABI 布局常量，由 `shim/tools/abi/generate.py` 生成 |
| `core/pkg/sentry/extensions/shim/abi_generated.go` | `/dev/shim` 执行接口的尺寸、偏移与常量，由 `shim/tools/xta64-bindings go` 生成 |
| 树外 Sentry 包的 `*_state_autogen.go` | checkpoint/restore 的保存代码，由 `python3 tools/stateify/generate.py` 按 gVisor `go_library` 的分组规则生成；生成器固定在 `tools/stateify/go.mod` 的分支基线 |

`shim/abi/execution.rs` 是 `/dev/shim` 执行接口的契约源，C 头文件在构建时由它生成，不能把它误当成上述生成绑定。其余常规构建输出位于各模块 `build/`、Cargo `target/` 等构建目录；生成代码不手改。入口见[Protobuf 生成](protobuf.md)与 [shim 工具](../../shim/tools/README.md)。
