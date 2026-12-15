# 全仓代码质量、缺陷与架构设计深度审计（Agent 上下文）

本文件属于 `docs/todo/`，记录由 8 组专业审计代理并行扫描全仓、并经 4 组独立红队复核代理逐条源码交叉自审后的代码缺陷、并发/内存/资源安全隐患、架构边界问题，以及**在等价逻辑下更优雅的工程设计方案**，供后续代理按优先级直接落地；全部收口或明确放弃后按仓库约定删除。

> **审计基准**：仓库主分支（HEAD `983f4ebd` + 当前工作树），覆盖主仓自研代码（Rust ~173.7k 行、Go ~75.1k 行、Kotlin ~35.1k 行、Python ~9.7k 行、Starlark ~7.5k 行、C/C++ ~1.2k 行、Protobuf ~0.6k 行及 Shell/JS 胶水脚本）以及 `3rdparty/` 下全部 9 个组织 fork 子模块（`gfxstream`、`gvisor`、`moby`、`buildkit`、`platforms`、`sys`、`mobileglues`、`oboe-rs`、`arcane`）的 `rosetta` 分支自有提交与 `bazel/overlays/mesa_guest_vulkan.patch`。
>
> **内部交叉自审结论**：4 组红队复核逐条对照真实源码核验了全部 P0 与关键 P1 条目——**驳回 2 项误报**（`SentryRole.exitReportJob` 竞态、`buildkitExecutor` `state.rootLayers` 字段竞态），**修正 5 项存在隐患或过度设计的修复方案**（包括避免 `SentryRole` `CompletableDeferred` 死锁与 SHC3 跨进程偶/奇 Seqlock 在写者被 OOM 杀死后的永久卡死），**将 `ExportFencesHostFD` FD UAF 升格为纯 P0**，校准了 14 项偏高评级，并新增 8 项“净减代码且更优雅”的结构级重构方案。
>
> **增量复核记录**：由 4 组复查代理对照最新工作树变动（49 个修改文件 + 新增单测/文件）逐条复检全仓第 1–8 章：既有条目**全部仍存在**（仅 `package.rs`、`asl-desktop-session` 2 处行号微调），并在最新改动及 `app/` 状态建模中**新检出 12 项问题**（含 `shim` 三线程 ABBA 死锁、短块 `fast_key` 不一致、`asl-desktop-session` 降权 `XDG_*` 污染与全分支漏杀、`xim_server` 陈旧 cookie 死循环、`DashboardHost` ↔ `DashboardBrowser` 命令式双份状态镜像与 `unresponsiveWatchdog` 误杀等），已全部合入对应章节。
>
> **二轮深审与独立红队交叉复审结论**：由 6 组二轮深审代理专攻首轮盲区（含 `shim/src/{frontend,ir,backend}`、`framework/zstd`、`guest/{init,arcane,glibc}`、`sentry/{bind,cmd,api}` 与 8 个未审 `tools/` 子目录）初筛 72 条候选，经 4 组独立红队交叉复审（反编译 `games-activity-4.4.2.aar` 与核验 gVisor 源码，严打误报与过度防御）：**驳回 13 项误报/不可达/过度防御**（含 `GameActivityMotionEvent.eventTime` 单位误报、`Kernel.AllowSUID` stateify 误报、`exportMergedFences` `waiter.go` 互斥误报、内部可信 Binder/KSP/`stateify`/C++ 过度防御等），**去重 2 项**，**降级 17 项**，最终坐实并合入 **7 项新 P0、19 项新 P1 及若干校准 P2**。
>
> **三/四轮红蓝多轮对抗收敛结论（含 `3rdparty/` 自有 fork 提交 + 既有清单全量反证）**：蓝队对 9 个 `3rdparty/` fork 子模块自有提交、`bazel/overlays/mesa_guest_vulkan.patch` 及主仓×fork 跨边界契约展开深度审查（初筛 52 条候选），同时红队对既有清单全部 P0 与 P1 执行源码反证与去噪。经多轮红蓝对抗直至收敛（Go 与音频/客体跨边界确认 0 新遗漏）：
> - **既有清单去噪**：打掉 **2 条误报 P0**（`BitmapBlur.kt:378` 与 `VideoDecoderHost.kt:160` 在 `dex_r8.bzl --min-api 29` 下由 D8/R8 `BufferCovariantReturnTypeRewriter` 自动 desugar，API 29 不崩溃），将 **2 条虚高 P0 校准为 P1**（`EngineRole.attachHost` 与 `start_display_stack` 回滚/泄漏），并从既有 P1 中**剔除 2 条误报/不可达项**（`BinderRpcStub` 返回值关闭、`VideoDecoderHost` `decoderId` 冲突）及**降级 7 条过度防御项**。
> - **`3rdparty/` 与跨边界新坐实**：红队驳回 7 条误报/过度防御、降级校准 19 条后，最终坐实 **1 条新 P0**（`3rdparty/buildkit/cache/blobs.go:232` `zstd`/自定义级别 `gzip` 走未打补丁 `containerd/v2/core/mount` 触发 Android seccomp `SIGSYS`）、**18 条新 P1**（含 2 条 `display/native` × `gfxstream` 跨边界竞态）与 **27 条校准 P2**（`3rdparty/platforms` 与 `3rdparty/sys` 核查零缺陷）。全仓最终收敛为 **16 条经红队实锤的 P0**。

## 0. 总览与分语言索引

### 0.1 严重级别定义

| 级别 | 含义 |
|---|---|
| **P0** | 经红队复核坐实的崩溃/Panic、堆越界写、未定义行为（UB）、死锁、跨进程 FD/句柄 Use-After-Free、误杀健康进程、单包 OOM 中止或 API 29 必现崩溃 |
| **P1** | 高危并发竞态、永久挂死、活跃路径资源/FD/Goroutine/协程泄漏、安全/DoS 上限绕过、`unsafe` 健全性缺口、门禁绕过或高影响逻辑缺陷 |
| **P2** | 边缘/低频触发缺陷、防御加固、重复状态机/样板代码、热路径冗余开销、超 600 行单文件/超 80 行单函数膨胀、协议与契约建模缺陷 |
| **P3** | 局部代码整洁度、轻量微优化与命名/注释对齐 |

### 0.2 分语言问题分布与快速索引

| 语言 | 涉及模块 | 核心 P0/P1 热点（已自审校准） | 对应章节 |
|---|---|---|---|
| **Kotlin** | `framework/{binder,worker,startup,uds}`、`app/`、`runtime/{core,audio,display}/android`、`devtools/android`、`tools/*-bridge`、`tools/apk-packer` | `ServiceBinding.call` 误杀健康 Worker（**P0**）；`EngineRole` `lateinit daemon` 启动竞态、`BinderReplyRouter` 取消乱序孤儿协程、`BinderCallbackRegistry` `DeathRecipient` 泄漏、`WorkerTree.stop` 父活子生竞态、`TaskExecutionScope` 缓存毒化、`TaskCompute.reset` 失效丢失、`UnixServerSocket` 10Hz 轮询与 FD 复用竞态、`DashboardBrowser` `restoreState` 卡死、`DisplaySessionClient` 过早 `detachFd` 泄漏 FD、`DisplayTransitionHost` 截屏重入与退场未复原、`DashboardPrompts` 文件选择器锁死、`EngineContainerHost.exec`/`RunscCommand.exec` 缺 `DeathRecipient`、`RunscStdio` `EPIPE` 误判失败 | 第一章、第二章、第八章 §8.3 |
| **Go** | `runtime/core/sentry`（`platform/asl`、`decorfs`、`gateway`、`extensions`、`hosted`、`boot`、`roles/sentry`、`pkg/engine`）、`tools/device`、`3rdparty/{buildkit,moby,gvisor,arcane}` | `decorfs` `Host.Scrub` 遍历失败误删存活数据与元数据（**P0**）、`decorfs` 桶锁 ABBA 死锁（**P0**）、`ExportFencesHostFD` `SCM_RIGHTS` 前提前 `DecRef` 导致 FD UAF（**P0**）、`v4l2` `videoClient.close()` 未持 `sendMu` 关 FD 致 Host FD UAF（**P0**）、`pkg/engine` `(*task).Start` 并发 `stdio[0]` Panic（**P0**）、`runBuildkitProcess` `ioSet.Wait`/`task.Delete` 死锁（**P0**）、`3rdparty/buildkit` `blobs.go:232` `unix.Mount(2)` `SIGSYS`（**P0**）；`decorfs` `doAllocate` 截断丢脏页、`boot` `DestroySubcontainer` 暂停死锁/UAF、`initTG.Leader()` 空指针、`virtgpu` `executeCommit` 双重 `DecRef` & 断连死锁、`ioctlGetCaps`/`SyncFileFD.ioctlMerge`/V4L2 Capture `S_FMT` OOM、`taskRuntime.Delete` 漏清 `execs`、`ExtractToDir` 硬链接污染只读镜像层、`gvisor` overlay watch 淘汰/execve PONR/`oldAS.nameGroups` 泄漏、`moby` `ctr.State.Running` 竞态 & 路由残留、`buildkit` `localMounter` 泄漏 | 第三章、第四章 §4.1、第八章 §8.3、第九章 |
| **Rust** | `runtime/core/shim`、`runtime/audio/native`、`runtime/display/{native,activity-native}`、`guest/graphics`、`guest/xta64`、`contracts/shim-abi`、`framework/mimalloc`、`tools/xta64-elf-patch`、`3rdparty/oboe-rs` | `shim` `x64_keeps_deferred` 误含 `UCOMIS*`/`PTEST` 破坏 `RFLAGS`（**P0**）、`shim` `x64_push_flags` 漏 `BitTest`/`CMPXCHG8B/16B` 补丁（**P0**）、`shim` `CRC32 r/m8` 误解码为 8B/2B（**P0**）、`display/native` `OwnedVideoImage` 缺 `VideoImageReader` 强引用致 `AImage*` UAF（**P0**）、`display/native` 多线程 `set_var` POSIX UB（**P0**）、`kumquat_client` 未校验 `num_in_fences` 单包 OOM（**P0**）；`display/native` 启动回滚与 `Drop` 缺失、`VideoFrameStore::release` × `gfxstream` AHB 泄漏、`shim/cache` 三线程 ABBA 死锁与代际撕裂读、`x64_pop_flags`/`mask_memory`/`vector_round_status`、`KmsServer` 过期 commit 覆写 `in_flight`、`VideoDecoder::flush` 未排空 BufferQueue、`gbm_bo_map` 越界 UB、`libasl-gles`/`egl` 运行期 `setenv` UB、`xta64` `dyna_call` 信号竞态与 `bridges` 槽位复用撕裂 | 第一章 §1.6、第四章 §4.3、第五章、第六章、第七章、第八章 §8.3、第九章 |
| **C / C++** | `framework/bionic-compat`、`runtime/audio/native`（PA C API）、`runtime/display/native/bridge`、`3rdparty/{gfxstream,mobileglues,oboe-rs}`、`bazel/overlays/mesa_guest_vulkan.patch` | `bionic_compat_backtrace_symbols` API 29–32 回退路径 `snprintf` 截断致无符号下溢与堆越界写（**P0**）；`rosetta_gfxstream_acquire_ahb` 锁外 `AHardwareBuffer_acquire` UAF 竞态、`gfxstream` SPIR-V lowering 类型 ID/段顺序错误 & `VkSubmitInfo2` 丢高位阶段、`mesa_guest_vulkan.patch` `exportFence` 跨通道竞态 / `submitCount>1` 死锁 / timeline 缺失、`mobileglues` `glXGetProcAddress` 误 `eglTerminate` / `RTLD_DEFAULT` 劫持 / GLSL 注释与 `location=0` 冲突 | 第一章 §1.5、第六章、第九章 |
| **Python** | `devtools/cli`、`bazel/lint`、`bazel/rules/unpack_deb.py`、`guest/graphics/pack_bundle.py` | Win32 `NamedPipeConn`/`NamedPipeServer` 句柄 Use-After-Close（**P0**）；HTTP/2 漏确认 padding 流控字节、`H2ConnectPool`/`docker` 取消窗口连接泄漏、Docker 隧道远端失败本地挂死、`H2ConnectStream.read` 取消泄漏 | 第七章 §7.1、第八章 §8.1–§8.2 |
| **Starlark** | `bazel/`、`.bazelrc`、`MODULE.bazel` | `bazel/overlays/` 违反通用命名硬编码 `@rosetta` 与 `/mnt/asl`（P1）；`.bazelrc` 无条件 Bash `workspace_status.sh`、`android_elf_audit` 伪参数 `api_level`、`hilt_transform` 漏传递 JAR、`uv_lock.bzl` 行级 TOML 解析缺陷 | 第八章 §8.2 |
| **Protobuf** | `contracts/proto/` | `DescriptorImport.kind` 裸 `uint32` 且枚举泄露在 `shim-abi`（P1）；`oneof` 用 `bool` 表达空事件、`ExtractOptions` 手写 `has_chown`、重复消息 | 第四章 §4.2 |
| **TS / JS / Shell** | `guest/graphics/assets/`、`3rdparty/arcane/frontend` | `arcane` `scheduleRootInvalidate()` 丢弃并发 `401` 失效通知（P1）；`legacy-webview/css.mjs` 选择器展开/正则清洗/嵌套 `:not(:is)`/`lowerComparisons`、WebSocket 过期 `onClose`、`asl-desktop-session` `trap` 与 GNOME 扩展定时器泄漏（P2） | 第七章 §7.1、第九章 §9.5 |

---

## 第一章：通用框架层 `framework/`（Kotlin / C / Rust）

### 1.1 `framework/binder/`（Kotlin）

#### [P1][并发竞态] `BinderReplyRouter.call` 取消与发送乱序导致服务端协程永久孤儿
- **位置**：`framework/binder/runtime/src/main/kotlin/com/github/rosetta/binder/BinderReplyRouter.kt:77-106`（`BinderReplyRouter.call`），关联 `BinderRpcStub.kt:60-69`
- **现状与根因**：`cont.invokeOnCancellation` 在 L77–82 注册，早于 L90 的 `target.transact(txCode, data, null, FLAG_ONEWAY)`。若调用方协程在两步之间被其他线程取消，`invokeOnCancellation` 会立即发 `TX_CANCEL(callId)`；服务端此时尚未收到原请求，`activeCalls.remove(key) == null` 直接丢弃取消信号。随后发送线程继续执行 L90，服务端启动 `block()`，该远端任务失去取消通道成为永久孤儿。
- **更优设计 / 修复方案**：在 `PendingCall` 上引入 3 态原子状态机（`PENDING_SEND` → `SENT` / `CANCELLED`）：`invokeOnCancellation` 先尝试 `CAS(PENDING_SEND, CANCELLED)`，成功则直接清理 `pending` 且不发 `TX_CANCEL`，仅在已 `SENT` 时发 `TX_CANCEL`；发送线程在 `transact` 前若见 `CANCELLED` 直接跳过，若 `transact` 期间被置为 `CANCELLED` 则在 `transact` 返回成功后再补发 `TX_CANCEL`，保证取消严格晚于请求入队。

#### [P1][资源泄漏 / 并发竞态] `BinderCallbackRegistry.register` 与 `unregister`/`clear` 竞态泄漏 `DeathRecipient`
- **位置**：`framework/binder/runtime/src/main/kotlin/com/github/rosetta/binder/BinderCallbackRegistry.kt:12, 18-39, 53-59`
- **现状与根因**：`register` 先 `entries.put(binder, entry)`（L21），再 `binder.linkToDeath(entry.death, 0)`（L26）。若并发 `unregister`/`clear` 在两步间移除了 `entry`，其 `unlinkQuietly` 因尚未 link 而被吞掉，随后 `register` 仍挂上 `DeathRecipient`。因 `Entry` 为 `inner class`（L12），该 `DeathRecipient` 永久强引用整个注册表直至远端死亡。
- **更优设计 / 修复方案**：使用 `entries.compute(binder)` 将 `linkToDeath` 与映射写入原子化（失败返回 `null`），并将 `Entry` 改为非 `inner` 静态嵌套类，显式传入清理回调切断隐式强引用。

#### [P2][防御加固] `suspend` 服务端 Stub 反序列化参数抛异常时客户端不回传错误
- **位置**：`framework/binder/ksp/src/main/kotlin/com/github/rosetta/binder/ksp/BinderCodeGen.kt:231-266`（`buildStubBranch`）
- **现状与根因**：`MethodKind.SUSPEND` 生成代码在 `onMethodTransact` 中先 `readAsyncHeader(data)`、再反序列化参数、最后才进入 `dispatchAsync`。因全仓 `@BinderService` 均为同 APK 同次构建的受信任内部进程间通信，运行期不会出现不匹配 `Parcel`（红队校准为 P2）。
- **更优设计 / 修复方案**：在 `BinderRpcStub` 提供 `inline fun dispatchAsyncWithArgs(header, readArgs, writeResult, block)`，在 `readAsyncHeader` 后用 `try/catch` 包裹 `readArgs()` 回传 `STATUS_ERROR`（`Error` 仍重抛）。

#### [P2][等价更优雅设计] 抽取 `BinderDeathTracker` 与 `unlinkQuietly()` 消除重复的 `DeathRecipient` 引用计数样板
- **位置**：`BinderReplyRouter.kt:53-56, 126-182`、`BinderRpcStub.kt:41-51, 166-210`、`BinderCallbackRegistry.kt:61-67`
- **现状与根因**：`BinderReplyRouter` 与 `BinderRpcStub` 重复实现了多调用按 `IBinder` 复用的 `watchLock` + `HashMap<IBinder, Watch>` + `HashSet<T>` + 快照回调；`unlinkQuietly` 在三处重复复制。
- **更优设计 / 修复方案**：抽取包级 `internal fun IBinder.unlinkQuietly(recipient)` 供三处共用，并仅将 `BinderReplyRouter` 与 `BinderRpcStub` 这两处真正同构的多调用引用计数表收口到 `internal class BinderDeathTracker<T>`（不强行套用至单映射的 `BinderCallbackRegistry`）。

---

### 1.2 `framework/worker/`（Kotlin）

#### [P0][Bug / 误杀健康 Worker] `ServiceBinding.call` 捕获泛化 `CancellationException`，调用方取消误杀全集群健康 Worker
- **位置**：`framework/worker/runtime/src/main/kotlin/com/github/rosetta/worker/ServiceBinding.kt:64-67, 182-189`（`onServiceConnected`、`call`），调用方 `WorkerTree.kt:258-264`（`reserveWithPressure`）
- **现状与根因**：`ServiceBinding.call` 在 `withTimeout(timeout) { action() }` 外层捕获泛化 `CancellationException` 并直接调用 `stop()`。该 `catch` 同时拦截了本层超时与**外层调用方协程取消**。在 `WorkerTree.reserveWithPressure` 并发向全部 `READY` Worker 发送 `trim()` 时，一旦发起 `spawn()` 的调用方取消协程，所有正在响应 `trim()` 的健康 Worker 都会被误杀，引发雪崩。此外 `ServiceBinding.onServiceConnected`（L64–67）在 `linkToDeath` 失败调用 `finish()` 后未 `return`，仍继续 `connected.complete(remote)`。
- **更优设计 / 修复方案**：使用结果包装 + `withTimeoutOrNull(timeout)` 严格区分本层超时与外部取消：仅本层返回 `null` 时调用 `stop()` 并抛超时异常，外部 `CancellationException` 原样透传；`onServiceConnected` 在 `finish()` 后立即 `return`。

