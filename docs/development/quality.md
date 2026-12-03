# 质量检查

[文档目录](../README.md) · [构建](building.md) · [测试](../testing/overview.md) · [术语表](../guide/glossary.md)

**提交前运行 `./gradlew qualityCheck --warning-mode fail`。它检查格式、静态问题并运行宿主测试；需要 Android 设备的验证不在其中，入口见[测试](../testing/overview.md#测试层次)。**

```mermaid
flowchart LR
    Source["手写源码"] --> Format["gofmt / rustfmt / ktlint / clang-format"]
    Source --> Lint["golangci-lint / Clippy / Android Lint / -Werror"]
    Lint --> Gate["qualityCheck / check"]
    Format --> Gate
    Gate --> Build["arm64 APK / 定点验证"]
```

| 语言 | 框架与覆盖 |
|---|---|
| Go | golangci-lint：govet、staticcheck、ineffassign、unused、errcheck，覆盖 Android/arm64 的 core 全部包。`tools/device` 的宿主测试（`deviceToolTest`）覆盖 baseline 的判定与比较规则；`devtoolsIntegrationTestCompile` 检查 `tests/devtools` 集成测试编译 |
| Rust | 固定工具链的 rustfmt、Clippy，警告作为错误；根 workspace 覆盖 shim、xta64 与生成工具，另有 Android/arm64 执行端与探针、arm64 宿主工具、arm64 musl 客体基准 |
| Kotlin | ktlint、Android Lint；覆盖手写 Kotlin、Gradle Kotlin DSL（含 `toolchains/`）与测试 |
| C/C++ 与 TypeScript（`:devtools`） | Android NDK 自带的 `clang-format`（`.clang-format`）、`cosmocc` 的 `-Wall -Wextra -Wpedantic -Werror`、`tsc --noEmit`（`:devtools:typecheck`，strict 模式），以及 `:devtools:testHost`（双架构 Fat APE 宿主测试套件） |

```sh
./gradlew qualityFormat                      # 自动格式化
./gradlew qualityCheck --warning-mode fail   # 完整质量门
./gradlew :devtools:check --warning-mode fail    # 只跑 devtools 的格式检查、类型检查与宿主 APE 测试（已含在 qualityCheck 中）
./gradlew :shim:check --warning-mode fail    # 只跑 shim 的宿主 cargo test（已含在 qualityCheck 中）
./gradlew check                              # 常规入口，执行同一质量门
```

工具版本由 [libs.versions.toml](../../gradle/libs.versions.toml)、[Rust 工具链](../../rust-toolchain.toml)和 [Go lint 工具模块](../../tools/golangci/go.mod)固定。

`:winsys:clippy` 在所有宿主上统一通过 `:winsys:guestSysroot` 与 `:winsys:prepareGuestToolchain` 提供的固定 Debian ARM64 sysroot、gfxstream SDK 与 NDK 内置 LLVM，以 `aarch64-unknown-linux-gnu` 检查全部四个 `winsys` crate（`winsys`、`winsys-platform`、`winsys-window`、`wlroots-rosetta`），见[窗口库构建](../graphics/winsys.md#构建与安装)。

GitHub Actions 在主分支推送、拉取请求和手动触发时运行单个 `quality` 作业：执行完整 `qualityCheck`（含 `:winsys:clippy`）、宿主测试、调试 APK（含自动交叉编译的客体图形包）和设备测试 APK 构建，并校验调试 APK 已打包全部客体图形库。

同一拉取请求有新提交时，GitHub 会取消旧检查。主分支已启动的检查会跑完，期间的多次推送只保留最新的一次排队。

GitHub 托管 runner 在构建前清理未使用的 .NET、Swift、Haskell、CodeQL、Miniconda 和 PowerShell；Android SDK 的 NDK、CMake 与平台只保留 `gradle.properties` 声明的版本，缺少的版本由 SDK 安装步骤补齐。SDK 命令行工具、构建工具和平台工具保留；Bazel、Zig、Node.js（若不足 26）、vcpkg 与 cosmocc 由 Gradle 按需自动下载并缓存，不再需要 `apt-get` 安装 Clang 18 或 `protobuf-c` 等窗口库开发包。

质量检查和宿主测试通过后，用 `cargo clean --package shim --profile dev` 清理根 Cargo 构建目录中已完成的 shim 测试产物，给 APK 原生库合并与复制留出空间。其他 Cargo 包、Go 缓存，以及 Android 原生库的独立 CMake 构建目录和已生成的 JNI 库与绑定保留。

Go 缓存键包含 core、`tests/devtools`、宿主工具与 Arcane 工作区的依赖校验文件。冷构建在两个 APK 打包完成后进一步释放 Rust、devtools、Android 和 Gradle 的中间产物，为 Go 模块及编译缓存的压缩归档留出磁盘空间。

## 例外与覆盖边界

质量规则本身在 [AGENTS.md](../../AGENTS.md#4-质量) 维护。Lint 口径由 toolchains 的约定插件统一配置：警告即错误，SDK/依赖升级提示保留为信息级报告，不自动改变目标 SDK 或工具链。

- 原版 systrap 的汇编入口、序列化钩子和特定宿主指针转换按 `.golangci.yml` 的具体规则保留；Rust 的局部例外就地写明原因，例如保持发布后节点地址稳定的 Box、dynasm 生成的寄存器转换。
- `rosetta_mobile_assets` 资源后端要求 APK 进程里的 JVM，宿主上只做编译检查，由 APK 实测覆盖。
