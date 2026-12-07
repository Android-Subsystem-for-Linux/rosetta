# Protobuf 生成

[文档目录](../README.md) · [构建](building.md) · [原生绑定](../subsystems/ipc/native-bindings.md) · [术语表](../guide/glossary.md)

Protobuf 用 schema（消息结构定义）约定跨语言数据，gRPC 用这些消息进行远程调用。协议源统一放在 `contracts/proto/`；Go、JVM、Python（`devtools/cli`）与 Rust（`runtime/core/shim`）全部由 Bazel 从同一来源在输出树中生成，不写入源码目录。普通方法参数和 JSON 的使用范围见[原生绑定](../subsystems/ipc/native-bindings.md)。

```mermaid
flowchart TB
    Proto["contracts/proto/rosetta"] --> BazelGo["Bazel · //bazel/toolchains/buf + protoc-gen-go"]
    BazelGo --> Go["Go PB / gRPC（Bazel 输出树）"]
    Go --> Core["runtime/core/sentry（sentry / engine）"]
    Proto --> BazelJvm["Bazel · //contracts/proto:proto_jvm<br/>唯一 protoc + protoc-gen-grpc-{java,kotlin}"]
    BazelJvm --> JVM["Java PB / gRPC Java / gRPC Kotlin（Bazel 输出树）"]
    JVM --> AndroidConsumers["runtime/core/android · devtools/android"]
    Proto --> BazelPy["Bazel · 唯一 protoc（--python_out + --pyi_out + grpclib）<br/>+ SandboxOptions 描述符"]
    BazelPy --> DevTools["devtools/cli · Cosmopolitan Python Fat APE"]
    Proto --> Prost["Bazel · prost-build（使用唯一预编译 protoc）"]
    Prost --> Rust["runtime/core/shim"]
```

- **Go（`runtime/core/sentry`）**：Bazel 在输出树通过 `//bazel/toolchains/buf`（跨平台惰性工具链）、`protoc-gen-go` 与 `protoc-gen-go-grpc` 直接生成 Go 代码并喂给 `rules_go`，源码树零落盘。
- **JVM / Kotlin（`//contracts/proto:proto_jvm`）**：`//bazel/rules:jvm_proto.bzl` 复用仓库唯一 `protoc`、gRPC Java 与 gRPC Kotlin 插件在 Bazel 输出树生成 `JavaInfo` 绑定，供 `//runtime/core/android` 与 `//devtools/android` 直接消费。
- **Python（`devtools/cli`）**：Bazel 从只读 `3rdparty/gvisor` 提取 `SandboxOptions` 原始描述符（`sandbox_options.binpb`），单次调用工作区唯一预编译 `@protobuf//:protoc` 并挂载 `grpclib.plugin.main`（`protoc-gen-grpclib_python`），同时传入 `//contracts/proto:all_protos` 与 `--descriptor_set_in`，在输出树一次性生成全部 `*_pb2.py`、`*_pb2.pyi` 与 `*_grpc.py`（产出 `RunscEdgeBase` 与 `RunscEdgeStub`），由 `cosmo_python_binary` 预编译并打入 Fat APE，类型桩供 `mypy --strict` 消费。仓库没有 `.pb.cc` 生成物。
- **Rust（`runtime/core/shim`）**：`build.rs` 调用 `prost-build` 并通过环境变量 `PROTOC` 消费 Bazel 提供的唯一预编译 `protoc`（仓库禁止 `protoc-bin-vendored`），生成物留在输出目录。运行时只依赖 `prost`，不将 `protoc` 放进 APK。

工具版本分别由 [MODULE.bazel](../../MODULE.bazel)、[bazel/toolchains/android_versions.bzl](../../bazel/toolchains/android_versions.bzl)、[Cargo.lock](../../Cargo.lock) 与 [devtools/cli/uv.lock](../../devtools/cli/uv.lock) 固定；本页不重复维护版本号。

## 消息与边界

| schema（位于 `contracts/proto/rosetta/`） | 消费端 / 职责 |
|---|---|
| `runsc/runsc.proto` | Python（`devtools/cli`）/ JVM（`devtools/android`）；RunscEdge 与宿主 CLI 的 gRPC 双向流 |
| `hosted/bindings.proto` | Go / JVM / Python；Exec 参数、进程列表、ExecutorUsage、资源目录与容器状态，见 [Kotlin ↔ Go](../subsystems/ipc/native-bindings.md#批量方法) |
| `hosted/stream.proto` | Go / JVM（独立零 gRPC 目标 `//contracts/proto:stream_proto_jvm`）；[`SharedByteStream`](../subsystems/ipc/binder.md#共享内存字节流sharedbytestream) 控制消息 |
| `hosted/trace.proto` | Go / JVM / Python；gVisor seccheck 事件会话配置 |
| `hosted/executor.proto` | Go / JVM / Rust（`runtime/core/shim`）；[Executor 引导配置与就绪结果](../subsystems/ipc/executor-channel.md#引导消息与就绪握手) |
| `sandboxexec/proto/sandbox_options.proto`（取自 `3rdparty/gvisor` 只读描述符） | Python（`devtools/cli`）；`devtools runsc sandboxexec --options` 的 textproto / 二进制解析 |

gomobile 不直接暴露生成的 PB 对象；UniFFI 也不重写同字段 record。FFI 使用标准编码 bytes，业务内部使用生成类型。Binder 直接包装 PB Serializable 对象与真实 PFD；不把原进程 FD 数字当跨进程句柄。必要包装只描述传输/所有权，不复制消息字段。