#### [P1][并发竞态 / 孤儿进程] `WorkerTree.stop` 先停子节点再置父节点 `STOPPING`；`SupervisorService.onDestroy` 与 `onCreate` 退出无协调
- **位置**：`WorkerTree.kt:215-227`、`WorkerStore.kt:42-48`、`SupervisorService.kt:48-96, 171-191`
- **现状与根因**：
  1. `WorkerTree.stop(id)` 先串行停止所有 `store.children(id)`，之后才在 L222 把父节点置为 `STOPPING`。等待子节点死亡期间父节点仍为 `READY`，可继续派生新子 Worker 逃逸本次级联回收；且串行 `awaitDeath` 导致宽子树回收耗时线性放大。
  2. `SupervisorService.onDestroy` 在 `onCreate` 尚未 `tree.complete(created)` 时，取消 `lifecycleScope` 会触发 `onCreate` 的 `catch` 与 `closeManagers()` 并发清理 `workers`/`database` 并重复调用 `invalidate`。
- **更优设计 / 修复方案**：`WorkerTree.stop(id)` 入口立即 `store.stopping(id)` 阻断新子派生，再 `coroutineScope` 并发 `async` 停止全部子节点，最后停父节点；`SupervisorService` 保存 `startJob`，`closeManagers()` 先 `startJob.cancelAndJoin()` 再统一串行收尾。

#### [P2][并发竞态 / 槽位调度 / 更优雅设计] `WorkerTree.reserveWithPressure` 消除多等待者唤醒丢失、冗余 DB 预检与低位热槽冲突
- **位置**：`WorkerTree.kt:60, 229-231, 266-277`、`WorkerStore.kt:52-54`、`WorkerManager.kt:207-214`
- **现状与根因**：
  1. `slotReleased` 为默认 `SUSPEND` 策略且 `extraBufferCapacity = 1` 的 `MutableSharedFlow<Unit>`，多等待者并发时可能丢唤醒；且每次唤醒后先查一次 `store.occupiedCount() < WorkerServiceGroup.Count`，随后 `action()` 内再开 Room 事务查 `occupiedComponents()`，多一次冗余 SQL 往返且仍需 `catch (ComponentsExhausted)`。
  2. `WorkerStore.reserve`（L52–54）固定从 `components[0]` 线性选槽，高频启停总是立即撞击刚被杀死的 0 号槽 AMS 异步回收窗口。
- **更优设计 / 修复方案**：将 `slotReleased` 改为 `MutableStateFlow<Long>(0L)`，在 `WorkerManager.departed` 确认 `store.dead(id, component) == true` 后递增；`reserveWithPressure` 每次观测到版本号递增直接重试 `action()`（删去多余 `occupiedCount()` 预检）；`WorkerStore.reserve` 引入内存轮转游标优先分配最久未使用的槽位。

#### [P2][中断破坏 / FD 所有权] `SharedByteStream` `FileChannel` 受 `runInterruptible` 永久关闭且 `read()`/`close()` 缺同步
- **位置**：`framework/worker/runtime/src/main/kotlin/com/github/rosetta/worker/parcel/SharedByteStream.kt:36-40, 55-68, 118-120`
- **现状与根因**：`read()` 通过 `runInterruptible(Dispatchers.IO)` 调用 `FileChannel.read`，因 `FileChannel` 为 `InterruptibleChannel`，单次协程取消触发 `Thread.interrupt()` 会直接永久关闭底层通道；且 `read()` 与 `close()` 无同步。（注：三层关闭器共享同一 Java `FileDescriptor` 实例，首次关闭即置 `-1`，不构成复用 OS FD 的 UAF。）
- **更优设计 / 修复方案**：由 `ParcelFileDescriptor` 独占 FD 生命周期，数据面改用无状态的 `Os.pread(memory.fileDescriptor, ...)`，并用 `AtomicBoolean` + `Mutex` 清晰串行化 `read()` 与 `close()`（控制面改造时注意保留可中断阻塞读语义）。

#### [P2][资源泄漏 / 死代码] `SupervisorAssetFiles` 缓存 FD 未在 `WorkerTree.close` 中释放；`WorkerManager.adopt` 无调用方
- **位置**：`SupervisorAssetFiles.kt:26-30`、`WorkerTree.kt:303-307`、`WorkerManager.kt:153-156`
- **更优设计 / 修复方案**：让 `SupervisorAssetFiles` 实现 `Closeable` 并在 `WorkerTree.close()` 统一关闭已缓存 FD；删除无消费者的 `WorkerManager.adopt`。

---

### 1.3 `framework/startup/`（Kotlin）

#### [P1][Bug / 缓存毒化] `TaskExecutionScope.execute` 误捕获外部 `TimeoutCancellationException` 导致任务永久 `Failed`
- **位置**：`framework/startup/core/src/main/kotlin/com/github/rosetta/startup/task/TaskExecutionScope.kt:44-50`、`TaskCompute.kt:130-135`
- **现状与根因**：`catch (e: TimeoutCancellationException)` 无法区分本层 `withTimeout(timeoutMs)` 与外层调用方的 `withTimeout`。外层超时取消本应以 `CancellationException` 回滚到 `State.Idle`，却被包装成 `TaskTimeoutException` 将任务永久毒化为 `State.Failed`。
- **更优设计 / 修复方案**：改用 `withTimeoutOrNull(timeoutMs) { ResultBox(body()) } ?: throw TaskTimeoutException(taskName, timeoutMs)`，让外层超时自然透传为 `CancellationException`。

#### [P1][并发竞态 / 失效丢失] `TaskCompute.reset` 忽略 `State.Running`，`invalidate()` 后仍缓存过期对象
- **位置**：`framework/startup/core/src/main/kotlin/com/github/rosetta/startup/task/TaskCompute.kt:50-56, 121, 135`
- **现状与根因**：`reset()` 遇到 `State.Running` 直接返回 `false`，`runTask` 结束时无条件 `state.set(State.Completed(outcome))`。若 `invalidate()` 发生在任务运行期间，旧任务完成后仍把已关闭的过期对象写入缓存。
- **更优设计 / 修复方案**：在 `State.Running` 上附加 `invalidated: AtomicBoolean`，`reset()` 将其置为 `true`；`runTask` 结束时用 `state.compareAndSet(running, if (running.invalidated.get()) State.Idle else State.Completed(outcome))`。

#### [P2][性能与边界] `StartupEngine.invalidate` 为 $O(V(V+E))$ 重复 BFS；`TaskModelExtractor` 未转义 `Char`；`RunSession` 吞 `Error`
- **位置**：`StartupEngine.kt:156-197`、`TaskModelExtractor.kt:344`、`RunSession.kt:20-28`
- **更优设计 / 修复方案**：`invalidate()` 改为单次反向传播 $O(V+E)$；按 Kotlin 规则转义 `Char` 字面量；`notifyListeners` 重抛 `Error`。

---

### 1.4 `framework/uds/`（Kotlin）

#### [P1][并发 FD 复用竞态 & 10 Hz 持续唤醒] `UnixServerSocket.awaitReadable` 每 100ms 轮询且 `close()` 与 `accept()` 存在 FD 复用竞态
- **位置**：`framework/uds/src/main/java/com/github/rosetta/uds/UnixServerSocket.kt:113-208`
- **现状与根因**：`soTimeout == 0` 时 `Os.poll(fds, 100)` 导致每个监听 socket 每秒唤醒 CPU 10 次；`close()` 不持 `acceptLock` 直接关闭底层整数 FD，若 `accept()` 刚通过 `closed` 检查准备 `Os.poll`/`accept`，并发复用的同号 FD 会被误操作。
- **更优设计 / 修复方案**：在 `bind()` 中创建 self-pipe（`Os.pipe()`），`awaitReadable` 同时 `Os.poll` 监听 `fd` 与唤醒管道读端（无超时传 `-1` 实现零唤醒）；`close()` 置 `closed = true` 并写 1 字节立即唤醒，待引用归零（或持 `acceptLock`）后再真正关闭 FD 与管道。

#### [P1][资源泄漏 / 竞态] `UnixSocket.connect` `timeout == 0` 失败泄漏 `LocalSocket`；`connect`/`close` 存在关闭窗口
- **位置**：`framework/uds/src/main/java/com/github/rosetta/uds/UnixSocket.kt:150-204, 268-279, 524-534`
- **更优设计 / 修复方案**：`conn = it` 赋值后立即二次检查 `closed.get()`；为 `timeout == 0` 分支补齐失败 `discardConn(c)`；`translateIo` 优先按 `(e.cause as? ErrnoException)?.errno` 判定 `EAGAIN`/`EWOULDBLOCK`。

---

### 1.5 `framework/bionic-compat/`（C）

#### [P0][内存安全 / 堆越界写] `bionic_compat_backtrace_symbols` 未夹紧 `snprintf` 返回值，API 29–32 回退路径存在无符号下溢与堆缓冲区溢出
- **位置**：`framework/bionic-compat/src/execinfo.c:54-69, 101-138`（`format_frame`、`bionic_compat_backtrace_symbols`）
- **现状与根因**：在 API 29–32 回退路径（API 33+ 转发至 Bionic）中，`format_frame` 返回 `snprintf` 的理论总长度而非实际写入字节数。两遍循环之间若因并发 `dlopen`/`dlclose` 导致 `dladdr` 输出变长，`written = format_frame(...) + 1 > remaining` 会触发 `remaining -= written` 无符号下溢（绕回接近 `SIZE_MAX`），`cursor` 越过堆块末尾，下一轮 `snprintf` 直接堆越界写。
- **更优设计 / 修复方案**：严格夹紧步长 `size_t step = (n < remaining) ? (n + 1) : remaining;`，或改为单遍动态扩容缓冲（同时省去两遍重复 `dladdr`）。

#### [P2][异步信号安全] `bionic_compat_backtrace_symbols_fd` 首次调用才执行 `pthread_once` + `dlopen`
- **位置**：`framework/bionic-compat/src/execinfo.c:25-33, 140-156`
- **更优设计 / 修复方案**：用 `__attribute__((constructor))` 在库加载时预先 `resolve_bionic()`（优先 `dlsym(RTLD_DEFAULT, ...)` 或 `RTLD_NOLOAD`），避免在崩溃信号处理器内首次 `dlopen` 死锁。

---

### 1.6 `framework/mimalloc/`（Rust）

#### [P3][契约对齐] `GlobalAlloc::dealloc` 可改用 `mi_free_size_aligned`
- **位置**：`framework/mimalloc/src/lib.rs:23-47`
- **更优设计 / 修复方案**：整体实现干净安全；将 `mi_free` 改为 `mi_free_size_aligned(ptr.cast(), layout.size(), layout.align())`，与 `alloc`/`realloc` 保持对称并在 debug/secure 构建下获得尺寸与对齐校验。

---

## 第二章：应用层与 Android Roles（Kotlin）

> **边界核查结果**：`runtime/{core,audio,display}/android` 与 `devtools/android` 均无对 `//app` 的反向依赖；`app/src/main` 全文检索 `(?i)\basl\b` 零命中，App/框架边界与客体/宿主命名边界均保持干净。

### 2.1 `app/`（Kotlin / Compose / Hilt）

#### [P1][生命周期 / 主线程阻塞] `DisplaySessionClient.onSurfaceDestroyed()` 在异步 `Flow` 路径中无效使用主线程 `runBlocking(150ms)`
- **位置**：`DisplaySessionClient.kt:156-172`、`DisplayController.kt:195-210`、`MainStage.kt:117-119`
- **现状与根因**：`MainStage.onSurfaceDestroyed()` 仅更新 `surfaceFlow.value = null`，异步触发 `DisplayController` 协程再调 `DisplaySessionClient.onSurfaceDestroyed()`。此时早已脱离 `SurfaceHolder.Callback.surfaceDestroyed` 同步调用栈，内部 `runBlocking { withTimeoutOrNull(150ms) { ... } }` 既不能保证同步释放远端 `ANativeWindow`，又阻塞主线程 Looper。
- **更优设计 / 修复方案**：若需同步保证，在 `MainStage.onSurfaceDestroyed()` 直接同步回调当前活跃会话；异步 `surfaceFlow.collect` 路径则直接 `suspend` 调用 `target.detachSurface(gen)`，移除主线程 `runBlocking`。

#### [P1][生命周期 / 泄漏] `DisplaySessionClient` 缺失 `onBindingDied` 与 `DisplayControl` 死亡监听
- **位置**：`app/src/main/java/com/github/rosetta/app/display/DisplaySessionClient.kt:99-109, 230-261`
- **现状与根因**：未覆写 `onBindingDied` 导致 `:supervisor` 死亡后旧连接泄漏；`discover()` 未对 `DisplayControl` 绑定 `DeathRecipient`，独立的 `DisplayRole` 进程崩溃时 UI 永久冻帧；`registerListener` 之后抛 `RemoteException` 未调用 `detachEndpoint()`。
- **更优设计 / 修复方案**：覆写 `onBindingDied` 主动解绑并清理；在 `discover()` 中为 `found` 绑定 `IBinder.DeathRecipient`，异常分支统一调用 `detachEndpoint()`。

#### [P1][资源泄漏 / 竞态] `DashboardBridge` 复用永不取消的 `DashboardHost.mainScope`，重试后旧会话 IO 协程持续泄漏
- **位置**：`DashboardHost.kt:55, 125-146, 273-280`、`DashboardBridge.kt:198-215`
- **更优设计 / 修复方案**：为每个 `DashboardBridge` 分配挂在 `mainScope` 下的子 `SupervisorJob`，在 `retry()` 与重建会话时调用 `bridge?.close()` 取消旧会话所有在途请求。

#### [P2][生命周期 / 异常竞态] `DisplayController.close()` 未等事件循环退出即销毁 `activityBridge`
- **位置**：`app/src/main/java/com/github/rosetta/app/display/DisplayController.kt:146-157, 212-221`
- **现状与根因**：UniFFI Kotlin `AutoCloseable` 有原子 `callCounter` 保护，不会引发底层内存 UAF，但在 `waitNextEvent()` 返回已入队事件后下一轮循环进入时会抛出 `IllegalStateException("Handle has already been destroyed")`。
- **更优设计 / 修复方案**：将 `activityBridge.close()` 移至 `startNativeEventLoop()` 的 `finally { withContext(NonCancellable) { ... } }` 中统一收尾（无需额外改造 UniFFI 异步签名）。

#### [P2][安全 / 原子性] `ArcaneCredentials.loadOrCreate()` 非原子落盘且先写后收紧权限；`DashboardPrompts` 未限同源 Cookie
- **位置**：`app/src/main/java/com/github/rosetta/app/arcane/ArcaneCredentials.kt:22-46`、`DashboardPrompts.kt:80-115`
- **更优设计 / 修复方案**：改为同目录临时文件 → `Os.chmod(tmp, 0600)` → `renameTo` 原子替换；`onDownloadStart()` 仅对同源 `ARCANE_ORIGIN` 附带 `Cookie`。

#### [P2][更优雅 Kotlin / Compose 设计] `DisplayPreferences` 的手写 `@Volatile var current` 与 14 处双写样板可统一为 `StateFlow` 单一真相源
- **位置**：`DisplayPreferences.kt:30-32, 74, 108-112`、`DisplayController.kt:433-594`
- **现状与根因**：快速连续修改设置时，多个并发 `processScope.launch(Dispatchers.IO)` 回写 `@Volatile var current` 存在乱序回退风险，且 `DisplayController` 重复 14 份双写样板。
- **更优设计 / 修复方案**：使用 `dataStore.data.map(::toSnapshot).stateIn(processScope, SharingStarted.Eagerly, null)`（以 `Snapshot? = null` 为初值或保留启动预热 `load()`，避免首帧默认 `Snapshot()` 闪烁），`DisplayController` 直接收集 `prefs.snapshot` 驱动 UI 状态。

#### [P1/P2][状态建模 / 单一真相源] `DashboardHost` ↔ `DashboardBrowser` 双份命令式 `pending*` 状态镜像与布尔泥潭状态机
- **位置**：
  - `DashboardHost.kt:57-80, 110-111, 180-214, 247, 318, 335-343`（`pendingInteractive`、`pendingPaused`、`pendingContainer`、`pendingPageFailure`、`insetCss`/`hingeCss`/`posture`/`systemDark`/`fontScale`、`handedOver`）
  - `DashboardBrowser.kt:109, 134, 141-142, 147, 359-364`（`interactive`、`pauseState.isPaused`、`attachedContainer`、`pageBackgroundColor`）
  - `DashboardLaunchScreen.kt:113-125, 207, 235, 477`、`DashboardRestoreScreen.kt:65-70`、`DisplaySessionClient.kt:85-95, 156-160`、`DashboardBridge.kt:110-112`、`DisplayController.kt:80, 87`
- **现状与根因**：
  1. **双份镜像与状态撕裂**：`DashboardHost` 用多个 `pending*` 暂存变量作为 `createBrowser()` 前的回放队列，而 `DashboardBrowser` 又各自维护一份镜像字段。每加一个开关需同步改 5 处，且已产生真实撕裂：`DashboardHost.focusForAccessibility()`（L198–201）直接偷改 `pendingInteractive = true`，绕过 `DashboardScreen` 声明式推导；`MainStage` 对 `setPaused` 同时存在 `LaunchedEffect`（L134–137）与命令式回调（L186）双通道；`DisplayController.resumed`（L80）挂着无人读取的 `mutableStateOf`，`lastImeVisible`（L87）完全冗余于 `uiState.imeVisible`。
  2. **布尔泥潭状态机**：`DashboardLaunchScreen`（13 个互斥 `Job?`/布尔/回调）、`DashboardRestoreScreen`（6 个）、`DisplaySessionClient`（8 个连接/Surface 变量，`onSurfaceDestroyed` 遗留旧宽高）、`DashboardBridge`（三态 `reported: Boolean?`）均把线性阶段状态机拆散为大量非法状态组合。
- **更优设计 / 修复方案**：
  1. `DashboardHost` 收口为 `MutableStateFlow<BrowserSurfaceState>`（含 `interactive`/`paused`/`dark`/`oled`）+ `MutableStateFlow<ViewportState>`（5 个视口字段整体更新自动去重）+ `MutableStateFlow<Exception?>`（合并 `pendingPageFailure` 与 `DashboardScreen.lateFailure`）；`DashboardBrowser` 改为只读收集器 + 平台应用器，删去所有 `pending*` 暂存与双份镜像。
  2. 上述 4 处阶段状态机改为单个 `sealed interface` 相位字段 + 单一 `phaseJob: Job?`（对齐同目录已写得很干净的 `DisplayTransitionHost.kt:42-50`）；删除 `DisplayController.resumed` 与 `lastImeVisible`。
  3. **明确保留为命令式 `private var` 的边界**：Android 平台句柄（`View`/`WebView`/`Surface`/`EGL*`）、协程 `Job`/定时 `Runnable`、60/120Hz `mutableFloatStateOf` 逐帧动画原语、私有单调序列号与一次性消费 `Bundle`/快照不得强行包进 `MutableStateFlow`。

