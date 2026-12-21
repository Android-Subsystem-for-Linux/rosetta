# runtime/engine 模块约定

本文件覆盖容器引擎域（`runtime/engine/go/`、`runtime/engine/kotlin/`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构设计见 [docs/subsystems/engine/overview.md](../../docs/subsystems/engine/overview.md)。

## 模块边界

- `runtime/engine` 是建在 `runtime/core` 之上的可选上层容器引擎工种域：`runtime/core` 对 `runtime/engine` 零依赖；移除 `//runtime/engine/kotlin` 与 `libasl.engine.so` 后，`BossService`、`SentryTrade`、`ExecutorTrade`、`devtools runsc` 与全部硬件/媒体外挂工种保持原行为，且 Boss 不再常驻拉起 `dockerd`。
- `runtime/engine/kotlin`（包 `com.github.asl.sys.engine`）以 `@AutoService(TradeFactory::class)` 注册常驻顶层工种 `TradeKey("engine")`（`EngineTrade`、`TradeLaunchPolicy.Persistent(EmptyArgument)`、`retainSelf = true`）与 `@BinderService` 接口 `EngineControl`；单向消费 `//runtime/core/kotlin` 的公开跨进程契约（`SentryTrade.Factory`、`SentryControl`、`SentryListener`、`ExecSessionWatcher`、`ContainerDriverRegistry`）、`//framework/{foundation/kotlin,binder/runtime,process/runtime,gobind/kotlin}`、`//contracts/parcel/{process,hosted}`、`//contracts/proto:hosted_jvm` 与同域 `:engine_gobind`，不访问 `runtime/core` 内部状态，不依赖 `//app` 或任何外挂硬件工种实现（容器销毁清理经 `ContainerDriverRegistry.onContainerRemoved` 分发，按 `splitSourceDirs` 自动刷新）。
- `runtime/engine/go`（Go `package engine`，产出独立 16 KB 对齐 `libasl.engine.so`，零 gVisor 内核/`libbinder_ndk`/`libc++_shared.so` 依赖）消费 `//framework/{decorfs,netstack}`、`//framework/foundation/go/{logcat,proctitle}`（经 `init_deps` 注入 `//framework/foundation/go/logcat/stdioinit`）、`//contracts/proto:hosted_go` 与零依赖路径常量包 `//runtime/core/go/mountspec`，承载进程内 `dockerd` + embedded `containerd` + BuildKit、扁平 L2 网桥（`internal/network`）、decorfs 镜像解层（`internal/layer`）、`@<包名>.docker` HTTP/2 `CONNECT` 隧道与 `dev.asl.*` 能力标签装配（`dev.asl.display=true` 且未设 `dev.asl.codec=false` 时仅准备 `dev.asl.codec.socket`，不覆写 `dev.asl.codec="true"`，使 `CodecDriver` 按 `AUTO` 语义在缺装 `split_codec` 时静默跳过）。

## 关键不变量

- 受 Go `c-shared` 单进程单运行时及 dockerd/containerd 进程级全局状态约束，`EngineTrade` 独占一个常驻 Employee 进程，每个 containerd task 经 `EmployeeHost.spawn` 派生独立的子 `SentryTrade` Employee，由 Boss 进程树保证 engine 死亡时子容器级联停止。
- `EngineContainerHost` 的 Go ↔ Kotlin `suspend` 回调在挂起前必须同步 `adoptFd` 并以 `try/finally` 关闭本端副本，确保取消或异常时 FD 零泄漏；与 Sentry 间共享的 Protobuf 载荷在 Kotlin 层以原始 `ByteArray` 零解包直通。
- `runtime/engine/go` 与 `runtime/display/kotlin/server`（`DisplaySockets.socketDirectory`）、`runtime/tpm/kotlin`（`TpmPaths.socketDirectory`）共用 `SHA-256(containerId)` 前 16 位十六进制短目录规则（`<dataDir>/run/{display,tpm}/<hex16>`），修改哈希或路径前缀时必须同步更新对应模块与文档。
