# runtime/engine 模块约定

本文件覆盖容器引擎域（`runtime/engine/go/`、`runtime/engine/kotlin/`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构设计见 [docs/subsystems/engine/overview.md](../../docs/subsystems/engine/overview.md)。

## 模块边界

- `runtime/engine` 是与 `runtime/sentry`、`runtime/executor` 及外设域平级的可选容器引擎域：全部 `runtime/*` 域双向零依赖；移除 `//runtime/engine/kotlin` 与 `libasl.engine.so` 后，`SupervisorService`、`SentryService`、`ExecutorService`、`devtools runsc` 与全部硬件/媒体外挂服务保持原行为，且 Supervisor 不再常驻拉起 `dockerd`。
- `runtime/engine/kotlin`（包 `com.github.asl.sys.engine`）拆出纯接口契约目标 `//runtime/engine/kotlin:api`（仅 `EngineControl.kt` + `//framework/binder/ksp`，零 `:engine_gobind` 依赖，供 `app/base` 与 Hilt 3-pass 并行编译），主目标 `:engine` 导出 `:api` 并以 `@AutoService(EmployeeFactory::class)` 注册常驻顶层服务 `EmployeeType("engine")`（`EngineService`、`EmployeeLaunchPolicy.Persistent(EmptyArgument)`、`retainSelf = true`）；单向消费 `//framework/container/kotlin:{driver,control}`（`SentryControl`、`SentryListener`、`ExecSessionWatcher`、`ContainerDriverRegistry`；经 `factories.get(EmployeeType("sentry"))` 发现 Sentry 服务）、`//framework/{foundation/kotlin,binder/runtime,process/api,gobind/kotlin}`、`//contracts/parcel/{process,hosted}`、`//contracts/proto:hosted_jvm` 与同域 `:engine_gobind`，**零 `runtime/*` 兄弟模块依赖**，不依赖 `//app` 或任何外挂硬件服务实现（容器销毁清理经 `ContainerDriverRegistry.onContainerRemoved` 分发，按 `splitSourceDirs` 自动刷新）。
- `runtime/engine/go`（Go `package engine`，产出独立 16 KB 对齐 `libasl.engine.so`，零 gVisor 内核/`libbinder_ndk`/`libc++_shared.so` 依赖）消费 `//framework/{decorfs,netstack}`、`//framework/container/go/mountspec`、`//framework/foundation/go/{logcat,proctitle}`（经 `init_deps` 注入 `//framework/foundation/go/logcat/stdioinit`）与 `//contracts/proto:hosted_go`，承载进程内 `dockerd` + embedded `containerd` + BuildKit、扁平 L2 网桥（`internal/network`）、decorfs 镜像解层（`internal/layer`）、`@<包名>.docker` HTTP/2 `CONNECT` 隧道与 `dev.asl.*` 能力标签装配（含 `dev.asl.fonts` 与 `dev.asl.ca-certs` 合法性校验；`dev.asl.graphics=true` 且未设 `dev.asl.codec=false` 时仅准备 `dev.asl.codec.socket`，不覆写 `dev.asl.codec="true"`，使 `CodecDriver` 按 `AUTO` 语义在缺装 `split_codec` 时静默跳过）。
- 引擎启动期 CA 同步：`EngineService` 首次启动 `dockerd` 前于 `Dispatchers.IO` 单次读取 `AndroidCaCertStore().loadPemBundle()`（失败记录警告回退空字节）并传入 `engine.Start`，Go 侧在 `<root>/run/ca-certificates.crt` 以 `0600` 原子落盘并同时设置 `SSL_CERT_FILE` 与不存在的 `SSL_CERT_DIR`（防 Go `crypto/x509` 回扫 `/system/etc/security/cacerts` 重新加载已停用系统 CA）；因 `x509.SystemCertPool` 按 `sync.Once` 进程级缓存，运行期变更宿主信任库需重启引擎生效。

## 关键不变量

- 受 Go `c-shared` 单进程单运行时及 dockerd/containerd 进程级全局状态约束，`EngineService` 独占一个常驻 Employee 进程，每个 containerd task 经 `EmployeeHost.spawn` 派生独立的子 `SentryService` Employee，由 Supervisor 进程树保证 engine 死亡时子容器级联停止。
- `EngineContainerHost` 的 Go ↔ Kotlin `suspend` 回调在挂起前必须同步 `adoptFd` 并以 `try/finally` 关闭本端副本，确保取消或异常时 FD 零泄漏；与 Sentry 间共享的 Protobuf 载荷在 Kotlin 层以原始 `ByteArray` 零解包直通。
- `runtime/engine/go` 与 `runtime/graphics/kotlin/server`（`GraphicsSockets.socketDirectory`）、`runtime/tpm/kotlin`（`TpmPaths.socketDirectory`）、`runtime/inference/kotlin/core`（`InferencePaths.kt`）共用 `SHA-256(containerId)` 前 16 位十六进制短目录规则（`<dataDir>/run/{graphics,tpm,inference}/<hex16>`），修改哈希或路径前缀时必须同步更新对应模块与文档。