#### [P2][竞态 / 生命周期边界] 本次 WebView 暂停改动引入 `unresponsiveWatchdog` 误杀与 `MainStage.onDestroy` 残留暂停态
- **位置**：`DashboardBrowser.kt:150-170, 287-289, 384-399`、`MainStage.kt:85-91`
- **现状与根因**：(1) 若 `unresponsiveWatchdog` 在进入全屏 Display 前已入队（10s 延迟），`setPaused(true)` 未取消它且 L163 回调未检查 `!pauseState.isPaused`，10s 后会误杀合法暂停的渲染进程；(2) `DashboardHost` 为 `@Singleton`，`MainStage.onDestroy` 遗漏 `host.setPaused(false)`，Activity 销毁重建或后台 `replaceView()` 会继承旧暂停态。
- **更优设计 / 修复方案**：`setPaused(true)` 时调用 `cancelUnresponsiveWatchdog()` 且回调补判 `!pauseState.isPaused`；`MainStage.onDestroy` 复位暂停态（若收口到 `BrowserSurfaceState` 则由单一作用域生命周期自动复位）。

#### [P1][生命周期 / FD 泄漏 / 状态机卡死（二轮深审新增）] `app/` 4 项已复核高危缺陷
1. **`DashboardBrowser` 恢复与 DPI 重建状态卡死**：`DashboardBrowser.kt:239-250, 639-661` → `restore()` 未检查 `restoreState(saved) != null`，失败时永卡 `Stage.Loading` 与恢复遮罩；`scheduleRestore()` 投递的延迟回调未校验是否已被新 `load()` 取代；`recreateForDensityChange()` 在 `saved.isEmpty && currentUrl.isNullOrBlank()` 时仍切入 `Stage.Loading`。应校验返回值回退重载/报错并绑定代际号。
2. **`DisplaySessionClient.discover()` 过早 `detachFd()` 泄漏原生 `SOCK_SEQPACKET` FD**：`DisplaySessionClient.kt:242-259` → L243 在 `updateSafeInsets()` 与 `state()` 两次 Binder RPC 之前即 `pfd?.detachFd()`，任一 RPC 抛异常或取消均永久泄漏 FD。应推迟到交接 `onEndpointConnected` 前再 `detachFd()`，并用 `try/finally` 兜底 `pfd?.close()`。
3. **`DisplayTransitionHost` 120ms 截屏窗口重入竞态 & 退场动画取消未复原 `webContainer`**：`DisplayTransitionHost.kt:65-88, 144-192` → `enter()` 挂起等待 `captureDashboardPixels()` 之后才置 `State.Entering`，双击可重入覆写 `transitionJob` 并重复 `onCommitOpen()`；`animateDashboardRise` 改写 `alpha = 0.004f`/缩放/硬件层后缺 `try/finally { resetContainerTransform(container) }`。
4. **`DashboardPrompts` 文件选择器锁死与下载协程未捕获异常**：`DashboardPrompts.kt:55-102, 123-143` → `onShowFileChooser` 未捕 `ActivityNotFoundException` 致 `filePathCallback` 永不回调、`<input type="file">` 永久失效；`write()` 仅捕 `IOException`，遇到 `SecurityException` 或非 HTTP URL 的 `ClassCastException` 直接崩溃进程。

#### [P2][代理 / WebView / 取消清理（二轮深审校准）]
- `DockerSocketClient.kt:19-29`、`ArcaneBootstrap.kt:60-71`：未设 `.proxy(Proxy.NO_PROXY)`（Wi-Fi HTTP 代理下发往 dockerd UDS 失败）且 `EngineConnection.close()` 未清理连接池。
- `DashboardBrowser.kt:403-420, 563-573`：`shouldOverrideUrlLoading` 对非 `http`/`https` 应返回 `true` 拦截，且 `configureView` 显式关 `allowFileAccess`/`allowContentAccess`。
- `DashboardBridge.kt:205`（重抛 `CancellationException`）、`DashboardScreen.kt:194-214`（记录并取消旧 `bootstrapJob`）、`DashboardRestoreScreen.kt:117-124`（`dismiss()` 先取消 `enterJob`）、`DisplayVirtualMousePod.kt:143-173`（拖拽循环补 `try/finally { draggingState.value = false }`）、`ArcaneBootstrap.kt:232-242`（`bindSupervisor` 补 `onBindingDied`/`onNullBinding`）。

---

### 2.2 `runtime/core/android/`（Kotlin）

#### [P1][并发竞态 / 更优雅设计] `EngineRole.attachHost()` 后置初始化 `containers.daemon` 存在极窄启动竞态（双状态与双 `lateinit` 消除）
- **位置**：`runtime/core/android/src/main/kotlin/com/github/rosetta/sys/core/EngineRole.kt:55-57, 75-94`、`EngineContainerHost.kt:25-28, 46-50, 85, 139`
- **现状与根因**：`engine.go:280-287` 在后台 goroutine 启动 `runner.Run(ctx)` 后立即返回；`EngineRole.attachHost()` 在挂起恢复后才执行 `containers.daemon = started`（L91）。期间 dockerd 自动拉起的 `unless-stopped` 容器若在 `engineStart` 返回前完成 containerd 引导 + AMS 拉起 Sentry + 容器退出全链路，`onExit`/`binderDied` 会访问未初始化的 `lateinit var daemon`（红队复核确认窗口极窄，校准为 P1）。同时 `EngineRole` 重复维护 `daemonReady` 与 `private var daemon: Daemon?` 两份状态。
- **更优设计 / 修复方案**：直接将 `daemonReady: Deferred<Daemon>` 构造注入 `EngineContainerHost(sentryRole, daemonReady, scope)`，将 `host` 改为 `AtomicReference<WorkerHost?>`（支持 Supervisor 重连替换）；同步删除 `EngineRole` 冗余的 `private var daemon: Daemon?`，在 `close()` 中通过 `if (daemonReady.isCompleted && !daemonReady.isCancelled) daemonReady.getCompleted().stop()` 收尾。

#### [P1][永久挂死] `EngineContainerHost.exec()` 未对 `ExecSessionControl` 注册 `DeathRecipient`，Sentry 崩溃时 `docker exec` 永久挂死
- **位置**：`runtime/core/android/src/main/kotlin/com/github/rosetta/sys/core/EngineContainerHost.kt:250-269`
- **更优设计 / 修复方案**：为 `BinderRpc.binderOf(session)` 注册 `IBinder.DeathRecipient`，用 `AtomicBoolean` 保证 `onExit` 仅触发一次（死亡报 `KILLED_EXIT_CODE`，正常退出 `unlinkToDeath`）。

#### [P2][复用框架能力 & 统一序列化栈] `SentryRole` 手写 `listeners` 应复用 `BinderCallbackRegistry`；手拼 `org.json.JSONObject` 应统一到 `kotlinx.serialization`
- **位置**：`SentryRole.kt:110, 162-171, 245-259, 286-317`

#### [P2][清理隔离（二轮深审新增）] `SentryChildBindings.close()` 任一子进程 `awaitDeath()` 超时中断剩余清理
- **位置**：`runtime/core/android/src/main/kotlin/com/github/rosetta/sys/core/SentryChildBindings.kt:102-110`
- **更优设计 / 修复方案**：对每个子绑定的 `stop()`/`awaitDeath()` 逐项 `runCatching`，并在 `finally` 中保证执行 `scope.cancelAndJoin()`。

---

### 2.3 `runtime/audio/android/`（Kotlin）

#### [P2][健壮性] `AudioSession` 常驻协程未隔离非取消异常，单次 UniFFI 异常击穿全局音频进程
- **位置**：`runtime/audio/android/src/main/kotlin/com/github/rosetta/sys/audio/AudioSession.kt:37-54, 60-65`
- **更优设计 / 修复方案**：在 `nextActivity()` 循环与 `applyFocus()` 显式捕获非 `CancellationException` 异常并记录 `Log.w`，确保常驻多容器混音进程不被单次瞬时错误击穿。

#### [P3][设计对称性] `AudioRole.endpoint.socketPath()` 可对齐 `EngineRole` 生命周期契约
- **位置**：`runtime/audio/android/src/main/kotlin/com/github/rosetta/sys/audio/AudioRole.kt:46-66`

---

### 2.4 `runtime/display/android/`（Kotlin）

#### [P2][状态不一致] `DisplayClipboardSync` 提前写入 `lastSyncedText`，端点未连接时吞掉同步
- **位置**：`runtime/display/android/src/main/kotlin/com/github/rosetta/sys/display/DisplayClipboardSync.kt:49-69`（调用方 `DisplayController.kt:74-76` → `DisplaySessionClient.kt:190-196`）
- **现状与根因**：唯一调用方 `DisplaySessionClient.setClipboard` 已吞掉 `RemoteException` 不会导致未捕获崩溃（红队校准为 P2），但 `endpoint == null` 时静默返回仍会因提前写入 `lastSyncedText` 跳过后续重试。
- **更优设计 / 修复方案**：让 `pushToGuest` 返回 `Boolean`，仅在返回 `true` 时更新 `lastSyncedText`。

#### [P2][资源泄漏 / 关闭竞态] `DisplayRole.attachSurface()` Kotlin 侧移交前异常窗口与无锁 `@Oneway` 关闭竞态
- **位置**：`runtime/display/android/src/main/kotlin/com/github/rosetta/sys/display/DisplayRole.kt:98-103, 127-138, 167-188, 259-269`
- **现状与根因**：Rust 侧 `session.rs:715-719` 已在入口第一时间用 `NativeWindow::from_ptr(ptr)` RAII 接管，但 Kotlin 侧在 `nativeWindowFromSurface(surface)` 与跨入 FFI 之间夹着 `updateState`，若异常或协程已取消会漏调 `ANativeWindow_release`；此外无锁 `@Oneway` 方法缺少关闭态拦截。
- **更优设计 / 修复方案**：将 `updateState` 移至 `nativeWindowFromSurface(surface)` 之前，进入 FFI 失败时在 Kotlin 侧补释放；对关闭态增加 `closing: AtomicBoolean` 拦截。

---

### 2.5 `devtools/android/`（Kotlin）

#### [P1][功能 Bug] `RunscStdio` 未区分 guest 提前关闭 stdin 触发的 `EPIPE`，导致正常命令异常失败
- **位置**：`devtools/android/src/main/kotlin/com/github/rosetta/devtools/RunscStdio.kt:35-44`
- **现状与根因**：如 `echo hi | runsc run ... true`，guest 退出关闭管道导致 `inputPump` 收到 `EPIPE`，因 `inputClosing` 为 `false` 直接向上抛异常取消父 `coroutineScope`，把原本 `exit 0` 的命令打成 `exit 1`。
- **更优设计 / 修复方案**：识别根因为 `ErrnoException(EPIPE)` 时视为正常 stdin 结束，调用 `session.stopInput()` 并正常返回。

#### [P1][永久挂死] `RunscCommand.exec()` 缺少 `IBinder.DeathRecipient`，Sentry 崩溃时 `runsc exec` 永久挂死
- **位置**：`devtools/android/src/main/kotlin/com/github/rosetta/devtools/RunscCommand.kt:537-560`
- **更优设计 / 修复方案**：复用 `ExitWatch` 模式为 `BinderRpc.binderOf(started)` 注册 `DeathRecipient`，死亡时 `exit.complete(KILLED_EXIT_CODE)`。

#### [P2][可见性 / 健壮性与性能] `RunscSession.pendingStart` 补 `@Volatile`；`listContainers()` 容忍并发删除并并发查询；`SupervisorConnector.close()` 避免 `runBlocking(Main)`
- **位置**：`RunscSession.kt:65, 309`（`owner.cancel` 会级联取消故不会永久挂死，但仍应补 `@Volatile`）、`RunscCommand.kt:309-328, 344-356`、`SupervisorConnector.kt:70-74`、`DevToolsProvider.kt:163-167`

---

## 第三章：Sentry 用户态内核 `runtime/core/sentry/`（Go，不含 `pkg/engine/`）

### 3.1 `pkg/sentry/platform/asl/`（Go）

#### [P1][并发活锁] `ensureExecThread` 并发创建线程失败导致 `threadID` 冲突与扩容永久活锁
- **位置**：`runtime/core/sentry/pkg/sentry/platform/asl/address_space.go:235-257`、`pkg/hosted/host/host.go:369-373`
- **现状与根因**：并发 goroutine A/B 分别取走 `id = 1` 与 `id = 2` 后解锁调用 `CreateThread`。若 A(`id=1`) 失败而 B(`id=2`) 成功，A 回滚执行 `as.createdThreads--`（回退为 2）；此后每次扩容都会再次取 `id = 2`，在 `host.go:369-373` 命中 `a.interrupts[2]` 已存在而失败并再次 `--`，导致**扩容永久活锁**且 `id = 1` 永久空洞。
- **更优设计 / 修复方案**：用 `[2]uint64` 位图管理 `maxNativeThreads = 128` 槽位：锁内找首个 0 位并置 1，失败仅清对应位。

#### [P1][资源泄漏 / 违背契约] `executorPool.sweepIdle` 在 `active > 0` 时永不淘汰空闲 executor
- **位置**：`runtime/core/sentry/pkg/sentry/platform/asl/pool.go:172-188`
- **现状与根因**：`if p.active > 0 { ...; return }` 仅将 `p.peak` 折半即早退，完全跳过 `p.available` 裁剪。有常驻 PID 1 的容器（`active >= 1` 恒成立）在突发并发后归还的最多 8 个空闲 executor 永不按 45s/90s 策略回收。
- **更优设计 / 修复方案**：移除 `active > 0` 早退，在活跃态下同样按 `idleTargetLocked()` 与 `idleExecutorTTL` 淘汰超量或超期的空闲 executor。

#### [P2][健壮性与去重] `reclaimFiles` 失败分支改调 `kill()`；`Context.submit` `waitDetaching` 重试收敛为单一循环
- **位置**：`address_space.go:397-400`、`context.go:217-223, 246-252, 271-277`
- **补充（二轮深审校准 P2）**：`context.go:514-550` `sleepOnDoorbellWithTimeout` 在 `as.queue.isEmpty()` 时直接 `continue` 未从 10 ms 退避，单线程纯计算时 Sentry 侧持续 100 Hz `futexWait` 空唤醒耗电，应同样切换为 `checkupTimeout`（5 s）。

---

### 3.2 `pkg/sentry/fsimpl/decorfs/`（Go）

#### [P0][数据丢失（二轮深审新增）] `Host.Scrub` 遍历部分失败未禁用裁剪，误删存活 l2s 实体并清空存活文件元数据
- **位置**：`runtime/core/sentry/pkg/sentry/fsimpl/decorfs/scrub.go:218-233, 402-407, 474-479, 499-509`、`host_name.go:352-371`
- **现状与根因**：`scrubWalkDir` 遇任意非 `ENOENT` 错误中止子树遍历，但外层仅记录到 `failures` 而未将 `scan` 置空；后续仍按 `canPrune == true` 执行破坏性清理，将未遍历到的存活 l2s 实体 `os.Remove` 永久删除并清空元数据槽位（并发 `Rename` 路径亦未递增 `attrEpoch`）。
- **更优设计 / 修复方案**：任意 `scrubWalkRoot` 返回错误时立即置 `scan = nil`，退化为非破坏性修复/压缩；`Rename` 递增全局 `renameEpoch` 或对应桶 `attrEpoch` 纳入 `canPrune` 校验。

#### [P0/P1][死锁] `openRestrictedPath` / `searchRestrictedAncestor` 违反全局桶锁升序约定（ABBA 死锁）
- **位置**：`runtime/core/sentry/pkg/sentry/fsimpl/decorfs/host_state.go:205-257`、`scrub.go:105, 167, 392`、`host_locks.go:146-169`
- **现状与根因**：`quickScrub`/`scrubBucket` 持有 `buckets[idx]` 排他锁（含跨进程 `flock`）调用 `restoreDACLocked(idx)` → `openRestrictedPath` → `searchRestrictedAncestor`，后者直接对祖先目录执行 `fs.buckets[ancestorBucket].lock(true)`，未校验 `ancestorBucket > heldBucket`。与 `acquireBuckets` 的升序加锁协议存在真实 ABBA 死锁。
- **更优设计 / 修复方案**：保持改动简洁（< 30 行）：仅在 `searchRestrictedAncestor` 发现 `ancestorBucket < heldBucket` 时返回哨兵错误，由外层 `quickScrub`/`scrubBucket` 释放当前桶锁后收集全部所需桶号经 `acquireBuckets` 升序重锁。

#### [P1][并发竞态 / 权限语义] `Host.Scrub` 释放桶锁后盲目覆盖 `capTotal`，丢失并发 `security.capability` 计数
- **位置**：`runtime/core/sentry/pkg/sentry/fsimpl/decorfs/scrub.go:225-235, 386, 412`、`host_metadata.go:115`
- **现状与根因**：`Scrub` 逐桶解锁后无锁调用 `setCapTotal(totalCaps)`，会覆盖期间并发新增的 `security.capability` 计数（且任一桶 `scrubBucket` 报错返回 `0` 也会把有效计数清零），导致后续写文件时 `DropCapability()` 走 `capTotal == 0` 快速路径误跳过清除。
- **更优设计 / 修复方案**：取消末尾盲目覆写，改为在持有每个桶锁期间按该桶清理前后差值增量调用 `addCap(delta)`。

#### [P1][目录泄漏] `HostFile.birth` 回滚 `Mkdir` 失败调用 `UnlinkIfSame` 缺少 `AT_REMOVEDIR`
- **位置**：`host_create.go:61-69, 127`、`host_name.go:172-178`
- **更优设计 / 修复方案**：为 `UnlinkIfSame` 增加 `isDir bool`（或 `flags int`）参数，目录回滚传入 `unix.AT_REMOVEDIR`。

#### [P1][缓存截断 / 丢脏页（二轮深审新增）] `doAllocate` 对宿主文件无条件 `updateSizeLocked(offset+length)`
- **位置**：`runtime/core/sentry/pkg/sentry/fsimpl/decorfs/inode_io.go:14-35, 47-78`
- **现状与根因**：普通 `fallocate(fd, 0, off, len)` 在 `off + len < currentSize` 时合法到达此处（上游已拦截 `mode != 0`），`doAllocate` 仅对 synthetic 文件拦截缩小，对宿主文件却无条件调 `updateSizeLocked(size)`，触发 `newSize < oldSize` 分支失效 mmap 并在不回写情况下丢弃页缓存与脏页。
- **更优设计 / 修复方案**：仅当 `size > d.inode.size.RacyLoad()` 时更新 `i.size`。

#### [P2][状态不一致 & 内存序] `HostFile.SetStat` 部分失败漏调 `bumpAttr()` 且误报 `STATX_MODE`；`tableMapping.storeSlot` 对 `gen` 使用非原子写
- **位置**：`host_metadata.go:179-184`、`metadata_table.go:237-239`
- **更优设计 / 修复方案**：`setModeLocked` 成功后立即清除掩码位并由 `defer` 统一 `bumpAttr()`；`gen` 读写改用 `sync/atomic` 保证 ARM64 `STLR`/`LDAR` 屏障。
- **补充（二轮深审校准 P2）**：`vfs_unlink.go:416-462` 在 `RENAME_EXCHANGE` 混合交换 synthetic 与真实宿主文件时跳过宿主 rename 致 VFS/宿主失步（应执行宿主 `RENAME_NOREPLACE` 或返 `EINVAL`）；`host_name.go:199-245, 318-332` 在原生多硬链接并发转 l2s 的窄窗口下 `reconcileUnlinkedAfterConvert` 可能误减 l2s 计数。

