# Protobuf 生成

[文档目录](../README.md) · [构建](building.md) · [原生边界](../ipc/native-bindings.md) · [术语表](../guide/glossary.md)

Protobuf 用 schema（消息结构定义）约定跨语言数据，gRPC 用这些消息进行远程调用。协议源统一放在 `contracts/proto/`；Go、JVM、TypeScript（`host/devtools`）与 Rust（`runtime/shim`、`runtime/display`）从同一来源生成，生成物全部留在输出树，不写入源码目录。普通方法参数和 JSON 的使用范围见[原生边界](../ipc/native-bindings.md)。

```mermaid
flowchart TB
    Proto["contracts/proto/rosetta"] --> BazelGo["Bazel · //bazel/toolchains/buf + protoc-gen-go"]
    BazelGo --> Go["Go PB / gRPC（Bazel 输出树）"]
    Go --> Core["runtime/sentry（sentry / engine）"]
    Proto --> Gradle["android/proto（Android library）<br/>Protobuf Gradle plugin / protoc"]
    Gradle --> JVM["android/proto/build<br/>Java PB / gRPC Java / grpc-kotlin"]
    JVM --> AndroidConsumers["android/sys/core · android/devtools · android/sys/display"]
    Proto --> BazelTs["Bazel · //bazel/toolchains/buf + protoc-gen-ts<br/>+ SandboxOptions 描述符"]
    BazelTs --> DevTools["host/devtools · TypeScript / QuickJS Fat APE"]
    Proto --> Prost["Bazel · prost-build（使用唯一预编译 protoc）"]
    Prost --> Rust["runtime/shim · runtime/display"]
```

- **Go（`runtime/sentry`）**：Bazel 在输出树通过 `//bazel/toolchains/buf`（跨平台惰性工具链）、`protoc-gen-go` 与 `protoc-gen-go-grpc` 直接生成 Go 代码并喂给 `rules_go`，源码树零落盘。
- **JVM / Kotlin（`android/proto`）**：普通 Android library 模块，只承载生成协议与运行依赖，`srcDir` 指向 `../../contracts/proto`，产物写在 `android/proto/build/`，compileSdk/minSdk 沿用 `android/gradle.properties`。
- **TypeScript（`host/devtools`）**：Bazel 从只读 `3rdparty/gvisor` 提取 `SandboxOptions` 原始描述符，结合 `contracts/proto/` 与 `host/devtools/buf.gen.yaml` 经 `//bazel/toolchains/buf` + `protoc-gen-ts` 在输出树生成强类型静态消息类，随 TypeScript 一起由 `esbuild` 打包并编译为 QuickJS 字节码。仓库没有 `.pb.cc` 生成物。
- **Rust（`runtime/shim`、`runtime/display`）**：`build.rs` 调用 `prost-build` 并通过环境变量 `PROTOC` 消费 Bazel 提供的唯一预编译 `protoc`（仓库禁止 `protoc-bin-vendored`），生成物留在输出目录。运行时只依赖 `prost`，不将 `protoc` 放进 APK。

工具版本分别由 [MODULE.bazel](../../MODULE.bazel)、[android/gradle/libs.versions.toml](../../android/gradle/libs.versions.toml)、[Cargo.lock](../../Cargo.lock) 与 [host/devtools/pnpm-lock.yaml](../../host/devtools/pnpm-lock.yaml) 固定；本页不重复维护版本号。

## 消息与边界

| schema（位于 `contracts/proto/rosetta/`） | 消费端 / 职责 |
|---|---|
| `runsc/runsc.proto` | TypeScript（`host/devtools`）/ JVM（`android/devtools`）；RunscEdge 与宿主 CLI 的 gRPC 双向流 |
| `hosted/bindings.proto` | Go / JVM / TypeScript；Exec 参数、进程列表、ExecutorUsage、资源目录与容器状态，见 [Kotlin ↔ Go](../ipc/native-bindings.md#批量方法) |
| `hosted/trace.proto` | Go / JVM / TypeScript；gVisor seccheck 事件会话配置 |
| `hosted/executor.proto` | Go / JVM / Rust（`runtime/shim`）；[引导配置与就绪结果](../ipc/executor-bootstrap.md) |
| `display/display.proto` | Rust（`runtime/display` / `guest/graphics`）；宿主显示控制面 `SOCK_SEQPACKET` 与 `memfd` 协议 |
| `sandboxexec/proto/sandbox_options.proto`（取自 `3rdparty/gvisor` 只读描述符） | TypeScript（`host/devtools`）；`devtools runsc sandboxexec --options` 的 textproto / 二进制解析 |

gomobile 不直接暴露生成的 PB 对象；UniFFI 也不重写同字段 record。FFI 使用标准编码 bytes，业务内部使用生成类型。Binder 直接包装 PB Serializable 对象与真实 PFD；不把原进程 FD 数字当跨进程句柄。必要包装只描述传输/所有权，不复制消息字段。
