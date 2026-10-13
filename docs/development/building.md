# 构建

[文档目录](../README.md) · [质量检查](quality.md) · [上游测试](upstream-tests.md)

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| JDK | 17 及以上 | Gradle 与 AGP |
| Android SDK | compileSdk / targetSdk 37,minSdk 26 | 在 `gradle.properties` 集中声明 |
| Android NDK | 30.0.16248370 | `gradle.properties` 的 `ndkVersion` |
| Go | 1.26.3 | `core/go.mod`;gomobile 与 Protobuf 工具由构建自动编译 |
| Rust | 1.98.1 | `rust-toolchain.toml` 固定版本、组件与 `aarch64-linux-android`、`aarch64-unknown-linux-musl` 目标 |
| CMake | 3.22 及以上 | 经 Corrosion 驱动 Cargo |
| Docker | 任意近期版本，支持 Linux ARM64 容器 | 构建官方 Box64 与上游 syscall 测试件 |

获取源码时带上子模块:

```sh
git clone --recursive <仓库地址>
# 或在已有仓库里
git submodule update --init --recursive
```

`third_party/gvisor` 是 gVisor 分支,`third_party/corrosion` 是 CMake 的 Cargo 集成，`third_party/box64` 固定官方 Box64 原始源码。

## 常用命令

```sh
./gradlew :app:assembleDebug                 # 调试 APK
./gradlew :app:assembleRelease               # 发布 APK(未签名)
./gradlew qualityCheck --warning-mode fail   # 全部格式与静态检查
./gradlew qualityFormat                      # 自动格式化

# runsc CLI(在 adb shell 里运行)
(cd core && GOOS=android GOARCH=arm64 CGO_ENABLED=0 go build -o ../tests/build/runsc ./cmd/runsc)
```

安装后执行一次 `adb shell cmd package compile -m speed -f com.github.rosetta.app`,让 Worker 进程不必在出生时现场处理 dex。正在运行容器时不要 `installDebug`:包管理器会重启应用,所有容器随之终止。

## 构建链

```mermaid
flowchart TB
    Box64["官方 Box64 子模块"] --> BoxBuild["Linux ARM64 / 上游 CMake<br/>Release Box64"]
    Files["core/assets/files"] --> Runtime[":core:buildRuntimeAssets<br/>core/build/generated/runtime-assets"]
    BoxBuild --> Runtime
    Proto["proto/src/main/proto"] --> Buf["Buf + protoc-gen-go<br/>(tools/protogen)"]
    Buf --> GoApi["core/api(随源码提交)"]
    GoApi --> Gomobile["gomobile bind<br/>core/build/gomobile/&lt;variant&gt;"]
    Proto --> JvmProto[":proto<br/>Java / gRPC Kotlin"]
    Proto --> Prost["a64shim build.rs<br/>prost-build"]
    Cargo["a64shim(Cargo workspace)"] --> Corrosion["CMake + Corrosion<br/>liba64shim.so"]
    Prost --> Cargo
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
| Rust | `a64shim/Cargo.toml` | workspace 包含产品 crate `a64shim`、设备探针 `probes` 与 `tools/uniffi-bindgen`,共用一份 `Cargo.lock` 与 profile |
| UniFFI | `a64shim/CMakeLists.txt` | 从同一个 `liba64shim.so` 读取元数据生成 Kotlin 绑定 |
| KSP | `annotations/`、`ksp/` | 生成普通 Service 子类、进程名、索引与 manifest 片段 |
| Protobuf | `proto/` | 单一 schema 源,见 [Protobuf 生成](protobuf.md) |
| Box64 / assets | `:core:buildRuntimeAssets` | Docker 内构建官方 Linux ARM64 Box64；源码副本与 CMake 产物在 `core/build/box64`，完整 APK 资源在 `core/build/generated/runtime-assets`，通过 AGP 生成资源 API 接入 |

## 发布构建

| 产物 | Debug | Release |
|---|---|---|
| `libgojni.so`(gomobile) | 保留调试信息 | Go linker `-s -w` |
| `liba64shim.so` | Cargo dev profile(`opt-level = 2`) | Cargo release:`lto = true`、`codegen-units = 1`、`strip = "debuginfo"`;保留符号表,UniFFI 运行时要读 |

两种变体都按 arm64、API 26、`rosetta_mobile_assets` 标签和 16 KiB ELF 对齐构建。CMake/Corrosion 按 Android 变体选择 Cargo profile;AGP 的 RelWithDebInfo 名称不影响 Rust 的 release 配置。

Box64 是 guest Linux 程序，使用官方通用 ARM64 Release 构建，不使用 Android NDK/bionic；两种 APK 变体共用同一资源任务。[官方 Box64 构建](../dbt/box64-source.md)记录原版源码、运行库与装载契约。首次构建需要 Docker 拉取固定基础镜像并安装构建工具，后续复用镜像与增量产物。

debuggable 的 APK 里 ART 不使用 AOT 代码,每个 Worker 进程出生约慢一倍(真机 debug 约 720 ms,release 约 335 ms)。测量启动或 fork 性能时要注明用的是哪种包。

## 仓库里的生成物

只有 `core/api`(Go Protobuf 代码)随源码提交,方便普通 `go build` 直接使用;其余生成物都在各模块的 `build/` 下,由 `./gradlew clean` 清理。生成代码不手改。