---

### 3.3 `pkg/sentry/gateway/`（Go）

#### [P1][DoS / 并发上限绕过] TCP DNS 未受 `dnsSlots` 并发上限约束
- **位置**：`runtime/core/sentry/pkg/sentry/gateway/dns.go:73-78, 93-131`
- **更优设计 / 修复方案**：在 `serveDNSStream` 调用 `g.answer` 前同样获取/释放 `g.dnsSlots`（支持 `g.ctx.Done()` 中断）。

#### [P1/P2][资源上限缺失 & 去重重构] `udpForwarder` 无上限且与 `engine/internal/network/proxy.go` 重复实现约 140 行 TCP/UDP 代理
- **位置**：`pkg/sentry/gateway/publish.go:81-247`、`redirect.go:68-95`，对照 `pkg/engine/internal/network/proxy.go:77-238`
- **现状与根因**：`proxy.go` 已导入 `gateway` 复用 `DialTCP`/`Relay`，却仍复制了整份 `acceptTCP`（同样存在 `time.Sleep(backoff)` 不响应 `ctx.Done()` 问题，P2）与按来源地址建连接并老化的 `udpProxy`（同样缺失 `clients` 数量上限，P1）。
- **更优设计 / 修复方案**：在 `pkg/sentry/gateway` 暴露通用的 `ServeTCP(ctx, listener, onConn)`（内置 `time.NewTimer` + `select` 可取消退避）与带硬上限 LRU 淘汰的 `UDPForwarder`（通过回调注入 `read`/`write`/`dial`，`proxy.go` 仅在回调处理 `OOB` 源地址控制消息），一次性删除 ~140 行重复网络样板并在单一位置修复两处的 UDP 上限与关闭延迟。
- **补充（二轮深审校准 P2）**：`pkg/sentry/gateway/datagram.go:236-250` `datagramNAT` 中每个 `mapping.peers` 亦无容量上限且 `m.prune` 按 `2*len` 扩张，高扇出 UDP 流量会撑大内存，应同步加上固定硬上限与最旧淘汰。

---

### 3.4 `pkg/sentry/extensions/`（Go）

#### [P0][Host FD Use-After-Close（二轮深审新增）] `v4l2` `videoClient.close()` 未持 `sendMu` 即 `unix.Close(fd)`
- **位置**：`runtime/core/sentry/pkg/sentry/extensions/v4l2/client.go:102-120`、`dmabuf.go:211`
- **现状与根因**：`videoDmaBufFD.ensureCPUMmapObject()` → `sendRaw()` 持 `sendMu` 读出 `fd` 并调用 `SendMsgRights`；但 `videoClient.close()` 在 `<-c.done` 后未获取 `sendMu` 即执行 `unix.Close(fd)`。若该 FD 号被宿主其他 goroutine 复用，会向无关宿主 FD 注入 V4L2 协议帧与 `SCM_RIGHTS` memfd。
- **更优设计 / 修复方案**：在 `videoClient.close()` 中于 `<-c.done` 之后、`unix.Close(fd)` 之前加/解锁 `c.sendMu`（并在持 `sendMu` 时复检 `c.fd.Load() < 0`）。

#### [P0][跨进程 FD Use-After-Free & 去重重构] `ExportFencesHostFD` 返回未加引用的原始 `hostFD`，调用方在 `SCM_RIGHTS` 发送前即 `DecRef` 关闭 FD
- **位置**：`pkg/sentry/extensions/internal/hostdev/syncfile.go:369-372`、`pkg/sentry/extensions/virtgpu/kms_atomic.go:419, 518-567`
- **现状与根因**：单 fence 快速路径直接返回原始 `hostFD` 且 `finish == nil`、未 `IncRef()`。调用方 `buildWireCommitLocked` 在**显式 in-fence（L533–534）与隐式 write fence（L551–554）两条重复路径**均立即 `DecRef()`，随后才在 L419 经 `SCM_RIGHTS` 发送 FD。若是最后引用，FD 当场关闭（`EBADF`），更危险的是并发打开新文件复用该 FD 号会把无关宿主机 FD 误发给 `DisplayRole`。
- **更优设计 / 修复方案**：
  1. `ExportFencesHostFD` 单 fence 快速路径对 `pending[0]` 调用 `IncRef()` 并返回 `func(bool) { pending[0].DecRef() }`；
  2. 将 `buildWireCommitLocked` 中显式与隐式两条重复的 fence 导出/回滚分支收口为单一出口（先统一产出 `(fences, release)`，再单处调 `ExportFencesHostFD` → `release()` → 失败回滚与追加切片），削减 ~25 行重复代码并从结构上锁定引用计数契约。

#### [P1][并发竞态] `v4l2.videoFD.ensureDecoderLocked` 解锁创建解码器无串行化，且与 `REQBUFS(0)` 存在 TOCTOU
- **位置**：`pkg/sentry/extensions/v4l2/device.go:501-536`、`ioctl_stream.go:25-67`
- **更优设计 / 修复方案**：引入 `creatingDecoder`/`createDone` 串行化初始化，并在重获 `v.mu` 后复检 `outSlots`/`capSlots` 未被 `REQBUFS(0)` 释放。

#### [P1/P2][Goroutine & FD 泄漏] `exportMergedFences` 在 fence 永不触发时永久阻塞
- **位置**：`pkg/sentry/extensions/internal/hostdev/syncfile.go:379-414`
- **更优设计 / 修复方案**：绑定设备/上下文关闭通道或合理超时，在关闭时唤醒 `eventfd` 并释放全部引用。

#### [P1][双重 `DecRef` / 永久死锁 / OOM DoS / 溢出（二轮深审新增）] `virtgpu`、`hostdev`、`v4l2` 5 项高危缺陷
1. **`virtgpu` `executeCommit` 与 `onHostDisconnected` 双重 `DecRef` `outFence` 且跳过回滚**：`virtgpu/kms_atomic.go:423-451`、`kms_state.go:413-442` → 将 `outFence.Complete(-1); outFence.DecRef()` 移入 `kms.pendingFlip == pf` 分支，仅由摘除 `pendingFlip` 的一方释放引用，并在断连失败路径补齐 KMS 状态回滚。
2. **`virtgpu` KMS 断连后未置 `c.closed` / 未清 `s.client` 致 `call` 与 `ioctlWaitVBlank` 永久阻塞**：`virtgpu/kms_client.go:139-146, 245-284`、`kms_state.go:413-442`、`kms_ioctl.go:931-958` → `failAllWaiters()` 持 `waitMu` 置 `c.closed.Store(true)`，`onHostDisconnected()` 清空匹配 `s.client`，`ioctlWaitVBlank` 检查 `host.waitVBlank()` 错误并清理 waiter。
3. **`virtgpu` `ioctlGetCaps` 按未校验 guest `args.Size` 直接分配（单次 4 GiB OOM DoS）**：`virtgpu/ioctl.go:54-83` → 先查 `caps` 实际长度，将分配与拷贝钳制在 `min(uint64(args.Size), uint64(len(caps)))`。
4. **`SyncFileFD.ioctlMerge` 未去重且无上限（指数级 $2^N$ OOM DoS）**：`hostdev/syncfile.go:554-608` → 按 `*HostFence` 指针去重、跳过已触发 fence 并设硬上限（如 64/256）。
5. **`v4l2` Capture `S_FMT` 未调 `clampDims` 致 `alignEven` 回绕 / `calcFrameSize` 溢出 / GB 级 memfd OOM**：`v4l2/ioctl.go:240-250`、`device.go:488-499` → 与 Output 路径一致调用 `clampDims`，`calcFrameSize` 改用 `uint64` 防溢出。

#### [P2][资源/内存泄漏 & 超限文件] `virtgpu` / `v4l2` / `vinput` 多处资源回滚与边界缺陷
- `virtgpu/kms_atomic.go:644-646`：legacy `SETCRTC` 每次泄漏匿名 `kmsBlob`（未清旧 `crtcModeID`）。
- `virtgpu/kms_ioctl.go:514-519, 549-554, 700-712, 732-755` 与 `virtgpu/ioctl.go:201-204, 265-268`：`copyOutStruct` 失败未回滚已插入的 `kmsFB`（`AddFB`/`AddFB2`）与 GEM handle；`virtgpu/gem.go:260-277` `snapshotFences` 补 `IncRef()` 与 `snapshotImplicitWriteFences` 对齐。
- `virtgpu/syncobj_wait.go:184-240`：`ioctlSyncobjEventfd` 未校验目标 FD 为 `eventfd` 且无并发 goroutine 上限。
- `v4l2/ioctl_stream.go:35-66, 162-167` & `v4l2/dmabuf.go:57-61`：`ioctlStreamOn` 发送失败未回滚 `streaming*` 标志致流状态锁死；`ioctlExpBuf` 静默吞掉 `s.fenceFD` 的 `F_DUPFD_CLOEXEC` 错误；`mmapObject.DecRef` 应改调 `MappableRelease()` 与 `virtgpu/gem.go:174` 一致。
- `vinput/device.go:84-105, 412-438, 617-618`：`Hub.Close` 未等待 `pumpLoop`、`evdevFD.Read` 在 `CopyOut` 前弹出事件（`EFAULT` 丢事件）、末尾死代码。
- **超 600 行文件**：`virtgpu/kms_ioctl.go`（1180 行）、`kms_atomic.go`（838 行）、`device.go`（746 行）、`kms_state.go`（701 行）、`kms_abi.go`（662 行）、`ioctl.go`（646 行）、`vinput/device.go`（618 行）、`hostdev/syncfile.go`（608 行）需按对象域拆分。

---

### 3.5 `pkg/hosted/` & `bind/`（Go）

#### [P2][API 契约 / 生命周期 / cgo / 规模] `bytestream.Writer`、`ndkBinderClient` 与 `files/table.go`
- `pkg/hosted/bytestream/writer.go:80-106, 140-150, 182-204`：当前生产调用方均派生自 `w.ctx` 故不触发死锁，但 `waitConsumed` 仍应增加 `case <-w.ctx.Done()` 加固 API 契约；`Writer.run` 通过 `recvDone` 等待 `receiveConsumed` 退出再返回。
- `pkg/hosted/host/binder_android_arm64.go:188-191`：改为 `if readyPtr != nil { defer C.free(...) }` 与 `readyLen` 解耦。
- `bind/engine_android_arm64.go:19-21`、`bind/sentry_android_arm64.go:24-26`（二轮深审新增）：异步启动忽略 `goasync.Run` 的取消 `ctx`，取消后若启动成功会泄漏已创建实例，应在返回前检查 `ctx.Err()` 并及时 `Close()`。
- `pkg/hosted/files/table.go`（900 行）：按职责拆分为 `table.go`、`policy.go`、`pressure.go`。

---

### 3.6 `pkg/sentry/boot/` & `pkg/roles/sentry/`（Go）

#### [P1][死锁 / UAF / 空指针 Panic（二轮深审新增）] `DestroySubcontainer` 暂停死锁与 Kernel UAF；`ExecStartFor` 解引用已退出 `initTG.Leader()`
- **位置**：`pkg/sentry/boot/subcontainer.go:345-386`、`pkg/sentry/boot/container.go:464-465`
- **现状与根因**：
  1. `DestroySubcontainer` 在容器已暂停时成对调用 `Pause()`/`Unpause()` 后暂停计数仍非零，随后 `WaitExited()` 永久死锁；且 L363 释放 `r.mu` 后未通过 `beginKernelIO` 护航即访问 `r.Kernel`，与并发 `Close()` 存在 UAF。
  2. 多线程 init 进程的主线程先于子线程退出时，gVisor `task_exit.go` 会清空 `leader.cgroupns`/`mountNamespace` 但不更换 `tg.leader`，导致 `container.go:464-465` `cgroupNS.DecRef(ctx)` 直接 nil panic（`subcontainer.go:114` 与 `filesystems.go:357` 也会误报失败）。
- **更优设计 / 修复方案**：`DestroySubcontainer` 入口接入 `beginKernelIO` 并在 `r.paused` 时避免阻塞 `WaitExited()`；在 `containerView` 创建时直接持有初始 `MountNamespace`/`CgroupNamespace`/`cgroup` 引用。

#### [P1][生命周期 / 状态回退] `Sentry` 多处退出路径遗漏 `BeginShutdown`/`FinishShutdown`；`PauseAsync`/`ResumeAsync` 可能覆盖 `STOPPED` 终态
- **位置**：`pkg/roles/sentry/server_android_arm64.go:325-338, 448-466, 537-560`、`subcontainer_android_arm64.go:96-102, 182-191`、`platform/asl/platform.go:178-187`
- **更优设计 / 修复方案**：将三处关停路径统一收敛到单一幂等 `s.shutdown(runtime)`（配对调用 `BeginShutdown`/`FinishShutdown` 并置 `s.stopping = true`）；`PauseAsync`/`ResumeAsync` 回写 `s.status` 前校验 `!s.stopping && s.status != CONTAINER_STOPPED`。

#### [P1/P2][竞态 / 泄漏] `Runtime.Redirect` 无锁访问 `r.Kernel` 且未检查关闭状态
- **位置**：`pkg/sentry/boot/redirect.go:23-43`
- **更优设计 / 修复方案**：先持 `r.mu.Lock()` 并调用 `r.requireKernelLocked()` 再操作 stack 与 `r.redirects`。

#### [P2][一致性 / 取消 / 规模] `StartSubcontainer` 遗漏 `applyGraphicsEnv`；`ExtractToDirAsync` 关 `O_NONBLOCK` 无法取消；`boot/{container,mounts}.go` 超 600 行
- **位置**：`boot/subcontainer.go:268`、`boot/network_interfaces.go:213-225`（`RemoveRoute` 遗漏 `r.closed.Load()` 致关闭后调用 nil panic）、`roles/sentry/archive_android_arm64.go:79-83`、`boot/container.go`（663 行）、`boot/mounts.go`（612 行）、`boot/filesystems.go:82-127`（P3 重复清理样板）

---

## 第四章：容器引擎与跨语言契约（Go / Protobuf / Rust）

### 4.1 `runtime/core/sentry/pkg/engine/`（Go）

#### [P0][并发竞态 / Panic] `(*task).Start` 并发调用或失败重试触发 `stdio[0]` 越界 Panic
- **位置**：`runtime/core/sentry/pkg/engine/task.go:162-198`（对比 `exec.go:178-179`）
- **现状与根因**：`Start` 持锁取出并清空 `t.stdio = nil` 却保留 `t.status == CreatedStatus`。二次并发进入或失败重试时访问 `stdio[0]` 直接触发 index out of range Panic。
- **更优设计 / 修复方案**：锁内校验 `len(t.stdio) == 3` 并切换至显式 `starting` 中间态，禁止重入；失败时推进到终态而非保留伪 `CreatedStatus`。

#### [P0][死锁] `runBuildkitProcess` 在 `p.Start(ctx)` 失败时 `ioSet.Wait()` 与 `task.Delete()` 顺序倒置
- **位置**：`runtime/core/sentry/pkg/engine/buildkit_executor.go:224-239, 343-350`
- **现状与根因**：`runBuildkitProcess` 在 `p.Start(ctx)` 之前注册 `defer ioSet.Wait()`。当 `p.Start` 失败时，内层 `defer ioSet.Wait()` 先于外层 `runContainer` 的 `defer task.Delete()` 运行，FIFO 对端仍被未删的 `task`/`execProc` 持有，`ioSet.Wait()` 永久死锁。
- **更优设计 / 修复方案**：`p.Start(ctx)` 失败分支显式先 `ioSet.Cancel()` 再 `Wait(); Close()`，或仅在 `p.Start` 成功后注册常规 `Wait()`。

#### [P1][资源泄漏 / 竞态集群] `pkg/engine` 6 项高危并发与资源泄漏缺陷
1. **BuildKit `Exec` 漏调 `execProc.Delete()`**：`buildkit_executor.go:276-281` → 成功后立即 `defer execProc.Delete(context.WithoutCancel(ctx))`。
2. **`network.Host.Close()` 未等代理 goroutine 退出即销毁 netstack**：`internal/network/host.go:98-109`、`proxy.go:46-75, 89-109, 132-178` → 在 `Host` 维护全局 `proxyWG` 于 `stack.Destroy()` 前 `Wait()`（并与 §3.3 合并复用 `gateway.ServeTCP`/`UDPForwarder`）。
3. **`(*applier).replace` 替换目录未清子目录 FD 缓存**：`internal/layer/apply.go:185-210` → `RemoveAll` 前清理所有 `k == name || strings.HasPrefix(k, name+"/")` 的缓存句柄。
4. **`containerFS.archiveRunning`/`extractRunning` 双向错误传播不对称**：`containerfs.go:186-283` → `archiveRunning` 下游失败时 `cancel()` 终止 Sentry；`extractRunning` 在 `<-copyDone` 与 `<-ctx.Done()` 间 `select` 避免慢输入流阻塞卡死。
5. **`(*taskRuntime).Delete` 缺少并发去重**：`runtime.go:471-496` → 原子标记 `deleting`，避免重复下发 `DeleteAsync` 与重复 `TaskDelete` 事件。
6. **`(*driver).deleteNetworkLocked` 未先撤回已发布端口且中途失败状态分裂**：`internal/network/bridge.go:166-182` → 先 `unpublish` 再 `deletePair`，用 `errors.Join` 汇总错误完成全部清理。
7. **`taskRuntime.Delete` 漏清 `t.execs` & `execProcess.Start` 失败不关闭 `p.exited`（二轮深审新增）**：`runtime.go:471-496`、`exec.go:171-252` → `Delete` 时同步终止并清理 `t.execs` 的 `stdio`/PTY；`execProcess.Start` 失败路径经 `exitedWith` 统一关闭 `p.exited` 防止 `Wait(ctx)` 永久挂起，并在 `pty.start` 前校验 `p.exit == nil`。
8. **`ExtractToDir` 硬链接直接链接只读 lower layer inode 污染镜像层（二轮深审新增）**：`internal/layer/extract.go:215-243` → `tar.TypeLink` 检测到目标来自只读下层时先 copy-up 到上层再 `Link`。

#### [P2][生命周期 / 安全 / 清理 / 去重] `differ` 清理、`Daemon` 启停幂等性、`apiTunnel` 上行等待、`probeRegistry` TLS 范围与路径剪枝去重
- **位置**：`differ.go:87-96`（切片 + 单 `defer` 逆序关闭中途失败的 processor 链）、`engine.go:164-170, 292-300`（`StopAsync` 加 `sync.Once`）、`tunnel.go:57-95`（关闭 `api` 后等 `uploadDone`）、`config.go:34-44`、`probe.go:247-255, 307`（`fetchProbeToken` 仅当 `realm` 在 `insecure-registries` 时跳过 TLS 校验）、`buildkit_fileop.go:458-467` vs `internal/layer/copy.go:310-318`（合并 include 前缀剪枝）、`exec.go:146-150, 241-246`（避免持子锁调父锁）。
- **补充（二轮深审新增 P2）**：`internal/layer/apply.go:185-260` & `extract.go:181-399`（非目录替换旧目录时未从 `a.headers`/`e.dirs` 剔除，导致 `finishDirectories` 误 `SetStat` 或报 `ENOTDIR`）；`buildkit_fileop.go:193, 206`（`Mkdir`/`Mkfile` `&0o777` 截断 `setuid`/`setgid`/`sticky` 位）。

