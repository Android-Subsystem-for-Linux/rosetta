# Protobuf 生成

[文档目录](../README.md) · [构建](building.md) · [原生边界](../ipc/native-bindings.md) · [术语表](../guide/glossary.md)

Protobuf 用 schema（消息结构定义）约定跨语言数据，gRPC 用这些消息进行远程调用。协议源统一放在顶层 `proto/`；Go、JVM、TypeScript（`:devtools`）与 Rust 从同一来源生成。普通方法参数和 JSON 的使用范围见[原生边界](../ipc/native-bindings.md)。

```mermaid
flowchart TB
    Proto["顶层 proto 模块<br/>src/main/proto/rosetta"] --> Buf["Buf / Go plugins"]
    Buf --> Go["core/api/rosetta<br/>Go PB / gRPC"]
    Go --> Core["sentry / engine"]
    Proto --> Gradle[":proto · Android library<br/>Protobuf Gradle plugin / protoc"]
    Gradle --> JVM["proto/build<br/>Java PB / gRPC Java / grpc-kotlin"]
    JVM --> Workers["workers · 角色 / AIDL<br/>DevToolsProvider 会话"]
    Proto --> ProtocTs[":devtools:generateProto<br/>@bufbuild/buf + protoc-gen-ts<br/>+ SandboxOptions 描述符"]
    ProtocTs --> DevTools["devtools · TypeScript / QuickJS Fat APE CLI"]
    Proto --> Prost["执行端 build.rs<br/>prost-build / protoc-bin-vendored"]
    Prost --> Rust["Cargo OUT_DIR<br/>ExecutorBootstrap / ExecutorReady"]
    Rust --> Shim["shim"]
```

`:proto` 是普通 Android library 模块，只承载生成协议与运行依赖；compileSdk/minSdk 沿用 gradle.properties。

`:devtools` 的 TypeScript 消息类完全由 JS/Node 生态生成：`devtools/package.json` 固定 `@bufbuild/buf` 与 `@protobuf-ts/plugin`，`devtools/scripts/gen-proto.mjs` 从 `3rdparty/gvisor` 的 Go 生成物提取 `SandboxOptions` 原始描述符写入 `build/tmp/sandbox_options.binpb`，再按 `devtools/buf.gen.yaml` 一次调用 `buf generate` 经 `protoc-gen-ts`（`ts_nocheck,force_disable_services`）输出到 `devtools/build/generated/proto`，随 TypeScript 一起打包为字节码嵌入 Fat APE；生成物只作产物、不参与类型门禁，可直接运行 `pnpm run proto` 或由 `:devtools:generateProto` 触发。schema 使用默认 src/main/proto，产物使用默认 proto/build；Protobuf 插件负责标准生成源码与任务接入，不手工注册 IDE 目录。Buf 的输入根同为 src/main/proto，构建副本不在输入范围内。Go 输出到 core/api，由 `:core:generateGoProto` 生成，不随源码提交；直接用 `go build` 前先运行一次 `:core:generateGoSources`，见[生成物](building.md#生成物)。生成代码不手改。

`:core` 通过普通 Gradle 任务构建锁定的 Go 工具、执行 Buf，再按变体调用上游 gomobile；工具二进制位于 core/build/go-tools，产物位于 core/build/gomobile/<variant>，均由 clean 清理。Go 缓存、GOPATH 和临时目录继承调用环境及 Go 默认配置。Java、JNI 和 consumer ProGuard 从生产任务的 Provider 获取输入，Java/JNI 使用 AGP 公开生成源码 API 接入。发布参数见[发布构建](building.md#发布构建)。

每次构建调用 Go/gomobile，由 Go 模块解析源码依赖并复用编译缓存；Gradle 只管理命令顺序及 Android 产物交付，不另行扫描 Go/gVisor 源码或判断是否跳过 Go 构建。

工具版本分别由 [Gradle 版本目录](../../gradle/libs.versions.toml)、[Go 协议工具模块](../../tools/protogen/go.mod)、[core/go.mod](../../core/go.mod)和 [shim/Cargo.toml](../../shim/Cargo.toml)固定；本页不重复维护版本号。

## 消息与边界

| schema | 消费端 / 职责 |
|---|---|
| runsc/runsc.proto | TypeScript（`:devtools`）/ JVM；RunscEdge 与宿主 CLI 的 gRPC 双向流 |
| hosted/bindings.proto | Go / JVM / TypeScript（`:devtools`）；Exec 参数、进程列表、ExecutorUsage、资源目录与容器状态，见 [Kotlin ↔ Go](../ipc/native-bindings.md#批量方法) |
| hosted/trace.proto | Go / JVM / TypeScript（`:devtools`）；gVisor seccheck 事件会话配置 |
| hosted/executor.proto | Go / JVM / Rust；[引导配置与就绪结果](../ipc/executor-bootstrap.md) |
| `sandboxexec/proto/sandbox_options.proto`（取自 `3rdparty/gvisor` 只读描述符） | TypeScript（`:devtools`）；`devtools runsc sandboxexec --options` 的 textproto / 二进制解析 |

Rust 仅生成 executor.proto：执行端的 build.rs 调用 prost-build，以 protoc-bin-vendored 提供当前主机编译器，输出 Cargo OUT_DIR。运行时使用 prost，不将 protoc 或生成工具放进 APK。Rust 纯宿主译码构建不依赖 Android 引导消息。Gradle、CMake、KSP 与产物目录保持现有接入，不额外扫描生成目录或手工登记 IDE 源码。

gomobile 不直接暴露生成的 PB 对象；UniFFI 也不重写同字段 record。FFI 使用标准编码 bytes，业务内部使用生成类型。Binder 直接包装 PB Serializable 对象与真实 PFD；不把原进程 FD 数字当跨进程句柄。必要包装只描述传输/所有权，不复制消息字段。
