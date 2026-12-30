# runtime/engine 模块约定

本文件覆盖可选容器引擎域 `runtime/engine/{go,kotlin}/`，与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构设计见 [docs/subsystems/engine/overview.md](../../docs/subsystems/engine/overview.md)。

## 模块边界

- 与其余 `runtime/*` 域双向零依赖：移除 `//runtime/engine/...` 后，`SupervisorService`、`SentryService`、`ExecutorService`、`devtools runsc` 与全部硬件扩展均保持原行为。
- `runtime/engine/kotlin` 拆为两个平级子包：`api/`（纯 `EngineControl` 契约，零 `:engine_gobind` 依赖，供 `app/base` 并行编译）与 `core/`（`EngineService`：`Persistent`、`retainSelf = true`，覆写 `enableDumpable = true` 允许 Release 读 `/proc/self/auxv`）。
- `runtime/engine/go` 产出独立 `libasl.engine.so`，**零 gVisor 内核、`libbinder_ndk` 与 `libc++_shared.so` 依赖**，承载 `dockerd` + embedded `containerd` + BuildKit、扁平 L2 网桥、decorfs 解层与 `@<包名>.docker` HTTP/2 `CONNECT` 隧道。

## 关键不变量

- **单进程单运行时与进程树**：`EngineService` 独占一个常驻 Employee；每个 containerd task 派生独立子 `SentryService`，依赖 Supervisor 进程树保证 engine 死亡时子容器级联停止。
- **启动期 CA 快照**：首次启动 `dockerd` 前单次读取 `AndroidCaCertStore().loadPemBundle()`，Go 侧 `0600` 原子写入 `<root>/run/ca-certificates.crt` 并同时设 `SSL_CERT_FILE` 与不存在的 `SSL_CERT_DIR`（防 Go `crypto/x509` 回扫已停用系统 CA）；运行期变更宿主信任库需重启引擎生效。
- **单源 `dev.asl.*` 与 `codec` 自动联动**：注解键名与 `SHA-256(containerId)` 前 16 位短目录推导统一复用 `framework/container/{go/mountspec,kotlin/driver}`（已移除旧别名 `dev.gvisor.flag.allow-suid`）。开启 `dev.asl.graphics=true` 且未设 `dev.asl.codec=false` 时仅准备 `dev.asl.codec.socket`，**不得**覆写 `dev.asl.codec="true"`，以保持缺装 `split_codec` 时按 `AUTO` 静默跳过。
- **FD 与透传契约**：`EngineContainerHost` 的 Go ↔ Kotlin `suspend` 回调在挂起前必须同步 `adoptFd` 并在 `try/finally` 关闭本端副本；与 Sentry 共享的 Protobuf 载荷在 Kotlin 层以 `ByteArray` 零解包透传。