---

### 4.2 `contracts/proto/`（Protobuf）

#### [P1][跨语言契约边界错位] `DescriptorImport.kind` 为无类型 `uint32`，其唯一枚举值泄露在 guest `shim-abi` 中
- **位置**：`contracts/proto/rosetta/hosted/executor.proto:29-33`、`contracts/shim-abi/src/lib.rs:288-289`
- **更优设计 / 修复方案**：在 `executor.proto` 定义 `enum DescriptorKind` 替换裸 `uint32`，直接从 `shim-abi` 删除 `EXECUTION_RESOURCE_IMAGE`（无向后兼容包袱）。

#### [P2][状态建模与契约一致性] `oneof` 布尔哨兵、手写 `has_chown`、重复消息
- **位置**：`runsc/runsc.proto:7, 10-11, 218-221, 241, 253`、`hosted/stream.proto:14`、`hosted/bindings.proto:122, 178-200`、`display/agent.proto:35-38, 56-59`
- **更优设计 / 修复方案**：无载荷 `oneof` 分支统一用 `google.protobuf.Empty` 并删 5 个自定义空消息；`ExtractOptions` 用嵌套 `Owner chown` 替代 `has_chown + uid + gid`；`SupervisorStartResult`/`PathStat` 改为 `oneof result`；合并 `ClipboardChanged`/`ClipboardSet` 为 `ClipboardPayload` 并删无用 `go_package`；`runsc.proto` 对齐 `java_multiple_files = true`。（注：不建议为迎合 `buf.yaml` 全局重开枚举前缀 lint 而批量重命名现有稳定枚举。）

---

### 4.3 `contracts/shim-abi/`（Rust）

#### [P2][契约对称性] `ExecutionConfig::validate()` 补齐 `bridge_cache` 上界溢出校验；`encode_syscall`/`decode_syscall` 补齐范围断言
- **位置**：`contracts/shim-abi/src/lib.rs:234-268`（对照 `extensions/shim/device.go:83-98`）
- **更优设计 / 修复方案**：Sentry `device.go:88, 93` 已前置校验上界与映射表（红队校准为 P2），仍建议在 `shim-abi` 侧补齐 `checked_add` 与 `const fn` 断言保持跨语言契约对称。

#### [P2][ABI 健壮性] ioctl 尺寸硬编码、`nan_mode`/`round_mode` 裸整数、`ExecutionBridgeCache` 缺统一对齐常量、`flags` 缺合法位掩码
- **位置**：`contracts/shim-abi/src/lib.rs:103, 124, 183-186, 215-216, 272-273, 286`（交叉影响 `hosted/code.rs:157-162`）
- **更优设计 / 修复方案**：`SHIM_PREPARE_EXECUTION` 改为 `(size_of::<ExecutionConfig>() as u32) << 16`；为模式字段提供 `#[repr(u16)]` 枚举与 `TryFrom<u16>`；统一页对齐常量与 `EXECUTION_VIEW_FLAGS_MASK`。

#### [P3][更优雅 Rust 设计] `validate()` 返回 `Result<(), ConfigError>` 并声明 `#![no_std]`，清理过期路径注释
- **位置**：`contracts/shim-abi/src/lib.rs:3, 246-268`、`tools/xta64-bindings/src/execution.rs:95`

---

## 第五章：DBT 执行引擎 `runtime/core/shim/`（Rust）

> **安全边界亮点**：全 crate 875 个 `.rs` 文件中，`frontend/`、`ir/`、`backend/`、`state/` 为 **0 `unsafe`**，`unsafe` 严格收敛在 `src/runtime/` 内。

### 5.1 `runtime/cache/`（SHC3 持久缓存）

#### [P1][并发竞态 & 更优雅无锁设计] `MappedStore::rotate` 与 `open_readonly` 代际撕裂读 → 用单一 `AtomicU64` 彻底消除 3 字段与重试循环
- **位置**：`runtime/core/shim/src/runtime/cache/store.rs:419-446, 495-500, 590-611`
- **现状与根因**：`rotate()` 先 `Relaxed` 写 `previous_gen`/`current_gen`，最后 `Release` 递增 `epoch`；读者 `open_readonly()` 可读到撕裂组合（如 `(1, 1)`）并通过校验（因 SHC3 代际文件不可变且下次 `needs_remap()` 会自愈，不致内存破坏，定 P1）。**红队关键警示**：不可改为“偶/奇 Seqlock”，因为在跨进程共享 mmap 上若写者置奇数后被 Android OOM Kill，`epoch` 将永久停在奇数导致所有读者永久失败。
- **更优设计 / 修复方案**：源码存在严格不变量：`open_writable` 初始化 `current_gen = 1, previous_gen = 0, epoch = 1`，每次 `rotate()` 令 `next_gen = current_gen + 1, prev_gen = current_gen, epoch += 1`——即 **`previous_gen == current_gen - 1` 且 `epoch == current_gen` 恒成立**。将 3 个字段合并为**单一单调 `current_gen: AtomicU64`**，写者建好新代后单次 `store(next_gen, Release)`，读者单次 `load(Acquire)` 直接推导出 `previous_gen = current_gen - 1`（`> 0` 时打开）。彻底免疫撕裂读与跨进程写者崩溃，同时净删 Seqlock 与 4 次重试循环。

#### [P1][跨进程一致性] Android 清理 `code_cache` 后只读进程永久钉死在已 unlink 的旧 `meta` inode
- **位置**：`runtime/core/shim/src/runtime/cache.rs:190-217`、`cache/store.rs:531-533`
- **更优设计 / 修复方案**：保持热路径零 syscall，但在连续冷 miss 达到固定内部阈值时执行一次轻量 `stat` 核对 `(st_dev, st_ino)`，不一致则重建只读映射。

#### [P2][热路径冗余 & 文件拆分] `append_batch` 重复两次 64 槽线性探测；`cache/store.rs` 超 600 行（637 行）
- **位置**：`runtime/core/shim/src/runtime/cache/store.rs:198-225, 279-335, 614-631`
- **更优设计 / 修复方案**：删除 `append_batch` 中的 `contains_exact` 预检，直接消费 `try_append` 返回的 `Some(None)`；合并 `read_record` 与 `read_record_unchecked_key`；将 `Generation` 与 `MappedStore` 拆为两个子模块。

#### [P1][并发死锁（最新改动新增）] `Cache` `active.reader` 读写锁与 `State.space` 互斥锁存在三线程 ABBA 死锁
- **位置**：`runtime/core/shim/src/runtime/hosted/state/source.rs:194-197, 331-348`、`runtime/core/shim/src/runtime/cache.rs:190-217, 229-243, 477`
- **现状与根因**：线程 A（`try_fast_cached_entry` → `candidate_fast` → `with_reader`）持 `active.reader.read()` 后在回调 `read_segments` 中锁 `self.space`（锁序 `reader.read` → `space`）；线程 B（`compile_source` 慢路径）持 `self.space` + `self.code` 后调 `translator.translate` → `cache.candidate` → `with_reader` 请求 `active.reader.read()`（锁序 `space` → `reader.read`）；线程 C（`shim-cache` 后台写线程）在 `append_batch` 阻塞请求 `reader.write()`。在 Linux/Android futex `RwLock` 写者优先排队语义下，C 等 A、B 持 `space` 等 C、A 持 `reader.read` 等 B，形成确定性三线程永久死锁。
- **更优设计 / 修复方案**：将 `candidate_fast` 拆为两步：持 `reader.read()` 仅探测、解码并拷贝 `promote` 所需切片，释放 `reader` 锁后再回调 `read_segments` 锁 `space` 校验 `exact_key`（彻底断开锁嵌套）。

#### [P1/P2][缓存键不一致（最新改动新增）] `MIN_INSTRUCTIONS` 下调至 3 后，短于 16 B 的块混入块外字节计算 `fast_key`
- **位置**：`runtime/core/shim/src/runtime/hosted/state/source.rs:94-105`、`runtime/core/shim/src/runtime/cache.rs:40, 173-187`、`runtime/core/shim/src/runtime/hosted/code.rs:395-396`、`runtime/core/shim/src/runtime/cache/store.rs:232`
- **现状与根因**：`MIN_INSTRUCTIONS = 3` 使 12 B A64 块与 3–15 B x64 块进入持久缓存。`State::entry` 反汇编前固定按 16 B 算 `fast_key` 并直接透传落盘，混入了块尾后的相邻函数/常量池字节；而 `fast_key_for_source` 按实际 `seg.bytes().len()` 截断。由于 `find_exact` 以 `fast_key` 为哈希探测起点，同一短块相邻字节变化时会在快/慢路径双重未命中并写入重复槽位。
- **更优设计 / 修复方案**：落盘写入 `Cache` 时始终以反汇编后真实 `Source` 字节（`fast_key_for_source`）计算键，或仅对长度 `>= FAST_PREFIX_BYTES` 的块走 16 B 预扫描快路径。

#### [P2][跨进程恢复一致性（最新改动新增）] `MappedStore::open_writable` 重建分支原地重置 `epoch = 1` 致旧读者永久失步
- **位置**：`runtime/core/shim/src/runtime/cache/store.rs:467-500, 531-533`
- **现状与根因**：当 `meta` 有效但当前代打开失败（如数据文件截断或 `Budget` 改变）时，L495–500 在原 `meta` inode 上用 `Relaxed` 重置 `epoch = 1`。其他已映射到 `mapped_epoch == 1` 的只读进程 `needs_remap()` 判 `1 != 1` 为 `false`，将永久滞留在已删除的旧第 1 代上。
- **更优设计 / 修复方案**：重建时先 `remove_file(meta)` 再原子新建，或与 §5.1 单调 `current_gen: AtomicU64` 改造一并收口（重建时单调递增而非回退到 1）。

---

### 5.2 `runtime/{memory,arena,native,protocol,hosted,signal}/`

#### [P1][`unsafe` Soundness] `Sync` 共享类型上的破坏性清理方法暴露为 safe `fn`
- **位置**：`runtime/arena/owners.rs:179-206`（`Owners::truncate(&self, ...)`）、`runtime/native/table.rs:104-117, 195-224`（`Region::clear(&self)`、`JumpTables::clear`/`reset(&self)`）
- **更优设计 / 修复方案**：标为 `unsafe fn` 并补齐 `# Safety`；更进一步将 `RunControl` 的暂停守卫 `&Suspension<'_>` 作为零成本排空凭证参数传入，编译期静态强制“所有执行线程已暂停”。

#### [P1][逻辑 Bug / SMC 漏失效] `AddressSpace::code_aliases` 仅检查 `range.start` 所在映射
- **位置**：`runtime/memory/address_space/source.rs:51-83`，调用方 `hosted/state/synchronization.rs:192-211`
- **更优设计 / 修复方案**：遍历 `self.ledger.overlapping(range)` 对每个含 `resource` 的子区间分别收集同 `identity()` 的 `PROT_EXEC` 别名并去重。

#### [P1][并发 / 异常安全] `JumpTable::insert` 先向原子根槽发布裸指针再加锁入队
- **位置**：`runtime/native/table.rs:263-281`
- **更优设计 / 修复方案**：冷路径先持 `leaves` 锁并二次检查 `slot.load(Acquire) == 0`，先 `leaves.push(leaf)` 托管所有权，最后再 `slot.store(base, Release)` 发布（热路径保持无锁）。

#### [P1][并发竞态] `sync_code_after_edit` 在 `grants_exec && !paused` 路径未推进 `code.revision()`
- **位置**：`runtime/hosted/state/mapping.rs:130-139`、`hosted/code/coherence.rs:82-88, 146-152`、`hosted/state/source.rs:333-335`
- **现状与根因**：`Code::unadmit` 不递增 `self.revision`，仅授予 `PROT_EXEC` 时未调用 `code.synchronized()`，锁外并发编译线程仍能通过 L333 校验准入带过期 `deferred` 边的产物。
- **更优设计 / 修复方案**：在 `if paused || grants_exec` 分支统一调用 `code.synchronized()?`。

#### [P2][边界 / Drop 顺序 / 回滚泄漏 / 规范]
- `hosted/code/coherence.rs:166-186`：`Code::readers` 缺逆序区间守卫（`BTreeSet::range` 可 Panic），`Code::window` 在 `u64::MAX` 饱和边界漏 `(u64::MAX, X64)`。
- `hosted/state.rs:27-28`：`State` 中 `space` 先于 `protocol` 声明，与 `ProtocolRegion::map` 要求先 drop `protocol` 的契约相反。
- `signal/install.rs:24-49`：`rollback` 未 `Box::from_raw` 回收 `OLD[i]` 泄漏堆内存；`runtime/execution.rs:188-191` `AtomicBegin` 缺重入断言；多处 `unsafe` 缺 `// SAFETY:`（`synchronization.rs:154`、`signal/{mask,forwarding,stack}.rs`、`filter.rs`、`address_space.rs:99`）。
- `protocol/slot.rs:375-415, 440-475`：抽取公共 `finish_doorbell` 消除重复门铃状态机；`hosted/state/run.rs`（248 行）与 `hosted/attach.rs`（142 行）按职责拆分。

---

### 5.3 `backend/`、`frontend/` 与 `ir/`

#### [P0][DBT 语义损坏（二轮深审新增）] `x64_keeps_deferred` 误含 `UCOMIS*`/`COMIS*`/`PTEST`/`VTESTP*`，静默破坏后续 `RFLAGS`/`ADC`/`SBB`/`ROL`/`ROR`
- **位置**：`runtime/core/shim/src/backend/compile/record.rs:85-88`、`compile.rs:524-543`、`liveness.rs:342-343`
- **现状与根因**：`x64_keeps_deferred` 将全部 `Operation::Vector(_)` 归为保留延迟标志，但 `VectorOp::Compare`（`UCOMIS*`/`COMIS*`）与 `VectorOp::Test`（`PTEST`/`VTESTP*`）直接写 `Frame::FLAGS` 并清零 `x22`。这导致编译期未复位 `known_preserved_carry`/`known_plain_rotate`/`known_shift`，后续 `ADC`/`SBB`/`ROL`/`ROR` 读到陈旧或恒为 0 的延迟状态；`liveness.rs:342` 亦误标为 `Effect::NONE`。
- **更优设计 / 修复方案**：`record.rs:88` 排除 `VectorOp::Compare { .. } | VectorOp::Test { .. }`；`liveness.rs:342-343` 为这两类返回 `Effect::writes(ALL)`。

#### [P0][DBT 语义损坏（二轮深审新增）] `x64_push_flags`（`PUSHF`/`PUSHFQ`）仅测 `w22 & 0xfff`，忽略 `BitTest` 与 `CMPXCHG8B/16B` 延迟补丁
- **位置**：`runtime/core/shim/src/backend/control/x64/stack.rs:82-98`（对照 `state/flags.rs:55-70`）
- **现状与根因**：L89 发射 `and w16, w22, 0xfff`，而 `BitTest`（bit 12–13）与 `CMPXCHG8B/16B`（bit 14–15）补丁位于 `tag & 0xf000`。当低 12 位为 0 时 `PUSHF`/`PUSHFQ` 跳过物化，把未合入新 `CF`/`ZF` 的陈旧 `Frame::FLAGS` 压栈。
- **更优设计 / 修复方案**：改为直接判断 `cbz w22, =>materialized`（或掩码 `0xffff`）。

#### [P0][DBT 语义错误 / 越界读（二轮深审新增）] `CRC32 r64/r32, r/m8`（`0F 38 F0`）源宽度误解码为 8B/2B
- **位置**：`runtime/core/shim/src/frontend/x64/operation.rs:404-417`、`backend/control/x64/crc32.rs:21-43`
- **现状与根因**：`Opcode::CRC32` 先判 `rex.w()`/`operand_size()` 再回退 `self.width(1)?`，导致 `F2 48 0F 38 F0 /r`（`CRC32 r64, r/m8`）被误译为 8 字节 `ldr x23` + `crc32cx`（`0x66` 同理误译为 2 字节），既算错校验和又在页尾触发伪 `SIGSEGV`。
- **更优设计 / 修复方案**：先取 `let source_width = self.width(1)?;`，若为 `Width::Byte` 直接采用，仅对非字节操作码（`0F 38 F1`）应用 `REX.W`/`66`。

#### [P1][恢复元数据 / 汇编失败 / 浮点异常（二轮深审新增）] `shim` 编译器 3 项已复核高危缺陷
1. **`x64_pop_flags`（`POPF`/`POPFQ`）未写 `x4` 到 `Frame` 却绑定 `Location::Frame(Gpr(4))`**：`backend/control/x64/stack.rs:106-141` → 异步信号落在 `mov x4, x25` 至 `store64(24, Frame::FLAGS)` 的 5 条指令窗口内会从 `Frame` 读出块入口旧 `RSP`。应刷回 `x4` 或使用与 `x64_pop` 一致的 `Location::Displaced`。
2. **`vector_mask_memory`（`VMASKMOV*`/`VPMASKMOV*`）遇常量非规范地址提前 `return`**：`backend/vector/mask_memory.rs:20-78` → 跳过 `dynamic_label(skip)` 致 `dynasm` 汇编失败、泄漏 `saved_vectors` 且破坏掩码为 0 时继续后续 lane 的语义。应改为 `self.code.dynamic_label(skip); continue;`。
3. **`vector_round_status` 精确模式（`X64FastRound::Precise`）打包 `ROUNDPS`/`ROUNDPD` 仅检 lane 0**：`backend/vector/round.rs:83-85, 166-194` → 高 lane 的 `MXCSR` `#IE`/`#PE` 标志丢失，应对打包模式归约全部 lane。

#### [P2][更优雅 Rust 设计] `compact_layout.rs`（599 行）镜像整套 `recovery` AST 仅为了重定位 `GuestPc`，且 `encode_pc` 与 `decode_pc` 溢出校验不对称
- **位置**：`runtime/core/shim/src/backend/artifact/compact_layout.rs:12-599`（对照 `package.rs:74-92`）
- **现状与根因**：复制了 8 个 `Compact*` 镜像类型和双向转换，唯一实质变化只是把 `GuestPc(u64)` 转为相对 `entry` 的 `i64`；`encode_pc` 直接 `wrapping_sub` 与 `decode_pc` 不对称（48-bit 用户态 VA 下不会溢出，定 P2）。
- **更优设计 / 修复方案**：将 `Location<P = u64>` / `Value<P = u64>` 泛型参数化（或统一使用相对 `entry` 的偏移），并复用公共 `checked_delta(entry, pc)`，消除约 450–500 行镜像样板并杜绝双份定义漂移。

#### [P2][结构拆分与可读性] `compile.rs` 7 元组、`memory.rs` 魔数与 5 个超 600 行前端/后端文件
- **位置**：`frontend/x64/operation.rs:42-45`（二轮新增：`INT imm8` 应上报 `self.length` 而非 `self.instruction.len()`，避免 15 字节冗余前缀少计 1 字节）、`backend/compile.rs:72-127`（引入私有 `AssembleInput<'a>` 替换 7 元组）、`backend/memory.rs`（671 行，抽 `const fn` 编码辅助替代 AArch64 魔数）、`backend/vector/upper.rs`（685 行，`vector_usage` 下沉为 `VectorOp::used_registers`）、`frontend/x64/simd.rs`（982 行）、`frontend/x64/operation.rs`（769 行）、`ir/vector.rs`（806 行）。

