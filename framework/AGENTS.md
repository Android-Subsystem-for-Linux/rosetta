# framework 模块约定

本文件覆盖 `framework/` 下的跨语言与跨领域通用基础框架（`framework/foundation/{go,kotlin,rust/{core,jvm}}/`、`framework/binder/`、`framework/hilt/`、`framework/startup/`、`framework/process/`、`framework/gobind/{go,kotlin}/`、`framework/grpcjsb/{kotlin,ts}/`、`framework/decorfs/`、`framework/netstack/`、`framework/dbus/`、`framework/media/`、`framework/ndk/`），与[仓库约定](../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。外部第三方原生库封装见 [bindings/AGENTS.md](../bindings/AGENTS.md)，核心执行运行时见 [runtime/core/AGENTS.md](../runtime/core/AGENTS.md)。

## 模块边界与单向依赖

- `framework/` 只能依赖 `contracts/` 与 `bindings/`，**严禁**反向依赖 `runtime/`、`guest/`、`devtools/`、`app/` 或任何具体工种/业务配置；任何新建框架子模块都必须在架构上可被多个领域复用，不得仅为单个工种制造无职责包装层。
- 跨语言基础底座按语言收口在 `framework/foundation/{go,kotlin,rust/{core,jvm}}/`：
  - `framework/foundation/kotlin`（包 `com.github.asl.foundation`，消费同域 `framework/foundation/rust/jvm` 产出的零 Tokio 轻量原生底座 `libasl.foundation.jvm.so` 与 UniFFI 0.33 绑定 `com.github.asl.foundation.bindings`）：提供双路 `ApkServiceLoader`（合并 `META-INF/services/<fqcn>` 与 Split APK 独占 `assets/asl-services/<module>/<fqcn>`，按类名去重并暴露 `splitFingerprint`/`inMemorySplitFingerprint`/`freshPackageContext`）、通用线程安全 `SplitServiceCache<T>`（支持热路径内存指纹快查与未命中实时刷新）、通用 `SplitComponentFactory` + `ActivityOverride` SPI（按优先级与 `SplitServiceCache` 在 AMS 实例化前零反射/零硬编码分派 Split Activity）、按 `splitSourceDirs` 自动刷新的 `RuntimePermission`/`RuntimePermissionRegistry`、`KeyStoreEnvelope`、`QueuedWork`、`SystemCleaner`（API 33+ 委托系统 `SystemCleaner`，API 29–32 零独占线程协程回收）、`.sys`（`LibAndroid`/`LibBinderNdk` JNA NDK 互操作）、`.io`（`IoUtils` 与共享内存通道 `SharedReadableChannel`/`SharedWritableChannel`）及 `.uds`（Rust AF_UNIX `UnixSocket`/`UnixServerSocket`）。
  - `framework/hilt`（包 `com.github.asl.hilt`，`enable_hilt = True`）：跨 Split APK 全组件 Hilt 2.61 桥接运行时，提供 `FeatureHiltContributor` SPI、`FeatureHiltContext` / `FeatureHiltViewModelContext`、`ApplicationContextEntryPoint`（`@InstallIn(SingletonComponent::class)`）、`RetainedLifecycleEntryPoint`（`@InstallIn(ActivityComponent::class)`）以及供 `tools/hilt-bridge` ASM 改写钩子调用的 `FeatureHiltBridge`（`inject(baseComponent, target)` 与 `wrapViewModelFactory(baseFactory, owner, baseComponent)`），经 `ApkServiceLoader` 发现并随 `splitSourceDirs` 自动刷新。
  - `framework/foundation/go/{logcat,proctitle}`：Android `liblog` 写入与业务 `c-shared` stdio 重定向（`logcat/stdioinit` 经 `init_deps` 注入）、宿主进程显示名写入（`/proc/self/task/<pid>/comm` 与栈上 `argv`）。
  - `framework/foundation/rust/core`（crate `asl_foundation`，`#![forbid(unsafe_code)]`，纯 `std` 零外部依赖）：宿客共享的不中毒锁原语与扩展 trait（`lock_unpoison`/`read_unpoison`/`write_unpoison` 等）。
- `framework/ndk`（`asl_ndk_compat`）统一收口 NDK API 29 `ASurfaceControl`/`EGL`/`GLES3`/`AHardwareBuffer` `bindgen` 绑定及运行期 `dlsym` 封装的超 API 29 / 私有 NDK 符号；`framework/media`（`asl_media`）提供跨进程 `MediaImageReader`、`AhbPoolSender`/`AhbPoolReceiver`、`EglBlitter`、`RawMmap` 与 `SYNC_IOC_MERGE` 辅助；`framework/dbus`（`asl_dbus`）基于 `contracts/dbus` 提供无 `dbus-daemon` 的 P2P D-Bus 服务端底座 `P2pDbusServer`。

## 进程、工种与协程 Binder RPC（`framework/{binder,startup,process}`）

- `BossService` 是唯一 FGS，位于 `:boss`，只管理 Employee 进程树：创建、停止、父进程死亡时级联停止后代、命名顶层 Employee 的死亡记录、组件压力和常驻工种；不认识容器、Docker、runsc、DevTools 或 APK 资产。
- 组件选择只在 Kotlin 里做；Go/Rust 不理解 Employee 槽位。KSP2（`framework/process/{annotations,ksp}`）只生成 512 槽位普通 Service 子类、进程名、零反射索引与非导出 manifest 条目，不预启动进程。
- **SPI 与 DI 接入**：所有工种实现 `Trade` 与公开无参 `TradeFactory`（经密封 `TradeLaunchPolicy` 声明 `OnDemand`/`Persistent`/`SharedSingleton`），以 `@AutoService(TradeFactory::class)` 注册，由双路 `ApkServiceLoader` 发现并经 Hilt `ProcessModule` 注入为 `@Singleton TradeFactoryRegistry`（热路径按内存 `splitSourceDirs` 指纹检查，未命中或枚举 `keys()` 时按 `PackageManager` 实时刷新）；不维护中央工种枚举、创建用的 `when` 或联合参数类型。`EmployeeService` 作为 512 个 KSP 子类的基类使用 Hilt `@EntryPoint`（`EmployeeEntryPoint`）而非 `@AndroidEntryPoint`。
- **生命周期与作用域**：`BossService` 与 `EmployeeService` 继承 `androidx.lifecycle.LifecycleService`，以 `lifecycleScope` 为生命周期根；`EmployeeManager` 直接使用父 Scope 的 Job，不另建管理器 Job。`EmployeeService.terminate()` 直接 `Process.killProcess` 不触发 `onDestroy()`，所有 `Trade` 资源必须在 `Trade.close()` 中显式同步释放。
- **进程复用与认养**：允许 Employee 进程预创建、预热与复用池，池策略归框架进程管理，Android 生命周期与 AMS 绑定隔离在适配层，业务 Trade 不感知池的存在。Boss 的启动记录（`boss.db`，由 `framework/process/runtime` Room 唯一定义）是生命周期身份的权威来源；`EmployeeTree.recover()` 在解码出生参数前先经 `EmployeeStore.purgeUnknownTrades()` 清理已卸载 Split 残留的未知 `TradeKey` 行以防启动崩环；子 Employee 死亡时直接退役，仅顶层非持久化命名 Employee 保留 `DEAD` 退出码记录；认养沿进程树核对原 Binder、固定描述与出生令牌，PID/UID/令牌不作为防御同 UID 恶意代码的凭证。
- **协程 Binder RPC（`framework/binder`）**：管理链、DAO、事务、等待与跨进程 RPC 统一使用 `@BinderService` 挂起函数与协程 `Mutex`，由进程级单例 `BinderReplyRouter` 多路复用回包与双向 `TX_CANCEL`。所有产品 Binder 服务端禁止使用 `runBlocking`：阻塞/挂起/I/O 接口声明为 `suspend fun`，纯内存瞬时热路径声明为普通同步函数走 `BinderRpcStub.dispatchSync`；`runBlocking` 只允许出现在不可避开的 Android 框架同步回调（如 `ContentProvider.openFile`、`SurfaceHolder.Callback.surfaceDestroyed`）与测试中。Binder 的 UID/PID 在进入协程前同步捕获。
- **Parcel 序列化边界**：`Parcelable`（`contracts/parcel/*`）只用于 IPC，不把 Parcel 字节持久化；Employee 参数由 Factory 提供 `KSerializer`，以 `kotlinx.serialization` 存为 JSON。

## Go ↔ Kotlin 绑定运行时（`framework/gobind/{go,kotlin}`）

- 全 APK 共享唯一的 `//framework/gobind/kotlin` 纯 Kotlin JNA 运行时（`GoRuntime`、8 槽有界无锁池 `GoCallFrame`、原生字节序 `GoBufferWriter`/`GoBufferReader`、`GoException`，复用锁定 JNA `5.19.1`，提供单进程单 Go 库加载守卫 `GoRuntime.load` 并委托 `//framework/foundation/kotlin` `SystemCleaner` 回收原生句柄）与 `//framework/gobind/go`（`package gobindrt`，`sync.Pool` 帧池、`binary.NativeEndian` 编解码与 LP64 零隐性 cgo 原语）。
- 经 `//bazel/rules:gobind.bzl` 双 Action 管线与 `//tools/gobind/{go,kotlin}` 将各 Go 工种按纯 C ABI（零 `<jni.h>`）编译为独立 `.so`（受 Go `c-shared` 单进程单运行时约束，单进程终生只加载一个 Go 工种 `.so`；业务 `.so` 经 `init_deps = ["//framework/foundation/go/logcat/stdioinit"]` 重定向 stdout/stderr 与标准 `log` 至 logcat `GoLog`）。
- 导出面使用显式指令（`//gobind:export`、`//gobind:object`、`//gobind:record`、`//gobind:direct <param>`），以 `ctx context.Context` 原生表达双向可取消 `suspend` 协程；≤ 4080 B 变长载荷经 `GoCallFrame` 原地写回（零 `C.malloc`），Kotlin → Go 的 `[]byte` 在 Go 入口同步拷贝进 Go 堆，空切片严格映射为非空 `ByteArray(0)`；双向协程均遵守无条件入场契约（Go 调用 Kotlin 前先查 `ctx.Err()`，一旦调用即保证 Kotlin `CoroutineStart.UNDISPATCHED` 前段完成 `adoptFd` 与 `try/finally` 闭环），无 `error` 返回值的同步 Kotlin 回调抛异常时在 Go 侧显式 `panic` 传播，取消竞态下 Go 侧优先保留成功返回值防 FD/句柄泄漏。

## WebView gRPC 桥接框架（`framework/grpcjsb/{kotlin,ts}`）

- 以 `contracts/proto/grpcjsb/frame.proto` 定义多路复用 `ClientFrame` / `ServerFrame` 线协议，让 WebView 内 TS/JS 与 Android Kotlin 之间直接按标准 Protobuf `service` + `message` 强类型通信（零业务 JSON 包装），完整支持 Unary、Server Streaming、Client Streaming、Bidirectional Streaming、ASCII/`-bin` Metadata、错误状态码与双向取消。
- **TypeScript 端（`framework/grpcjsb/ts`）**：基于 `@protobuf-ts/runtime-rpc` 实现自定义 `GrpcJsbTransport : RpcTransport` 与共享多路复用器 `GrpcJsbHub`（由 `bootstrap_js` 打包为 `chrome74` IIFE 并随 `framework/grpcjsb/kotlin` 导出至 APK `assets/grpcjsb/bootstrap.js`），支持 `AbortSignal` 与超时取消。
- **Kotlin 端（`framework/grpcjsb/kotlin`，包 `com.github.asl.grpcjsb`）**：100% 基于公开 `io.grpc` API 实现 `GrpcJsbServer : io.grpc.Server` 与按流串行化/需求背压的 `GrpcJsbServerCall : io.grpc.ServerCall`（直接托管 `jvm_grpc_kotlin_proto_library` 生成的 `CoroutineImplBase` 服务与 `ServerInterceptor`），提供 `SplitGrpcJsbHandlerRegistry` + `GrpcJsbServiceContributor` SPI（由 `SplitServiceCache` 驱动 Split APK 热发现）与三级自适应 `AndroidWebViewGrpcJsbBridge`（WebView ≥ 116 走 `WEB_MESSAGE_LISTENER` + `ArrayBuffer` 零 Base64；82–115 走 `WEB_MESSAGE_LISTENER` Base64；74–81 降级为同源校验的 `@JavascriptInterface` + `evaluateJavascript` Base64）。

## 存储与网络底座（`framework/{decorfs,netstack}`）

- **decorfs（`framework/decorfs/`）**：零 gVisor 依赖的中立宿主文件存储与元数据引擎（`Host`/`HostFile`、256 桶锁、`AFS2`/`AFM2`、`l2s`、`Scrub` 与内化 API 29 `statx`），供 `runtime/engine/go` 与 `runtime/core/go/sentry/pkg/sentry/fsimpl/decorfs` 共用。宿主 FD 保存真实内容、inode、mode、大小和时间；稀疏 owner、guest xattr 与 l2s 计数存于与 `files/` 同级的 `decorfs/`（`state` 页 + `buckets/000..255/`，最终一致性布局，无跨步事务日志，由启动 Quick Scrub 与定期/崩溃后全量 `Scrub` 修复并回收死槽）。
- 虚拟所有权/xattr 以真实 `(dev, ino)` 关联，不含 `container_id`；跨容器 hardlink/bind/l2s 共享，容器启停与删除不清文件属性。原 inode 仍由名字、FD 或映射持有时属性继续有效；确认新 inode 创建时仅在存在旧槽或非默认 owner 时才取子桶 EX 重置。宿主绕过 decorfs 的删除重建保留同类限制，不为此增加 generation/btime 检验框架、内核通知、轮询或逐 I/O 查询。
- **netstack（`framework/netstack/`）**：零 gVisor 内核依赖的用户态虚拟网络库，`netring` 基于 `memfd` + `eventfd` 实现跨进程共享内存网卡环，`gateway` 基于 `gvisor/pkg/tcpip` 提供多网桥共享/沙箱 NAT 网关、UDP 批处理、DNS 与端口发布转发。
