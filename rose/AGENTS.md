# rose 的约定

本文件是 `rose/`（宿主命令行 C++20 Fat APE）的模块规则，与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

## 定位与交付

- `rose` 是独立于 Android 进程的宿主命令行（`rose runsc` 与 `rose docker`），以 Cosmopolitan Libc（`cosmocc`）编译为单一双架构（`x86_64` + `aarch64`）Fat APE 可执行文件，输出 `rose/build/bin/rose`。
- 通过 `:rose` 的 `rosePayload` 配置向 `:core:stageHostAssets` 交付单一文件，打包为 APK 的 `assets/host/rose`（Deflate 压缩），不进入 `mnt/mainfest.json`、`go:embed` 或 guest 的 `/mnt/asl/`。
- `RoseProvider` 只服务 `/host/rose`、`/attach/<端口>/<令牌>` 与 `/help`（说明前两条路径的用法），不保留旧的按平台分目录下载路径。

## 依赖与协议

- 通用 C/C++ 能力统一由 `rose/vcpkg.json` 经仓库固定的 vcpkg Manifest 集成（`protobuf`/`abseil`、`nghttp2`、`cpp-httplib`、`nlohmann-json`、`mbedtls`、`re2`、`cli11`、`gtest`），不为已有成熟三方库的能力手写替代实现。
- 跨平台 APE 运行期适配限于无三方库覆盖的薄层：基于 `nghttp2` + `protobuf` 的 `RunscEdge.Attach` gRPC-over-h2c 服务端、运行期 `IsWindows()` 分发到 Cosmopolitan NT API（`src/platform/npipe_win_nt.c`，C11）的消息模式 Windows Named Pipe，以及 Prometheus 文本格式解析/合并。
- Protobuf schema 单源来自 `proto/src/main/proto`，`SandboxOptions` 描述符从 `3rdparty/gvisor` 只读提取；代码由 `:rose:generateProtos` 生成在 `rose/build/generated/proto/`，不手改、不提交。

## 质量与测试

- 手写 C++20 源码启用 `-Wall -Wextra -Wpedantic -Werror`（`npipe_win_nt.c` 因 Cosmopolitan `libc/nt/*` 使用 `-std=gnu11 -Wno-pedantic`），格式由根目录 `.clang-format` 与 NDK `clang-format` 门禁（`:rose:clangFormatCheck` / `:rose:clangFormat`）。
- 宿主单元测试位于 `rose/tests/`，同样链接为 Fat APE `rose/build/bin/rose-tests`，由 `:rose:test`（包含在 `qualityCheck`）直接执行；白盒 Android 回调/重试测试（`AndroidIntegrationTest`）由 `ROSE_ANDROID_DEVICE` 门控，经 `./gradlew device --args='runsc ...'` 运行。