---

## 第六章：宿主音频与显示原生层（Rust / C / C++）

### 6.1 `runtime/audio/native/`（Rust + PulseAudio C API）

#### [P1][可靠性 / 状态机] 单例 `AudioRole` 在 Oboe 连续重试 1.55s 失败后永久死亡
- **位置**：`runtime/audio/native/src/output.rs:281-302`、`src/pulse/sink.rs:239-256`
- **现状与根因**：5 次退避（累计 1.55s）失败后 `SinkIo` 永久退出、将 sink 永久置为 `PA_SUSPEND_UNAVAILABLE`。Android `audioserver` 重启或蓝牙路由抖动超过 1.55s 即导致全容器永久无声。
- **更优设计 / 修复方案**：降级为有界上限退避（50ms → 2s），无流时停止探测保持零空载 CPU，待 `activity` 再次活跃时自动重建 Oboe 流。

#### [P2/P3][FFI 加固 / SPSC 不变量 / RAII]
- `src/pulse.rs:100-103`、`src/pulse/sink.rs:44-49`、`src/pulse/limits.rs:77-78`（P2）：PA 内部 `pa_xnew0` OOM 默认 `abort()`，但仍建议统一 `NonNull::new` 加固（尤其 `pa_scache_get_name_by_id`）。
- `src/ring.rs:17-23, 37-47`（P2）：`Ring::new` 断言 `is_power_of_two()`，`Ring::write` 按剩余容量截断。
- `src/pulse.rs:47-53, 139-162`、`src/pulse/sink.rs:23-36, 141-173`（P3）：`Server`/`Sink` 裸 `*mut` 改为 `NonNull` RAII 包装，消除半初始化析构分支。

---

### 6.2 `runtime/display/native/`（Rust + C++）

#### [P0][POSIX / Rust 2024 UB] 在多线程进程工作线程中调用 `std::env::set_var` / `remove_var`
- **位置**：`runtime/display/native/src/kumquat.rs:235-244`（`init_kumquat`）
- **现状与根因**：`init_kumquat` 运行在 `rosetta-kumquat` 线程，此时 ART/Binder/Tokio/`VideoServer` 均已多线程运行，改写全局 `environ` 构成真实 UB。
- **更优设计 / 修复方案**：通过 `stream_renderer_init` 配置参数或 C++ 桥接传参，彻底移除运行期 `set_var`/`remove_var`。

#### [P1][资源泄漏 / 生命周期 & 更优雅 RAII 组合] `start_display_stack` 部分失败未回滚，且 `RunningSession`/`NativeDisplaySession` 缺少 `Drop`
- **位置**：`runtime/display/native/src/session.rs:276-285, 420-576`、`bridge/android_window_bridge.cpp:101-141`
- **现状与根因**：`KmsServer::start`（L506）、`AgentBridge::start`（L519）、`InputHub::start`（L543）失败 `?` 早退时未回收 `Arc::into_raw(video_frames)` 与 C++ 全局 `gExternalAhbResolver`；且 `RunningSession`/`NativeDisplaySession` 均无 `Drop`（因 `gExternalAhbMutex` 保护覆写且未提前 `Arc::from_raw`，仅造成资源/线程泄漏而不触发 UAF，红队校准为 P1）。
- **更优设计 / 修复方案**：定义零成本 RAII 类型 `struct ExternalAhbResolverGuard(*const VideoFrameStore)`（`Drop` 内注销回调并 `Arc::from_raw`），按结构体字段声明顺序（逆序析构：`kms` → `input` → `agent` → `presenter` → `kumquat` → `resolver_guard`）交由 Rust 编译器生成析构链，直接删除 `cleanup_failed_stack`、`resolver_owner: Mutex<Option<usize>>` 与全部手写回滚分支。

#### [P0][单包 OOM DoS] Kumquat `handle_submit_3d_packet` 未校验 `num_in_fences` 上限
- **位置**：`runtime/display/native/src/kumquat_client.rs:231-248`
- **现状与根因**：L238 直接 `Vec::with_capacity(cmd.num_in_fences as usize)`，客体单包即可触发宿主机 `DisplayRole` 进程 OOM abort。
- **更优设计 / 修复方案**：限制 `num_in_fences <= 64`（与 `SCM_RIGHTS` 上限一致）并改用 `try_reserve`。

#### [P0][原生 `AImage*` Use-After-Free（二轮深审新增）] `OwnedVideoImage` 未持有 `VideoImageReader` 强引用
- **位置**：`runtime/display/native/src/video/image_reader.rs:287-316, 433-450`、`conn.rs:528-566`、`store.rs:94-123`
- **现状与根因**：销毁或重建解码器时 `VideoImageReader::drop` 直接调 `AImageReader_delete`，而按 Android NDK 契约这会立即使所有未释放 `AImage*` 失效；若 KMS 或 `copy_nv12_to_fd` 仍持有 `Arc<OwnedVideoImage>`，后续读取或析构调 `AImage_delete` 触发 `libmediandk.so` UAF 崩溃。
- **更优设计 / 修复方案**：将 `reader` 封装为 `Arc<ImageReaderHandle>` 并由每个 `OwnedVideoImage` 克隆持有，确保 `AImageReader_delete` 晚于所有 `OwnedVideoImage` 释放。

#### [P1][所有权泄漏 / 停机竞态 / Tokio 阻塞 / 状态失步 / 资源泄漏]
1. **Kumquat 缺失 `ctx_id` 与 `syncobj` 所有权绑定**：`kumquat_client.rs:314-476`、`kumquat_sync.rs:45-63` → 校验 `self.contexts.contains(&ctx_id)` 并在 `ClientConnection` 记录 `owned_syncobjs` 于 `Drop` 统一清理。
2. **停机 `abort()` 不等待导致 teardown 竞态**：`kms/server.rs:231-242`、`kms/input.rs:112-123`、`kms/agent.rs:189-205`、`session.rs:318-365` → 改为取消通知 + 有界 `await JoinHandle`，确保 `pending_fence_task` 及所有 gfxstream 访问结束后再 `kq.stop()`。
3. **Tokio 异步任务及持锁期间同步 `poll(100ms) × 10`**：`kms/seqpacket.rs:180-219`、`video/conn.rs:579-614`、`kms/input.rs:275-286` → 合并两处重复 SEQPACKET 代码为统一 `AsyncFd::writable()` 异步发送，并在解锁后发送。
4. **`SurfaceControlPresenter` 事务未 `apply` 先改槽位状态**：`presenter/surface_control.rs:387-400` → 先 `ensure_fallback_slot` 成功再 `detach_unused_slots`。
5. **3 处错误路径泄漏（外加 1 处 P2）**：`syncobj_registry.rs:139-171`（`mmap` 泄漏 → 封装 `MappedSyncPage`）、`presenter/egl_shader.rs:41-43, 59-118`（`OffscreenTarget` 与 `EGLImageKHR` 泄漏）、`video/instance.rs:210-263`（提前 `pop_front` 失败吞掉 V4L2 capture 槽位）；另 `video/image_reader.rs:208-224`（P2，先将 `fence_fd` 包成 `OwnedFd` 再判 `raw_img.is_null()`）。
6. **`KmsServer` 未排空过期 `ready_commit_rx` 且同步/异步 Commit 竞态（二轮深审新增）**：`kms/server.rs:305-308, 319-322, 344-348, 417-429`、`kms/state.rs:534-543` → `abort()` 旧 fence 任务未排空 channel，且 `wait_fds.is_empty()` 同步提交未中止旧 `pending_fence_task`，旧帧完成时会覆写 `self.in_flight` 致 `FLIP_COMPLETE` 永久丢失。应引入单调 `commit_gen` 并在同步路径中止旧任务。
7. **`VideoDecoder::flush()` 未排空 `AImageReader` BufferQueue（二轮深审新增）**：`video/instance.rs:205-221, 317-357` → seek 后旧已渲染帧残留导致与新 `awaiting_images` 永久错位一帧，应在 `Flush` 返回后循环排空 `self.reader`。
8. **`rosetta_gfxstream_acquire_ahb` 锁外对非拥有 `AHardwareBuffer*` 执行 `acquire` 构成跨线程 UAF 竞态（三/四轮跨边界新增）**：`bridge/android_window_bridge.cpp:61-81`（对照 `3rdparty/gfxstream/host/frame_buffer.cpp:4618-4628`、`color_buffer.cpp:687-700`、`kms/state.rs:243-248, 499-516`）→ `exportColorBuffer` 返回非拥有裸指针并立即释放 `m_lock`，而 `VsyncPresenter` 仅持裸 `cb_handle`，`ServerState` 在断连/`handle_dirty_fb`/`submit_prepared` 路径可先于 VSYNC 线程释放 `OwnedBackendBuffer`。应在 `rosetta_gfxstream_acquire_ahb` 内先 `fb->openColorBuffer(cb_handle)` 临时持引用，完成 `exportColorBuffer` + `AHardwareBuffer_acquire` 后再 `closeColorBuffer`。
9. **外部视频 AHB 懒导入与 `VideoFrameStore::release` TOCTOU 竞态致 `ColorBuffer`/AHB 永久泄漏（三/四轮跨边界新增）**：`video/store.rs:94-153`（对照 `3rdparty/gfxstream/host/frame_buffer.cpp:4205-4240`）→ `ensureExternalColorBuffer` 未持 `m_lock` 调用 `resolveExternalAhb` 将 `imported_to_gl` 置 `true` 后解锁，若 `VideoFrameStore::release` 赶在 `importColorBuffer` 插入 `m_colorbuffers` 前执行 `close_color_buffer` 会被静默忽略，随后插入的 `ColorBuffer` 与硬件视频 AHB 永久泄漏。应将 `m_lock` 前移覆盖 `resolveExternalAhb` + `importColorBuffer`（锁序单向无死锁）。

#### [P2][性能与文件规模] 每帧重复导出 3D AHB；2D 上传 64 KiB 栈分配；5 个文件超 600 行
- **位置**：`surface_control.rs:90-96, 237`（627 行）、`presenter/ahb_2d.rs:453`（改为结构体复用 `Vec<u8>`）、`session.rs`（995 行）、`kms/state.rs`（888 行）、`viewport.rs`（640 行）、`video/conn.rs`（614 行）；另二轮深审补充：`presenter/{egl_shader.rs:49-128,surface_control.rs:387-440,surface_control_api.rs:208-216}`（`OffscreenRing` 复用 AHB 未等 SF `fallback_slot` release fence）与 `kms/state.rs:479-502`（`handle_dirty_fb` 未将旧 dumb FB 移入 `pending_release`）。

---

### 6.3 `runtime/display/activity-native/`（Rust + NDK `GameActivity` C FFI）

#### [P1][并发竞态 / 丢包卡键 / 手势状态机]
1. **`detach_input_channel` 分两次加锁存在 TOCTOU**：`bridge.rs:58-64` → 在同一次 `inner.lock()` 内完成 `release_all` 与 `channel_fd = None`。
2. **`FdPacketSink::send_packet` 遇 `EAGAIN` 静默丢包致卡键/卡触控**：`android_runtime.rs:231-244` → 区分可丢弃移动包与不可丢弃状态变更包，为后者引入有界队列 + `ALooper` `ALOOPER_EVENT_OUTPUT` 按需监听。
3. **`PointerEngine` 手势 Bug**：`pointer.rs:327-364, 582-592` → `handle_secondary_down` 拦截 `Phase::WaitAllUp`；3→2 指抬起时同步重算 `two_last_span` 防止缩放瞬跳。

#### [P2/P3][边界 / IME 哨兵 / `Drop` / 去重与拆分]
- `evdev.rs:96-125`、`engine.rs:399-415`（P2）：`EvdevBatch` 超过 255 事件（>63 组合键）时自动分段 flush，避免 `self.count as u8` 截断。
- `ime.rs:169-198`：计算 `del_before_u16` 时剥离未发送给客体的 `\u{200B}` 哨兵，避免整段替换多删 1 字符。
- `bridge.rs:12-30, 203-209`：为 `DisplayActivityBridge` 实现 `Drop` 调用 `self.queue.close()`。
- 抽离 `pointer.rs`（742 行）与 `multitouch.rs` 重复的 `LongPressTimer` / `ThreeFingerTracker`；拆分 `android_runtime.rs`（704 行）与 `engine.rs`（662 行）。

---

## 第七章：客体图形栈与 x64 兼容层（Rust / C / Shell / JS / Python）

> **客体命名边界核查**：运行期可见面（路径 `/mnt/asl/`、`/run/asl/`、二进制、共享库、D-Bus、XIM）严格遵守 `asl`/`ASL`；仅存 2 处构建期/未打补丁常量残留（P2）：`guest/xta64/src/lib.rs:25` 的 `INTERP_SLOT_MAGIC = b"ROSETTA_XTA64_INTERP_V1\0"`（建议与 `xta64-elf-patch` 同步改为 `ASL_XTA64_INTERP_V1\0`）与 `guest/graphics/agent/build.rs:22-41` 的 `ROSETTA_PROTO_ROOT`/`ROSETTA_AGENT_PROTO`。

### 7.1 `guest/graphics/`（Rust / Shell / JS / Python）

#### [P1][Bug / UB / 并发 / 资源耗尽]
1. **`gbm_bo_map` 硬编码 4 Bpp 导致 16F 偏移错与 NV12/P010 越界 UB（Rust）**：`gbm/src/map.rs:116-118` → 在 `gbm/src/drm.rs:186-244` 建立单一只读 **`FormatInfo` 真值表**（`{ virgl, planes, bpp, plane0_bytes, uv_height_div }`），统一收口 `format_to_virgl`/`format_plane_count`/`format_bpp`/`format_plane0_stride_and_size` 及 `gbm_bo_map` 像素偏移（配合 `checked_mul`/`checked_add` 校验 `end_off <= bo_ref.size`），一次性消除 5 处分散格式分支。
2. **`asl_gbm_surface_acquire_back_fd` 失败永久丢失 Ring 槽位（Rust）**：`gbm/src/surface.rs:285-299` → 先 `front()` + `gbm_bo_get_fd` 成功后再 `pop_front()` 迁移状态。
3. **`libasl-gles.so` 与 `libasl-egl.so` 均在运行期惰性调用 `libc::setenv` 触发多线程 POSIX UB（Rust）**：`gles/src/lib.rs:96-117`、`egl/src/backend.rs:115` → `.init_array` 在 `dlopen` 场景同样处于多线程期；正确根治是在客体会话启动脚本预先导出 gfxstream 环境变量，库内仅 `getenv` 消费并删除两处运行期 `setenv`，同时抽取两处重复的 `library_dir`/`sibling_dir` 探测。
4. **`egl/src/display.rs` 持全局 `REG` 锁调原生阻塞 EGL 且跨 FFI `unwrap()`（Rust）**：`egl/src/display.rs:287-297, 307-347`、`egl/src/platform/{surfaces,device,image}.rs`、`desktop_gl.rs:151` → 持锁仅 `mem::take` 句柄，释放 `REG` 后再调原生 EGL；统一安全解锁与 `if let Some(f)`。
5. **`va_export_surface_handle` 解锁导出 dma-buf 未 pin `cap_index`（Rust）**：`vaapi/src/picture.rs:521-537` → 复用 `CapturePinGuard`（对齐 `image.rs:368-378`）。
6. **`login1` 日志汇与 `wl_ime` 剪贴板无上限派生阻塞 OS 线程（Rust）**：`agent/src/login1.rs:459-481`、`agent/src/wl_ime.rs:320-336, 349-356` → 注意 `--session-broker` 使用 `zbus::block_on` 而非 Tokio，`wl_ime` 运行在独立 OS 线程未持有 Tokio `Handle`；应分别改为：`login1` 复用 `zbus`/async-io（或原子并发上限），`wl_ime` 将剪贴板管道设 `O_NONBLOCK` 直接接入自身 `poll` 事件循环（或显式传入主线程 Tokio `Handle`）并加读写超时。
7. **`asl-desktop-session`（最新改动扩大 / 新增）**：(a) 移除 `run_session()` 后，`:291-294` 的 `kill "${IBUS_PID}" "${AGENT_PID}"` 缺陷已扩大到所有启动分支（非 GNOME 下 `IBUS_PID=""` 导致漏杀 `asl-guest-agent`，且 `:121-125` 残留死代码）；(b) `ASL_SESSION_USER` 降权未隔离继承自 root 的 `XDG_CONFIG_HOME`/`XDG_DATA_HOME`/`XDG_CACHE_HOME`/`XDG_RUNTIME_DIR`（`:37-41, 218, 232-234, 284-286, 317-335`），可能误 `chown -R` root 目录或降权后无权写入；(c) 非 root 启动时未 `unset ASL_SESSION_USER`，导致 `login1.rs:84-98` 写出 `UID`/`USER` 失配（P2）。
8. **`xim_server::connect_x11` 陈旧 cookie 死循环（最新改动新增）**：`agent/src/xim_server.rs:104-146, 351-370` → `find_xauth_cookie_for_display` 仅返回首个候选，失败后直接 `return Err` 既不遍历其余 `xauth_*` 也不回退 `RustConnection::connect(Some(display))`，导致 XIM 每秒死循环重试；另 `parse_local_display`（`:42-54`）未校验 host 前缀，将远程 TCP `DISPLAY` 误判为本地 UNIX 套接字（P2）。

#### [P2][防御加固 / Shell & JS / 协议语义 / 性能 / 去重与文件规模]
- `vaapi/src/driver.rs:176-179`：`get_driver(ctx)` 返回 `Option<&'a AslVaDriver>` 防御 `vaTerminate` 后误用。
- `egl/src/platform/surfaces.rs:291-321`（最新改动新增）：`QuerySurface(EGL_BUFFER_AGE_EXT)` 在 surfaceless context 下对 `EGL_NO_SURFACE` 误判 `0 == 0` 返回 `EGL_TRUE`（应先拦 `s.is_null()` 返 `EGL_BAD_SURFACE`），且 `:315` 在 FFI 边界 `unwrap()`。
- `egl/src/platform/image.rs:220-239, 346-378`：YUV 格式返回 `external_only = EGL_TRUE`；`collect_pairs` 用 `u32::try_from(k)` 拒绝高位截断。
- `gbm/src/bo.rs:190-220`：多平面 `GBM_BO_IMPORT_FD_MODIFIER` 通过 `fstat` 校验 `fds[1..]` 与 `fds[0]` 同内核对象，不同则返回 `ENOTSUP` 而非静默丢弃。
- `vaapi/src/v4l2.rs:450`：移除逐帧 `refresh_capture_geometry()` 冗余 ioctl，仅在 `streamon` 和 `SOURCE_CHANGE` 刷新。
- `assets/share/gnome-shell/extensions/asl-bridge@asl.local/extension.js:46-49, 74-88`（JS）：保存并清理 `_suppressTimerId`，在 `disable()` 和重复 `SetClipboard` 时 `GLib.source_remove`。
- **二轮深审补充（P2）**：`egl/src/window.rs:81-90` & `wayland.rs:330-332`（`WaylandWindow::next_frame` 二次读取 `display.size()` 致并发 resize 时 `wl_buffer` 与 `Buffer` 尺寸失配，应透传快照 `size`）；`agent/src/wl_ime.rs:471-496`（`zwp_input_method_v2::Event::Done` 无条件 `mem::take` 清空 `surrounding`，应改 `Option<(String, usize)>` 仅在收到 `SurroundingText` 时更新）。
- **去重与超限拆分**：`egl/src/wayland.rs`（720 行）、`vaapi/src/picture.rs`（619 行）、`agent/src/wl_ime.rs`（741 行，合并 `ext`/`wlr` 镜像剪贴板状态机并抽公共 `poll_fd_with_wake`）；抽离 6 处重复 EGL 属性解析与 2 处 `sync_file` 导入；`pack_bundle.py:190-225`（Python）用 `realpath` 解析 SONAME 替代 34 处硬编码补丁版本号。

