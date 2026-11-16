# 代码结构与质量检查

[文档目录](../README.md) · [术语表](../guide/glossary.md)

提交前运行 `./gradlew qualityCheck --warning-mode fail`。它检查格式、静态问题与宿主测试；需要 Android 设备的验证另行运行。

```mermaid
flowchart LR
    Source["手写源码"] --> Format["gofmt / rustfmt / ktlint"]
    Source --> Lint["golangci-lint / Clippy / detekt / Android Lint"]
    Lint --> Gate["qualityCheck / check"]
    Format --> Gate
    Gate --> Build["arm64 APK / 定点验证"]
```

| 语言 | 框架与覆盖 |
|---|---|
| Go | golangci-lint：govet、staticcheck、ineffassign、unused、errcheck；Android/arm64 的 core 全部包 |
| Rust | 固定工具链的 rustfmt、Clippy，警告作为错误；根 workspace 覆盖 shim、xta64 与生成工具，另有 Android/arm64 执行端与探针、arm64 宿主工具、arm64 musl 客体基准 |
| Kotlin | ktlint、detekt、Android Lint；手写 Kotlin、Gradle Kotlin DSL、测试 |

每个 `.kt` 一个同名顶层类型；专用实现类型和函数保留在所属类内。`ci/lint-rules` 通过 detekt 的 Kotlin 语法树执行结构规则，仅用于构建，不进入 APK。工具版本由 [libs.versions.toml](../../gradle/libs.versions.toml)、[Rust 工具链](../../rust-toolchain.toml)和 [Go lint 工具模块](../../tools/golangci/go.mod)固定。

ktlint 检查格式；detekt 检查结构；Android Lint 通过 UAST 解析 API 调用。协程 `delay`、`withTimeout`、`withTimeoutOrNull` 统一使用 `kotlin.time.Duration`，`ci/lint-rules` 的 `LegacyCoroutineDuration` 规则识别实际调用的 Long 重载，覆盖所有 Android 模块及测试。该模块的测试资源验证旧重载会被拒绝、Duration 重载及其他同名函数不误报；规则与测试资源不进入产品 APK。

```sh
./gradlew qualityFormat
./gradlew qualityCheck --warning-mode fail
# 只检查 shim：宿主 cargo test 与 hosted ABI 一致性（已含在 qualityCheck 中）
./gradlew :shim:check --warning-mode fail
# 只构建 xta64 loader（已含在 qualityCheck 中）
./gradlew :xta64:check --warning-mode fail
# 常规入口也执行同一质量门
./gradlew check
```

需要 Android 设备的测试不在 `qualityCheck` 里，入口见[测试](testing.md#测试层次)。shim 的设备测试见 [shim/tools](../../shim/tools/README.md)。

Go 用 `ci/checks/go-device-tests.sh` 交叉编译并逐个在设备上运行;boot/decorfs 包里创建宿主特殊节点的测试需要 userdebug root,在 userdebug 设备上加 `GO_TEST_ROOT=1`。`rosetta_mobile_assets` 资源后端要求 APK 进程里的 JVM,只做编译检查，由 APK 实测覆盖。

Kotlin 源码与 Gradle Kotlin DSL 的编译警告作为错误；Android API、资源、并发、代码问题必须修复。SDK/依赖升级提示保留为信息级报告，不自动改变目标 SDK 或工具链。生成代码与 third_party 不格式化、不修改；原版 systrap 的汇编入口、序列化钩子和特定宿主指针转换按 `.golangci.yml` 的具体规则保留。Rust 局部例外写明原因，例如保持发布后节点地址稳定的 Box、dynasm 生成的寄存器转换。
