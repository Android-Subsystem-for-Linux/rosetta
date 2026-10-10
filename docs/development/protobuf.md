# Protobuf 生成

[文档目录](../README.md) · [构建](building.md) · [原生边界](../ipc/native-bindings.md)

**协议源统一放顶层 proto。Go、JVM、Rust 从同源 schema 生成；不手写跨语言消息镜像。RunscEdge 使用 gRPC；普通调用与 JSON 例外见[原生边界](../ipc/native-bindings.md)。**

```mermaid
flowchart TB
    Proto[顶层 proto 模块<br/>src/main/proto/rosetta] --> Buf[Buf + Go plugins]
    Buf --> Go[core/api/rosetta<br/>Go PB / gRPC 生成代码]
    Go --> Gomobile[:core Gradle 变体任务<br/>gomobile AAR / source Jar]
    Gomobile --> Android[Provider 交付<br/>Java / JNI / consumer ProGuard]
    Proto --> Gradle[:proto · Android library<br/>Protobuf Gradle plugin / protoc]
    Gradle --> JVM[proto/build<br/>Java PB / gRPC Java / grpc-kotlin]
    Go --> CLI[core/cmd/runsc]
    Go --> Bind[Go sentry / gofer / gomobile]
    JVM --> Workers[workers · RunscEdge / 角色适配]
    Proto --> Prost[a64shim 现有 build.rs<br/>prost-build / protoc-bin-vendored]
    Prost --> Rust[Cargo OUT_DIR<br/>ExecutorBootstrap / ExecutorReady]
```

`:proto` 是普通 Android library 模块，只承载生成协议与运行依赖；compileSdk/minSdk 沿用 gradle.properties。schema 使用默认 src/main/proto，产物使用默认 proto/build；Protobuf 插件负责标准生成源码与任务接入，不手工注册 IDE 目录。Buf 的输入根同为 src/main/proto，构建副本不在输入范围内。Go 输出 core/api 并随源码提交，普通 Go 编译可直接消费。生成代码不手改，不生成旧 spawn/registry/rendezvous/worker 协议。

`:core` 通过普通 Gradle 任务构建锁定的 Go 工具、执行 Buf，再按变体调用上游 gomobile；工具二进制位于 core/build/go-tools，产物位于 core/build/gomobile/<variant>，均由 clean 清理。Go 缓存、GOPATH 和临时目录继承调用环境及 Go 默认配置。Java、JNI 和 consumer ProGuard 从生产任务的 Provider 获取输入，Java/JNI 使用 AGP 公开生成源码 API 接入。发布参数见[发布构建](building.md#发布构建)。

每次构建调用 Go/gomobile，由 Go 模块解析源码依赖并复用编译缓存；Gradle 只管理命令顺序及 Android 产物交付，不另行扫描 Go/gVisor 源码或判断是否跳过 Go 构建。

版本固定：gRPC Java 1.83.1、grpc-kotlin 1.4.3、protobuf Java/protoc 4.28.3、Protobuf Gradle plugin 0.10.0；Go gRPC 1.81.0、protobuf/protoc-gen-go 1.36.11、protoc-gen-go-grpc 1.6.2、Buf 1.72.0；Rust prost/prost-build 0.14.4、protoc-bin-vendored 3.2.0。依赖若与现有工具链确有冲突，先报告具体冲突与最小调整，不借此升级其他依赖。

## 消息与边界

| schema | 消费端 / 职责 |
|---|---|
| runsc/v1/runsc.proto | Go / JVM；RunscEdge 与 CLI 的 gRPC 双向流 |
| hosted/bindings.proto | Go / JVM；Exec、挂载批次、ExecutorUsage |
| hosted/executor.proto | Go / JVM / Rust；[引导配置与就绪结果](../ipc/executor-bootstrap.md) |

Rust 仅生成 executor.proto：现有 build.rs 调用 prost-build，以 protoc-bin-vendored 提供当前主机编译器，输出 Cargo OUT_DIR。运行时使用 prost，不将 protoc 或生成工具放进 APK。Rust 纯宿主译码构建不依赖 Android 引导消息。Gradle、CMake、KSP 与产物目录保持现有接入，不额外扫描生成目录或手工登记 IDE 源码。

gomobile 不直接暴露生成的 PB 对象；UniFFI 也不重写同字段 record。FFI 使用标准编码 bytes，业务内部使用生成类型。Binder 直接包装 PB Serializable 对象与真实 PFD；不把原进程 FD 数字当跨进程句柄。必要包装只描述传输/所有权，不复制消息字段。