---

### 7.2 `guest/xta64/`（Rust + Box64 C）

#### [P1][信号竞态] `callback::dyna_call` 在同步返回浮点状态前过早清除 `floating_live` 与 `CURRENT_RUN`
- **位置**：`guest/xta64/src/callback.rs:72-81`（对比 `run.rs:115-119`、`signals.rs:49-59`）
- **更优设计 / 修复方案**：将 `sync_returned_floating(...)` 移至清除 `floating_live = 0` 与恢复 `CURRENT_RUN` 之前（加 `compiler_fence(Ordering::Release)`）。

#### [P1][UB / 并发竞态] `bridges::note_bridge` 存在 `rip <= 1` 下溢/空指针解引用，且与 `free_bridge` 存在无锁槽位复用撕裂竞态
- **位置**：`guest/xta64/src/bridges.rs:84-91, 107-122, 163-185`（对照 `contracts/shim-abi/src/lib.rs:177-189`）
- **更优设计 / 修复方案**：改用 `checked_sub(1)` 并拒绝 `pc == 0 || pc == u64::MAX`；槽位复用需与 `shim` 读侧契约同步改造（因 `EXECUTION_BRIDGE_SLOTS = 4096`、`PROBES = 8`，不可仅加永久墓碑以免频繁 `dlopen`/`dlclose` 耗尽探测链，应配合安全点/纪元整表回收或原子版本号校验）。

#### [P2][FFI 健全性与去重] `exports::FreeBridge` 缺 `unsafe`；`run::run` 与 `callback::dyna_call_slow` 重复单步执行状态机
- **位置**：`guest/xta64/src/exports.rs:48-52`、`run.rs:101-123`、`callback.rs:105-128`
- **更优设计 / 修复方案**：`FreeBridge` 标为 `unsafe extern "C" fn`；提取统一 `step_execution` 收口双份状态机（一并根治浮点同步顺序分叉）。

---

## 第八章：开发者工具、构建系统与桥接工具（Python / Starlark / Kotlin / Go / Rust）

### 8.1 `devtools/cli/`（Python）

#### [P0][并发安全 / Win32 句柄 UAF] `NamedPipeConn`/`NamedPipeServer` `close()` 与 `read()`/`accept()` 存在 HANDLE Use-After-Close 竞态
- **位置**：`devtools/cli/src/devtools_cli/npipe_win.py:235-285, 351-370, 434-499`
- **现状与根因**：`read()`/`accept()` 释放锁后裸持 `handle`/`_cancel_event`/`_stop_event` 执行 `ReadFile`/`WaitForMultipleObjects`，而 `close()` 仅拿 `_write_lock`（`read()` 不拿）即直接 `DisconnectNamedPipe` + `CloseHandle`。
- **更优设计 / 修复方案**：引入 in-flight I/O 引用计数 + `_lock`：`close()` 仅置 `_closed` 并触发 `SetEvent` + `CancelIoEx`，由最后一个离开的持有者统一 `DisconnectNamedPipe` 与 `CloseHandle`。

#### [P1][HTTP/2 协议缺陷 / 连接泄漏]
1. **HTTP/2 漏确认 padding 流控字节 & 正常关闭强发 `RST_STREAM(CANCEL)`**：`h2_connect.py:114, 135-145, 298-313`、`commands/docker.py:374-380` → 对 `flow_controlled_length - len(data)` 立即确认；跟踪双向 `END_STREAM` 清理 `_streams`，正常收尾不发 `RST_STREAM`。
2. **`H2ConnectPool._acquire` 与 `docker.py:_on_conn` 取消窗口连接泄漏**：`h2_connect.py:418-436`、`commands/docker.py:250-266` → 对取消的 `dial` 挂 done callback 关闭同 tick 已完成的 `writer`；`_on_conn` 同步 `active_conns.add(conn)`。
3. **Docker 隧道远端异常/写失败时本地客户端永久挂起（二轮深审新增）**：`commands/docker.py:351-380` → `_remote_to_local` 异常仅取消 `conn_cancel`（只关 `stream`），未关闭 `local` 也未取消阻塞在 `local.read()` 的 `_local_to_remote`。应包装双侧为独立 `Task`，任一侧失败/退出立即关闭 `local` 并取消另一侧。
4. **`H2ConnectStream.read()` 取消时泄漏 `get_task` 与 HTTP/2 流控窗口（二轮深审新增）**：`h2_connect.py:101-120` → `finally` 只取消 `can_task` 未取消 `get_task`，外部取消后残留 `get_task` 会偷取下一帧并丢弃且永不 `ack_data`。应在 `finally` 中同步取消 `get_task` 并处理已消费帧。

#### [P2][资源清理 / 状态机 / CLI 语义]
- `commands/runsc.py:31-135, 239-282`、`session.py:164-178, 308-312`：在 `EdgeSession.run()` 外层 `finally` 兜底关闭 `_AsyncStdinInput` 并按需惰性创建（单次短命 CLI 退出由 OS 回收，定 P2）；另 `commands/runsc.py:51-53`（二轮新增）`_enqueue` 中 `is_closed()` 与 `call_soon_threadsafe()` 存在 TOCTOU，改 `try/except RuntimeError`。
- `session.py:328-332, 352-383`、`click_go.py:64-71`：保存 `_release` 后台 task 强引用；`start_rejected` 时置 `terminal = True`；`GoBoolFlag` 隐式支持 `--no-<name>` 对齐 Go `flag` 后写覆盖前写语义。

---

### 8.2 `bazel/` 与根构建配置（Starlark / Python）

#### [P1][约定违背] `bazel/overlays/` 违反通用命名铁律，硬编码 `@rosetta` 与 `/mnt/asl/...`
- **位置**：`bazel/overlays/box64.BUILD.bazel:2`、`pulseaudio.BUILD.bazel:2, 234-235, 554`、`mesa_linux_zink.BUILD.frag:24, 1538`
- **更优设计 / 修复方案**：跨仓引用主仓规则统一改为 `@@//`；`execinfo`/`ltdl_stub` 与 `DEFAULT_DRIVER_DIR` 直接通过 repo rule 参数注入（不新增多余的全局 `label_flag`/`string_flag`）。

#### [P2][跨平台 / 门禁 / 传递依赖 / 解析器]
- `.bazelrc:49`、`bazel/status/workspace_status.sh:1-25`：通过 `--enable_platform_specific_config` 为 Windows 宿主提供 `.cmd`/PowerShell 替代脚本。
- `bazel/rules/deb_packages.bzl:157-167`、`remote_deps.bzl:16-29`：首次解析缺失 `facts` 时使用 `block = False` 并发下载并在校验后 `mctx.delete(...)` 清理探针文件（repo rule 不必强塞第二套封闭 Python，避免违背禁止重复 Python 铁律）。
- `bazel/rules/elf_audit.bzl:16, 41-46, 63`：全仓 21 处调用均为 `ANDROID_MIN_SDK = 29`，直接删除不起作用的伪参数 `api_level`（而非建假想多版本查表）。
- `bazel/rules/hilt.bzl:92-97`：`classpath_jars` 改用 `dep[JavaInfo].transitive_runtime_jars` 覆盖跨多层模块的 Hilt 基类。
- `bazel/lint/no_duplicate_deps.py:108-120`、`bazel/lint/py_lint.py:59-67, 100-103`、`bazel/rules/uv_lock.bzl:21-108`：`no_duplicate_deps` 用 `ast.parse` 递归解析 `include()`；`py_lint` 仅在类型注解上下文提取字符串符号并接入 `_always_terminates`；`uv_lock.bzl` 按 `{ ... }` 切分内联表并以 `(name, version)` 索引。
- **二轮深审补充（P2）**：`bazel/rules/detekt.bzl:47-53`（`if friends:` 对 `depset` 恒为真且漏加 `friends` 到 `runfiles`）；`bazel/rules/hosted_abi.bzl:44-57` & `tools/hosted-abi/main.go:60-90`（改传显式 `-src` 列表替代扫目录）；`bazel/rules/apk_audit.py:24-30`（补齐 `p_offset % 0x4000 == p_vaddr % 0x4000` 16 KB 同余校验）。
- **P3 整洁项**：`bazel/rules/unpack_deb.py:20-21, 118`（`lstrip("./")` 可改为 `removeprefix("./")` + `lstrip("/")`，现用模式均无根级点文件，红队校准为 P3）。

---

### 8.3 `tools/`（Kotlin / Go / Rust）

#### [P2][工具正确性 / 性能 / 去重 / 原子性]
- **Go `tools/device` 统一 `d.shell(...)` 收口**：`tools/device/adb.go:20-38, 63-66, 75, 84-94, 104, 111-125` → 同文件已有带 `quote(argv)` 与 `TrimSpace` 的 `d.shell(...)`，但 `open`/`close`/`apkPath`/`installed`/`push`/`owner` 绕开它手拼 `d.output("shell", ...)`（当前仅 3 处硬编码调用，红队校准为 P2）；统一改调 `d.shell(...)` 净减代码，顺手在 `open()` 的 `chmod` 失败路径回滚 `rm -rf d.dir`。
- **Kotlin `SplashPortraitsMain`**：`tools/apk-packer/SplashPortraitsMain.kt:23-31` → 校验正方形、按 `size` 降序排序后再渐进减半缩放，断言 `ImageIO.write` 返回 `true`。
- **Kotlin `LintBridgeMain.prepareManifest`**：`tools/lint-bridge/LintBridgeMain.kt:159-198` → 改用 JDK `DocumentBuilderFactory`（禁外部实体）DOM 插入 `<uses-sdk>`，避免自闭合带属性 `<manifest .../>` 或注释破坏 XML。
- **Go `tools/device`**：`build.go:102-153`、`install.go:21, 31, 48-52` → 合并为单次 `bazel build --build_event_json_file` 读取产物，消除冗余 `cquery` 与 4 次 Bazel 启动。
- **Kotlin 5 个 JVM Bridge**：`tools/bridge-common/BridgeSupport.kt:44` 及 `ksp2/hilt/lint/apk-packer` → 抽取 `ArgParser` 消除 5 份手写参数解析，`zipDeterministic` 显式用 `StandardCharsets.UTF_8`，`Ksp2BridgeMain` 参数化 Room suppress 规则并处理 BOM。
- **Kotlin `BazelIdeSync.materializeGenerated`**：`tools/gradle-bridge/src/main/kotlin/buildbridge/BazelIdeSync.kt:349-362` → 先解包到临时目录再原子替换 `.ide/generated`。
- **未审工具目录补充（二轮深审校准 P2）**：`tools/golangci-driver/main.go:155, 300-335`（消除硬编码 `./runtime/core/sentry/...` 改为按 manifest 推导，不再静默吞掉 `MatchFile`/`ParseFile` 错误）；`tools/erofs-packer/main.go:277-289, 331-343`（`addTree` 正确保留符号链接与空目录，失败路径调 `w.Close()`）；`tools/xta64-bindings/src/execution.rs:55-58, 103-105, 131`（检查 `write_to_file` 返回的 `bool`，裸文件名跳过 `create_dir_all("")`）。
- **测试镜像与离线工具（最新改动新增）**：`tests/desktop/plasma-mobile/Dockerfile:62` 中 `su -s /bin/sh user -c ... || true` 缺少 `-` 或显式 `HOME=/home/user`，`HOME` 仍为 `/root` 导致 `plasma-mobile-envmanager --apply-settings` 静默失败；`tools/shim-cache-dict/src/main.rs:2, 247` 注释/日志仍残留旧 `dict.rs` 与 `shc2_avg=` 文案（P3）。
- **P3 整洁项**：`tools/xta64-elf-patch/src/elf.rs:179-188, 240-242`（缺 `DT_STRTAB` 加固与 `checked_mul`/`checked_add`，顺手清理过时 `zig cc` 注释；仅处理本仓 Clang/LLD 产物，红队校准为 P3）。

---

## 第九章：自有 `3rdparty/` Fork 提交与覆盖补丁专项审计

> **审查范围**：仅审计组织 fork 子模块 `rosetta` 分支的自有提交及 `bazel/overlays/*.patch`，全部经红队源码交叉复审去噪；`3rdparty/platforms`（`431b20b`）、`3rdparty/sys`（`02f23df`）与 `bazel/overlays/khronos_api.patch` 核查零缺陷。

### 9.1 `3rdparty/buildkit`（`412cc86ad..HEAD`）与 `3rdparty/moby`（`54cd494d0b..HEAD`）

#### [P0][Android seccomp `SIGSYS` 进程崩溃] `buildkit` `computeBlobChain` 漏拦 `NeedsComputeDiffBySelf` 触发宿主机 `unix.Mount(2)`
- **位置**：`3rdparty/buildkit/cache/blobs.go:232-247`（commit `5187ec9af`）
- **现状与根因**：自有提交通过 `overlayDiffSupported()` 禁用了 L177 的 overlay diff，但漏掉了 L232 的 `NeedsComputeDiffBySelf(comp)` 分支。当导出使用 `zstd`、`estargz` 或带自定义压缩级别的 `gzip` 时，该分支调用上游未打 Android 补丁的 `containerd/v2/plugins/diff/walking` → `containerd/v2/core/mount.WithTempMount` → `mount_linux.go` 中的 `unix.Mount(2)`（不经过 `3rdparty/sys/mount`），在 Android App seccomp 下直接发 **`SIGSYS` 终止整个守护进程**，根本走不到下方 `sr.cm.Differ` 回退。
- **更优设计 / 修复方案**：将 L232 条件收窄为 `if desc.Digest == "" && !isTypeWindows(sr) && overlayDiffSupported() && comp.Type.NeedsComputeDiffBySelf(comp)`，让 Android 统一走 `sr.cm.Differ`。

#### [P1][句柄泄漏 / 数据竞争 / 路由残留] `buildkit` 与 `moby` 3 项已复核高危缺陷
1. **`buildkit` `localMounter.Mount()` 返回 `EPERM` 时泄漏底层 `release` 句柄**：`3rdparty/buildkit/snapshot/localmounter_android.go:19-44`（commit `5187ec9af`）→ 对多层 overlay 快照先调 `lm.mountable.Mount()` 持有了 `release` 后直接返回 `EPERM` 未释放（调用方仅在 `err == nil` 时 `defer Unmount()`），且 `Unmount()` 未置空 `lm.mounts`。返回 `EPERM` 前应释放并清零 `lm.release`/`lm.mounts`，`Unmount()` 同步置空 `lm.mounts`。
2. **`moby` 3 处无锁并发裸读 `ctr.State.Running` 构成 Go 数据竞争**：`3rdparty/moby/daemon/export_android.go:24`、`containerfs_android.go:73, 106`（commit `5e194fd7c0`）→ `ContainerExport`、`ContainerExecCreate` 与 `ContainerExecStart`（`execSetPlatformOpt` 在 `ec.Container.Lock()` 之前）均未持 `ctr.Lock()` 裸读 `ctr.State.Running`。`export_android.go:24` 改用 `ctr.State.IsRunning()`；`getUserFromFS`/`readContainerFileOptional` 增加 `running bool` 参数区分已持锁/未持锁调用方，避免重入 `ctr.Lock()` 死锁。
3. **`moby` 断网时接口先被移除致网关与静态路由永久残留**：`3rdparty/moby/daemon/libnetwork/osl/route_android.go:109-121`（commit `036d47fddc`）→ `releaseOSSboxResources` 先 `i.Remove()` 从 `n.iFaces` 移除接口，随后 `RemoveStaticRoute`/`UnsetGateway`/`UnsetGatewayIPv6` 调 `programRoute(..., add=false)` 查不到接口提前报错返回，跳过清理 `n.gw`/`n.gwv6`/`n.staticRoutes`。比照同文件 `programDefaultRoute:203-208`，在 `programRoute` `!ok && !add` 时返回 `nil`。

#### [P2][权限与统计校准]
- `3rdparty/buildkit/solver/llbsolver/mounts/secretmount_android.go:38`（`5187ec9af`）：无 owner 读位的 `--mount=type=secret,mode=0040` 在 Android 无 `CAP_DAC_OVERRIDE` 下致 Sentry 打开报 `EACCES`，应 `os.Chmod(fp, mode|0o400)`。
- `3rdparty/moby/daemon/stats_android.go:17-42`（`b9d6efcd83`）：`uint64(now.Nano()) * uint64(cpuNum)` 在 Android big.LITTLE 核心热插拔下线/上线时导致 `SystemUsage` 非单调下溢或尖峰，应按 `(nowNs - prevBootNs) * uint64(cpuNum)` 单调积分。

---

### 9.2 `3rdparty/gvisor`（`477588b4b..HEAD`，12 个自有提交）

#### [P1][`inotify` 损坏 / `execve` 语义破坏 / 内存泄漏] 3 项已复核高危缺陷
1. **overlay dentry LRU 淘汰销毁存活文件的 `inotify` watch**：`3rdparty/gvisor/pkg/sentry/fsimpl/overlay/overlay.go:1126-1128, 1180-1186`（commit `d8baeef0a`）→ 已缓存 dentry 挂上 watch 后归零时 `checkDropLocked` 直接 `return` 未 `uncacheLocked()`，`evictLocked` 仅判 `refs == 0` 即 `destroyLocked` → `HandleDeletion` 误发 `IN_IGNORED`。应在 watch 保护分支补 `d.uncacheLocked()`，并在 `evictLocked` 检查 `d.vfsd.IsDead() || d.watches.Size() == 0`。
2. **`execve` 不可逆点后 `AT_EXECFD` 安装/写栈失败返回旧镜像而非 `SIGKILL`**：`3rdparty/gvisor/pkg/sentry/kernel/task_exec.go:361-375`（commit `2cda14094`）→ 已杀光兄弟线程、清空定时器与信号处理表后，若 `EMFILE` 或 `CopyOut` 失败仍 `doSyscallError(err)` 返回已被破坏的旧地址空间，应改为 `PrepareGroupExit(SIGKILL)`。
3. **`vfork`/`posix_spawn` + `execve` 切换地址空间未清理旧 `AddressSpace` 进程名致永久泄漏**：`3rdparty/gvisor/pkg/sentry/kernel/task_exec.go:425-433`（commit `83f7af96b`，联动 `platform/asl/process_name.go:33-75`）→ 替换 `t.image` 前未对 `oldImage` 的 `oldAS` 调用 `RemoveProcessName(groupID)`，导致常驻父进程 `oldAS.nameGroups` 无界单调增长。应在覆盖 `t.image` 前若 `oldImage.MemoryManager != r.image.MemoryManager` 则调用 `oldObserver.RemoveProcessName(groupID)`。

