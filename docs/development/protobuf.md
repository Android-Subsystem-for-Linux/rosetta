# Protobuf 生成与实施范围

[文档目录](../README.md) · [统一 review 入口](../architecture/overview.md)

**所有协议源放顶层 proto；Go 与 JVM 从同一文件生成。RunscBridge 使用 gRPC；原生调用按[直接类型 / 批量 PB / JSON 例外](../ipc/native-bindings.md)划分。**

```mermaid
flowchart TB
    Proto[顶层 proto 模块<br/>src/main/proto/rosetta<br/>runsc/v1/runsc.proto / hosted/bindings.proto] --> Buf[Buf + Go plugins]
    Buf --> Go[core/api/rosetta<br/>Go PB / gRPC 生成代码]
    Go --> Gomobile[:core Gradle 变体任务<br/>gomobile AAR / source Jar]
    Gomobile --> Android[Provider 交付<br/>Java / JNI / consumer ProGuard]
    Proto --> Gradle[:proto · Android library<br/>Protobuf Gradle plugin / protoc]
    Gradle --> JVM[proto/build<br/>Java PB / gRPC Java / grpc-kotlin]
    Go --> CLI[core/cmd/runsc]
    Go --> Bind[Go sentry / gofer / gomobile]
    JVM --> Workers[workers · RunscBridge / 角色适配]
```

`:proto` 是普通 Android library 模块，只承载生成协议与运行依赖；compileSdk/minSdk 沿用 gradle.properties。schema 使用默认 src/main/proto，产物使用默认 proto/build；Protobuf 插件负责标准生成源码与任务接入，不手工注册 IDE 目录。Buf 的输入根同为 src/main/proto，构建副本不在输入范围内。Go 输出 core/api 并随源码提交，普通 Go 编译可直接消费。生成代码不手改，不生成旧 spawn/registry/rendezvous/worker 协议。

`:core` 通过普通 Gradle 任务构建锁定的 Go 工具、执行 Buf，再按变体调用上游 gomobile；工具二进制位于 core/build/go-tools，产物位于 core/build/gomobile/<variant>，均由 clean 清理。Go 缓存、GOPATH 和临时目录继承调用环境及 Go 默认配置。Java、JNI 和 consumer ProGuard 从生产任务的 Provider 获取输入，Java/JNI 使用 AGP 公开生成源码 API 接入。发布参数见[原生发布构建](delivery.md#原生发布构建)。

每次构建调用 Go/gomobile，由 Go 模块解析源码依赖并复用编译缓存；Gradle 只管理命令顺序及 Android 产物交付，不另行扫描 Go/gVisor 源码或判断是否跳过 Go 构建。

版本使用历史已接入的锁定值：gRPC Java 1.83.1、grpc-kotlin 1.4.3、protobuf Java/protoc 4.28.3、Protobuf Gradle plugin 0.10.0；Go gRPC 1.81.0、protobuf/protoc-gen-go 1.36.11、protoc-gen-go-grpc 1.6.2、Buf 1.72.0。codegen/runtime 共用各自版本引用；依赖若与现有工具链确有冲突，先报告具体冲突与最小调整，不借此升级其他依赖。

## 明确修改范围

下表是这次恢复所需的全部产品修改范围；review 前只修改文档。

| 模块 / 文件 | 必要变化 |
|---|---|
| proto/build.gradle.kts、proto/buf.yaml、顶层 buf.gen.yaml、上述两份 .proto | 恢复独立模块、单源 schema 与 Go/JVM 生成 |
| settings.gradle.kts、build.gradle.kts、gradle/libs.versions.toml | 登记 :proto、插件与固定依赖；qualityCheck 纳入 :proto lint/编译 |
| workers/build.gradle.kts | 依赖 :proto 与 gRPC OkHttp；保留现有 KSP、kapt/SPI 与 manifest 生成配置 |
| core/build.gradle.kts、core/go.mod、core/go.sum、core/api/rosetta 生成物 | 固定 Go 生成工具和运行依赖；Gradle 的 PB 生成先于 gomobile；CLI 使用同源生成物 |
| core/cmd/runsc/main.go、workers/.../RunscBridge.kt | 自定义帧替换为[双向 gRPC](../ipc/runsc-grpc.md)，沿用 Supervisor 门铃与命令 API |
| core/bind/roles_android_arm64.go、workers/.../SentryRole.kt | Boot 直接参数；State 快照；Exec/ExecutorUsage 批量消息 |
| core/pkg/roles/{sentry,gofer}/server_android_arm64.go、core/pkg/hosted/proxy/proxy.go、core/pkg/hosted/host/host.go | 挂载批量 PB、直接状态类型与必要转换；删除边界 JSON 结构/标签 |
| workers/.../SentryHostBinderAdapter.kt、GoferRole.kt | 请求 bytes 原样转交；仅适配同进程 FD transport |
| workers 的 IGofer.aidl、MountSpec/MountResult Parcelable/AIDL、替换它们的 MountDelivery | Binder 元数据直接使用原 MountBatchMetadata PB 类型；真实 FD 保持 PFD；Go 边界保留批量 PB 编码 |
| 上述接口的现有 Go/Android 测试与必要定点夹具 | 更新契约；验证消息、FD 所有权、stdio 和取消语义 |
| 架构、模块、IPC、管理、交付、验收与文档索引 | 维护同一目标契约，不保留重复旧协议说明 |

本次不改 KSP 生成机制、AutoService 打包、Role 框架、Room 表/参数持久化、资源供给、安全策略、systrap、LISAFS、native D-Bus/cache 或 Rust/UniFFI 接口。若实际实现需要表外范围，先报告具体文件、原因与最小方案，取得确认再改。

## 实施与验收

```mermaid
flowchart LR
    Review[用户 review] --> Generate[恢复顶层 proto 与 Go/JVM 生成]
    Generate --> GRPC[RunscBridge / CLI gRPC]
    GRPC --> Types[Boot / State 直接类型]
    Types --> Batch[Exec / Mounts / Usage 批量 PB]
    Batch --> Clean[清理旧帧与多余 JSON / 冷生成 / qualityCheck]
    Clean --> Product[真实 arm64 APK 定点 / 提交]
```

先完成生成与编译检查，再替换调用端；最终产物不保留轻量帧或 JSON/PB 双协议 fallback。删除 Boot JSON 外壳、State JSON 返回、临时 exec Process JSON、挂载 JSON 及镜像 DTO、ExecutorUsage JSON；保留 OCI、数据库和 CLI 文本例外。

定点覆盖 token 验证后才占会话、argv 空参数、空输入 EOF、二进制 stdio/大输出背压、退出排空、错误与断连取消；PB 批次顺序、空 usage、无效消息与 FD 部分交接失败。真实 APK 验证启动、exec、挂载与认养，比较冷启动/往返延迟、批量 FFI 次数、PSS 与 FD；不把协议换成 PB 当作性能收益证据。

执行 `./gradlew qualityCheck --warning-mode fail`，核对冷生成无源码目录污染、同源 Go/JVM 互通与必要生成差分。APK 定点验证卸载重装、绑定同一 arm64 产物；baseline 由后续[统一验收](validation.md)安排，不作为每轮协议改造的提交条件。不恢复旧独立 RunscEdgeService/Gateway 或进程管理协议。
