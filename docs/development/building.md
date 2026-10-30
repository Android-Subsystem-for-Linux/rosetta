# 构建

[文档目录](../README.md) · [质量检查](quality.md) · [上游测试](upstream-tests.md)

## 环境

| 工具 | 版本 | 说明 |
|---|---|---|
| JDK | 17 及以上 | Gradle 与 AGP |
| Android SDK | compileSdk / targetSdk 37,minSdk 26 | `gradle.properties` 的 `androidCompileSdk`、`androidTargetSdk`、`androidMinSdk`，各模块经 `providers.gradleProperty` 读取 |
| Android NDK | 30.0.16248370 | `gradle.properties` 的 `ndkVersion` |
| Go | 1.26.3 | `core/go.mod`;gomobile 与 Protobuf 工具由构建自动编译 |
| Rust | 1.98.1 | `rust-toolchain.toml` 固定版本、组件与 `aarch64-linux-android`、`aarch64-unknown-linux-musl` 目标 |
| CMake / Ninja / Zig / patchelf | 近期版本 | 经 Corrosion 驱动 Cargo；Zig 交叉编译 x64rt 的 A64 glibc 兼容层，patchelf 设置 guest 解释器路径 |
| Docker | 任意近期版本，支持 Linux ARM64 容器 | 制备上游 syscall 测试件 |

获取源码时带上子模块:

```sh
git clone --recursive <仓库地址>
# 或在已有仓库里
git submodule update --init --recursive
```

子模块统一放在 `third_party/`：`gvisor` 是 gVisor 分支，`corrosion` 是 CMake 的 Cargo 集成，`box64` 同时提供原版对照和新 x64rt 的兼容层源码；新 x64rt 只复用其 `mainobj`，不构建解释器或 dynarec，原版 Box64 仍不参与新 shim 的运行时。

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

安装后执行一次 `adb shell cmd package compile -m speed -f com.github.rosetta.app`（dexopt）：`adb install` 安装的包处于 `run-from-apk` 状态，每个 Worker 出生时都要现场处理 dex；调试包编译后落到 `verify`，与正式安装后的状态一致。安装时机的限制见[测试](testing.md#设备规则)。

## 构建链

```mermaid
flowchart TB
    Files["core/assets/files<br/>固定预编译资源"] --> Runtime["AGP 静态 assets"]
    Proto["proto/src/main/proto"] --> Buf["Buf + protoc-gen-go<br/>(tools/protogen)"]
    Buf --> GoApi["core/api(随源码提交)"]
    GoApi --> Gomobile["gomobile bind<br/>core/build/gomobile/&lt;variant&gt;"]
    Proto --> JvmProto[":proto<br/>Java / gRPC Kotlin"]
    Proto --> Prost["执行端 build.rs<br/>prost-build"]
    Cargo["a64shim(Cargo workspace)"] --> Corrosion["CMake + Corrosion<br/>liba64shim.so"]
    Shim["shim(独立 Cargo workspace)"] --> ShimCheck[":shim:check<br/>Worker 已接入，验收中"]
    X64rt["shim/x64rt(Box64 兼容层 + gate)"] --> X64rtCheck[":shim:x64rtTest<br/>C 构建与布局一致性"]
    Proto --> Shim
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
| Rust（APK 现行） | `a64shim/Cargo.toml` | workspace 包含产品 crate `a64shim`、设备探针 `probes` 与 `tools/uniffi-bindgen`,共用一份 `Cargo.lock` 与 profile |
| Rust（shim） | `shim/Cargo.toml`、`shim/build.gradle.kts` | `settings.gradle.kts` 包含 `:shim`；`check` 运行宿主 `cargo test` 与 `tools/abi/generate.py --check`。dev profile `opt-level = 2`，release `lto = true`、`codegen-units = 1`。workers 已接入该 Android 库；正式产品验收尚未完成 |
| C（x64rt） | `shim/x64rt/tools/build.py`、`cmake/` | 复制只读 Box64 源码到构建目录，复用其 CMake 的 `mainobj`，链接 `src/gate.c` 生成动态 A64 glibc `rosetta`；`:shim:x64rtTest` 检查实际 C 构建和 bindgen 布局，`tools/build-test-input.py` 生成 Hosted 输入。已进入试验性 APK 资源与 binfmt 入口，正式切换验收尚未完成 |
| UniFFI | `a64shim/CMakeLists.txt` | 从同一个 `liba64shim.so` 读取元数据生成 Kotlin 绑定 |
| KSP | `annotations/`、`ksp/` | 生成普通 Service 子类、进程名、索引与 manifest 片段 |
| Protobuf | `proto/` | 单一 schema 源,见 [Protobuf 生成](protobuf.md) |
| assets | `core/assets/files` | 直接打包固定预编译资源（含 [Box64](../x64/box64.md#成品与固定版本)）；没有构建时资源生成 |

## 发布构建

| 产物 | Debug | Release |
|---|---|---|
| `libgojni.so`(gomobile) | 保留调试信息 | Go linker `-s -w` |
| `liba64shim.so` | Cargo dev profile(`opt-level = 2`) | Cargo release:`lto = true`、`codegen-units = 1`、`strip = "debuginfo"`;保留符号表,UniFFI 运行时要读 |

两种变体都按 arm64、API 26、`rosetta_mobile_assets` 标签和 16 KiB ELF 对齐构建。CMake/Corrosion 按 Android 变体选择 Cargo profile;AGP 的 RelWithDebInfo 名称不影响 Rust 的 release 配置。

debuggable 的 APK 里 ART 不使用 AOT 代码,每个 Worker 进程出生约慢一倍(真机 debug 约 720 ms,release 约 335 ms)。测量启动或 fork 性能时要注明用的是哪种包。真机上 dexopt 可把单个容器的启动从约 4.7 秒降到约 3.1 秒（debug 包）。

## 仓库里的生成物

只有 `core/api`(Go Protobuf 代码)随源码提交,方便普通 `go build` 直接使用;其余生成物都在各模块的 `build/` 下,由 `./gradlew clean` 清理。生成代码不手改。