#### [P2][TOCTOU / Checkpoint / 边界一致性]
- `3rdparty/gvisor/pkg/sentry/fsimpl/eventfd/eventfd.go:210-226`（`28403ac1c`）：导入阻塞宿主 eventfd 在持 `efd.mu` 时 `NonBlockingPoll` → 阻塞 `unix.Read` 存在 TOCTOU 持锁阻塞风险，应比照 `Signal()` 解锁后再轮询/读。
- `3rdparty/gvisor/pkg/sentry/fsimpl/overlay/filesystem.go:1583-1617`（`d8baeef0a`）：`OCIWhiteouts` 下 `RenameAt` 先删目标 `.wh.<newName>` 后上层重命名失败未恢复白出，致下层文件复活。
- `3rdparty/gvisor/pkg/sentry/kernel/task_image.go:60-61`（`2cda14094`）：`execFD`/`execFDValueAddr` 标 `state:"nosave"`，`siblingExitStop` 窗口 Save/Restore 后 `AT_EXECFD` 退化为 `0`。
- `3rdparty/gvisor/pkg/sentry/loader/loader.go:299-347`（`2cda14094`）：`BinaryFormats.Match` 按路径重载解释器未重置 `*args.RemainingTraversals`，深符号链接链易误报 `ELOOP`。
- `3rdparty/gvisor/pkg/sentry/fsimpl/sys/custom.go:46-49, 84-105`（`2207a5345`）：`dynamicFile` 含闭包且未接入 `stateify`（`virtgpu/uevent.go:65-69` 已挂载 3 个 `Dynamic` 文件，触发 Checkpoint 失败）；`applyCustomSysfs` 覆盖同名预填子目录会泄漏旧 inode 引用。

---

### 9.3 `3rdparty/gfxstream`（`d5932aa77..HEAD`）与 `bazel/overlays/mesa_guest_vulkan.patch`

#### [P1][SPIR-V 非法输出 / 同步丢失 / 死锁与竞态] 6 项已复核高危缺陷
1. **SPIR-V `OpAccessChain` 改写为 `OpCopyObject` 时指针类型 ID 失配**：`3rdparty/gfxstream/host/vulkan/spirv_struct_io_lower.cpp:563-571, 691-708`（commit `39ab47f0d`）→ `pIt->second.second > rc.instIdx` 时分配新 `newPtrId`，`OpCopyObject {w[1], w[2], leaf.varId}` 违背结果与操作数类型 ID 严格一致要求，在高通 GPU 产出非法 SPIR-V。应改为零索引 `OpAccessChain {w[1], w[2], leaf.varId}`。
2. **SPIR-V `missingDecorations` 回插 `OpDecorate` 漏停 `OpTypeVoid`/`OpTypeFunction`**：`3rdparty/gfxstream/host/vulkan/spirv_struct_io_lower.cpp:742-755`（commit `39ab47f0d`）→ 把 `OpDecorate` 插进类型声明段内部，破坏 SPIR-V §2.4 段顺序。停止条件应覆盖全部类型/常量 opcode（`19..39`、`41..52`）。
3. **`VkSubmitInfo2` 降级 `& 0x7fffffffULL` 静默丢弃高位管线阶段且漏判 `value == 0` timeline**：`3rdparty/gfxstream/host/vulkan/vk_decoder_global_state.cpp:10582-10605`（commit `0d32abc85`）→ 低位+高位混合掩码丢弃 `COPY`/`BLIT`/`INDEX_INPUT`/`PRE_RASTERIZATION_SHADERS` 等同步阶段致 GPU 数据竞争；等待值为 `0` 的 timeline semaphore 漏挂 `VkTimelineSemaphoreSubmitInfo`。应显式降级映射高位阶段并按信号量类型判定 `hasTimeline`。
4. **Mesa `on_vkQueueSubmitTemplate` 单 `exportFence` 跨通道异步竞态与无锁并发提交**：`bazel/overlays/mesa_guest_vulkan.patch:971-1025` → 虽有宿主 `externalFencePool` 承接不致物理 fence UB，但 ASG 与 `DRM_IOCTL_VIRTGPU_EXECBUFFER` 跨通道异步，下一帧 `vkResetFences` 可抢在上一帧 `SyncThread` `acquireSyncFdFence` 前换绑 `boxed_fence` 致错绑或卡死；且释放 `mLock` 后多线程信号同一 timeline semaphore 会并发竞争同一 `exportFence`。应改为受 `mLock` 保护的 `exportFence` 池。
5. **Mesa `submitCount > 1` 前置合并全部 DRM syncobj 等待致批次内依赖死锁**：`bazel/overlays/mesa_guest_vulkan.patch:847-896, 933-946` → `pSubmits[0]` signal `S@t`、`pSubmits[1]` wait `S@t` 时，循环在提交前阻塞等待 `S@t` 必然死锁。应按批次逐批等待与提交。
6. **Mesa Vulkan 1.1 宿主仅导入用 timeline semaphore 创建失败且缺 CPU timeline API 拦截**：`bazel/overlays/mesa_guest_vulkan.patch:608-625, 757-791, 1038-1049` → 仅对 `EXPORT_OPAQUE_FD` 剥离 `VkSemaphoreTypeCreateInfo`，导致仅用于 `vkImportSemaphoreFdKHR` 的 timeline semaphore 透传给 VK 1.1 宿主失败；且未拦截 `vkWaitSemaphores`/`vkSignalSemaphore`/`vkGetSemaphoreCounterValue`。

#### [P2][边界加固 / 性能与异常清理]
- `3rdparty/gfxstream/host/gl/gles2_dec/gles_v2_decoder.cpp:702-720, 759-774`（`e24a857d1`）：`uploadFromSharedStaging` 补齐 `dataLen >= requiredBytes` 与 `GL_PIXEL_UNPACK_BUFFER == 0` 防御校验；`guest/GLESv2_enc/GL2Encoder.cpp:2846-2857` 回绕等待检查 `flushToHost()` 返回值避免断管道死等。
- `3rdparty/gfxstream/host/vulkan/spirv_struct_io_lower.cpp:127-140, 223-235, 597-607, 627-637`（`39ab47f0d`）：遇未列举接口修饰符（`Component`/`Index`/`PerVertexKHR` 等）回退 `return false` 而非静默丢弃；`OpEntryPoint` 补 `wordCount < 4` 守卫。
- `bazel/overlays/mesa_guest_vulkan.patch:167-177, 418-455, 574-596`：`on_vkWaitForFences` `waitAll == VK_FALSE` 混合等待避免仅 `t = 0` 轮询一次 `tempSyncWaits`；`gfxstream_vk_CreateDevice` 异常路径清理克隆的 `device->base.sync`；`syncMappedMemoryRanges` 避免持全局 `mLock` 执行 `DMA_BUF_IOCTL_SYNC`。

---

### 9.4 `3rdparty/mobileglues`（`e341beb..60d8956`）与 `3rdparty/oboe-rs`（`7ea2b9b..c2c2935`）

#### [P1][EGL 生命周期破坏 / 符号劫持 / GLSL 破坏] `mobileglues` 3 项已复核高危缺陷
1. **`glXGetProcAddress` 惰性初始化在混用路径下误 `eglTerminate` 宿主 `EGL_DEFAULT_DISPLAY`**：`3rdparty/mobileglues/MobileGlues-cpp/egl/context.cpp:184-200`、`egl/loader.cpp:62-74, 166-175`、`glx/lookup.cpp:50-54`（commit `60d8956`）→ 若应用先经 `libEGL.so.1` 初始化默认 display 再直接调 `glXGetProcAddress`（未走 `desktop_gl.rs` `IN_MG_INIT`），`destroy_temp_egl_ctx` 调 `mg_display_release(dpy, true)` 返回 `true` 并销毁应用活跃 display。在 `MG_NO_PUBLIC_EGL` 下 probe 清理路径不应调用 `egl_eglTerminate`。
2. **`glXGetProcAddress` 优先查 `RTLD_DEFAULT` 在 `RTLD_LOCAL` 下被全局 `libGLESv2.so` 劫持且缺判空**：`3rdparty/mobileglues/MobileGlues-cpp/glx/lookup.cpp:50-74`（commit `86521dc`）→ `desktop_gl.rs:158` 以 `RTLD_LOCAL` 加载 `libmobileglues.so`，若进程全局存在 `libGLESv2.so` 将绕过 MobileGlues；且 `name == nullptr` 会触发 `std::string(nullptr)` UB。应先判空并优先查 `self_handle`。
3. **遗留 GLSL 降级 `has_identifier` 不跳过注释且 `gl_FragColor`/`gl_FragData` 冲突占用 `location = 0`**：`3rdparty/mobileglues/MobileGlues-cpp/gl/glsl/glsl_for_es.cpp:789-843`（commit `2175839`）→ 注释或普通变量含 `location` 误关 `strip_auto_io_locations`；注释/死分支提及另一内置输出时同时向 `location = 0` 注入 `mg_gl_FragColor` 与 `mg_gl_FragData[4]` 致编译失败。应去注释匹配并互斥注入。

#### [P2][多线程同步与 FFI 加固]
- `3rdparty/mobileglues/MobileGlues-cpp/gl/shader.cpp:34, 69-125, 149-185`（`2175839`）：`shader_original_sources` 为无锁全局 map，应加 `std::mutex` 保护。
- `3rdparty/oboe-rs/src/audio_stream_callback.rs:248-332`、`audio_stream_base.rs:104-171`、`audio_stream.rs:357-362, 557-561`、`AudioStreamWrapper.cpp:4-7`（`ed99e97`）：当前 `runtime/audio/native` 调用路径无 panic 且单线程启动，但作为 FFI 包装仍应加固 `num_frames < 0` / 空指针与 `catch_unwind`、移除枚举 getter `.unwrap()`、经虚函数转发 `getBufferSizeInFrames()`，并将 `AudioStreamShared_clone` 的 `*newSharedStream = *sharedStream` 改为 placement new。

---

### 9.5 `3rdparty/arcane`（`e48ad82dc..ad54b4cc3`，10 个自有提交）

#### [P1][状态失效丢失] `scheduleRootInvalidate()` 在 `invalidate` 进行中直接丢弃后续失效通知（含 `401`）
- **位置**：`3rdparty/arcane/frontend/src/routes/+layout.ts:80-99`（commit `7b37499db`）
- **现状与根因**：导航期间多个 `rootData` 并发后台刷新；当其他查询先触发 `invalidate(ROOT_DEPENDENCY)` 且新 `load` 已读取旧 session 缓存时，紧随到达的 `sessionBootstrapQuery` `401` 拒绝因 `if (rootInvalidatePending) return;` 被静默丢弃，会话失效后未触发登出跳转。
- **更优设计 / 修复方案**：增加 `rootInvalidateQueued` 标志，在 `.finally()` 复位 `rootInvalidatePending = false` 后若已排队则补跑一次 `scheduleRootInvalidate()`。

#### [P2][后端一致性 / Chromium 83 CSS 降级 / 前端状态抖动]
- **Go 后端**：`backend/internal/container/service.go:531-539`（`0d2c64271`，`guardSelfContainerLifecycle` 应先本地比对 `CurrentContainerID()`，inspect 非 `NotFound` 错误直接返回而非 fail-open）；`backend/internal/image/children/patch/service.go:184-187, 776`（同步改用 `IsLocalImageRefForAPIVersion`）。
- **Chromium 83 兼容层**：`frontend/legacy-webview/css.mjs:96, 114-126, 146-164, 372-391`（恢复 `expandResidualIs` 复合选择器排序避免 `.foosvg`/`::after:hover`；用 AST 移除 `:not(.does-not-exist)`/`:not(#does-not-exist)` 并在为空时补 `*`；预处理拍平 `:not(:is/where(...))`；`lowerComparisons` 用 `decl.cloneBefore` 保留 Chromium 79–110 原生 `max()/min()/clamp()`）；`frontend/legacy-webview/html.mjs:41-46`（`script()` 补 `el.onerror = done` 防加载失败卡死白屏）。
- **前端实时状态**：`frontend/src/lib/components/rosetta/engine-stats.svelte.ts:19-33`（用局部 `active` 标记隔离旧 WS 异步 `onClose`）；`frontend/src/routes/(app)/containers/[containerId]/+page.svelte:460-481`（3 秒 `setInterval` 改串行 `setTimeout` 避免 Display 徽章乱序回退 `Starting`）。

---

## 第十章：跨模块共性架构治理与优先修复路线图

### 10.1 第一阶段：P0 紧急止血（16 项，经四轮红蓝对抗收敛坐实）

| 序号 | 模块 | 语言 | 核心问题 |
|---|---|---|---|
| 1 | `framework/worker` | Kotlin | `ServiceBinding.call` 捕获泛化 `CancellationException` 误杀全集群健康 Worker |
| 2 | `framework/bionic-compat` | C | `bionic_compat_backtrace_symbols`（API 29–32）未夹紧 `snprintf` 致无符号下溢与堆越界写 |
| 3 | `runtime/core/sentry/decorfs` | Go | `Host.Scrub` 遍历部分失败未清 `scan`，误删存活 l2s 实体并清空存活文件元数据 |
| 4 | `runtime/core/sentry/decorfs` | Go | `openRestrictedPath` / `searchRestrictedAncestor` 违反全局桶锁升序引发 ABBA 死锁 |
| 5 | `runtime/core/sentry/extensions` | Go | `ExportFencesHostFD` 在 `SCM_RIGHTS` 发送前提前 `DecRef` 导致跨进程 FD Use-After-Free |
| 6 | `runtime/core/sentry/extensions/v4l2` | Go | `videoClient.close()` 未持 `sendMu` 即 `unix.Close(fd)` 致 `SendMsgRights` Host FD UAF |
| 7 | `runtime/core/sentry/pkg/engine` | Go | `(*task).Start` 并发/重试 `stdio[0]` Panic |
| 8 | `runtime/core/sentry/pkg/engine` | Go | `runBuildkitProcess` `p.Start` 失败时 `ioSet.Wait()` 与 `task.Delete()` 顺序倒置死锁 |
| 9 | `3rdparty/buildkit` | Go | `cache/blobs.go:232` `NeedsComputeDiffBySelf` 走未打补丁 `containerd/v2/core/mount` 触发 Android seccomp `SIGSYS` |
| 10 | `runtime/core/shim/backend` | Rust | `x64_keeps_deferred` 误含 `UCOMIS*`/`COMIS*`/`PTEST`/`VTESTP*`，破坏后续 `RFLAGS`/`ADC`/`ROL`/`ROR` |
| 11 | `runtime/core/shim/backend` | Rust | `x64_push_flags` 仅测 `w22 & 0xfff`，忽略 `BitTest`/`CMPXCHG8B/16B` 延迟补丁压入陈旧 `RFLAGS` |
| 12 | `runtime/core/shim/frontend` | Rust | `CRC32 r64/r32, r/m8`（`0F 38 F0`）在 `REX.W`/`66` 下源宽度误解码为 8B/2B（算错且越界读） |
| 13 | `runtime/display/native` | Rust | `OwnedVideoImage` 未持有 `VideoImageReader` 强引用，销毁解码器触发 `AImage*` 原生 UAF |
| 14 | `runtime/display/native` | Rust | `init_kumquat` 在多线程工作线程调用 `std::env::set_var`/`remove_var` 触发 POSIX UB |
| 15 | `runtime/display/native` | Rust | `kumquat_client` `handle_submit_3d_packet` 未校验 `num_in_fences` 上限致单包 OOM |
| 16 | `devtools/cli` | Python | Win32 `NamedPipeConn`/`NamedPipeServer` 句柄 Use-After-Close 竞态 |

### 10.2 第二阶段：高杠杆优雅重构与系统性工程战役

1. **“删代码同时根治 Bug” 的 9 项高价值架构重构**：
   - `app/dashboard/`：`DashboardHost` 收口为 `BrowserSurfaceState` + `ViewportState` 两个 `MutableStateFlow`，删去 `pendingInteractive`/`pendingPaused` 等 7+ 暂存字段与 `DashboardBrowser` 双份镜像，同步把 `DashboardLaunchScreen`/`DashboardRestoreScreen`/`DisplaySessionClient` 布尔泥潭收敛为 `sealed interface` 状态机。
   - `shim/cache/store.rs`：单一 `current_gen: AtomicU64` 替代 3 字段 + Seqlock 重试循环（同时免疫撕裂读与写者 OOM 卡死）。
   - `display/native/src/session.rs`：`ExternalAhbResolverGuard` + 字段析构顺序替代 `Mutex<Option<usize>>` 与手写 `cleanup_failed_stack`。
   - `runtime/core/android`：`EngineRole` / `EngineContainerHost` 构造注入 `daemonReady` + `AtomicReference<WorkerHost?>`，删双状态与双 `lateinit`。
   - `framework/worker`：`WorkerTree.reserveWithPressure` 改用 `MutableStateFlow<Long>` 版本号，删除冗余 `occupiedCount()` SQL 预检。
   - `gateway` ↔ `engine/internal/network`：合并 `ServeTCP` / `UDPForwarder`，净删 ~140 行重复网络代码并一处修复两处缺陷。
   - `virtgpu/kms_atomic.go`：统一 `buildWireCommitLocked` 显式/隐式 fence 导出出口，净删 ~25 行并结构化锁死引用计数。
   - `guest/graphics/gbm/src/drm.rs`：单一 `FormatInfo` 真值表收口 5 处分散格式匹配，根治 `gbm_bo_map` 16F/NV12/P010 越界 UB。
   - `tools/device/adb.go`：全部 `adb shell` 调用统一收口到已有的 `d.shell(...)`，净减代码并消除转义遗漏。
2. **协程 / Goroutine / Tokio 优雅关闭与死亡感知战役**：
   - 补齐 `EngineContainerHost.exec` 与 `RunscCommand.exec` 的 `DeathRecipient`、`DisplaySessionClient` 的 `onBindingDied` & `DisplayControl` 死亡监听、`KmsServer`/`InputHub`/`AgentBridge` 有界 `await` 停机、`network.Host.Close()` `proxyWG` 等待。
3. **跨语言契约与命名边界收口战役**：
   - `contracts/proto`（`DescriptorKind`、清理 `shim-abi` 越界常量）、`contracts/shim-abi`（补齐溢出校验、强类型枚举、`#![no_std]`）、`bazel/overlays/`（`@@//` + repo 参数消除 `@rosetta` 与 `/mnt/asl` 硬编码）、`guest/xta64`（`INTERP_SLOT_MAGIC` 去 `ROSETTA_` 前缀）。
4. **超 600 行文件拆分与大样板消除战役**：
   - 全仓当前共有 **38 个非测试生产文件超过 600 行**（最突出：`virtgpu/kms_ioctl.go` 1180 行、`display/native/src/session.rs` 995 行、`shim/frontend/x64/simd.rs` 982 行、`hosted/files/table.go` 900 行、`display/native/src/kms/state.rs` 888 行、`virtgpu/kms_atomic.go` 838 行、`shim/ir/vector.rs` 806 行、`shim/frontend/x64/operation.rs` 769 行），结合 `compact_layout.rs` 去镜像（-450 行）、`BinderDeathTracker` 抽取、`DisplayPreferences` `StateFlow` 化、EGL 属性解析与 `wl_ime` 剪贴板去重一并治理。
