# 全仓代码简化、去重与过度防御审计清单（Agent 执行上下文）

本文件属于 `docs/todo/`，记录基于提交 `cc1e5d72`（全语言严格代码质量门禁落地后）对全仓手写源码进行的穷尽式审计、5 路交叉复核、**全量性能项 `git log --follow` 历史溯源**及**框架零阉割内部优化重审**的最终结论，供后续代理按波次直接实施；全部实施完成或明确放弃后按仓库约定删除。

## 1. 审计范围、两条强制红线与总览

- **覆盖范围**：全仓全部手写 Kotlin/Android、Go、Rust、Python、Starlark/Bazel、AIDL 源码（排除 `3rdparty/` 子模块、构建期生成代码及刻意贴近上游的 `runtime/core/sentry/pkg/sentry/platform/systrap`）。
- **两条强制红线**：
  1. **通用框架零功能阉割原则（`framework/startup`、`framework/uds`、`framework/worker`）**：通用框架为未来调用方预留完整能力与公开契约。**严禁以“当前生产零调用”为由删除框架功能、公开 API、扩展点或 `java.net.Socket` 契约**；仅允许在 100% 保留功能与公开契约的前提下，做内部实现简化、去重、提速与并发/资源泄漏修复。
  2. **性能与底层模块历史溯源原则**：全部 **49 项**可能影响性能或运行时行为的条目均已逐文件执行 `git log --follow`（跨 `86b502e3` 目录迁移）并核对引入 commit，逐项标注 **历史安全级别**：
     - **`SAFE`**：确认无历史性能/竞态/兼容性设计意图，可直接按方案简化；
     - **`CAUTION`**：历史上为特定性能优化、并发竞态或平台兼容引入，**必须严格遵守标注的历史提交不变量并复跑指定测试/基准**；
     - **`REJECT`**：历史上经真机实测验证的关键性能优化机制，简化会导致严重回退，已移入附录禁止触动（如 `Go-1`）。
- **最终统计**：原 8 路审计 110 项 + 框架零阉割重审新增 6 项（`FW-N1`～`FW-N6`）= **116 项**；剔除 **14 项整项驳回**与 **4 项局部红线**后，最终入单 **102 项**（**P0 9 项 / P1 39 项 / P2 54 项**）。

| 批次 | 覆盖模块 | 评估数 | 驳回数 | 入单数 | P0 | P1 | P2 |
|---|---|---:|---:|---:|---:|---:|---:|
| Batch 1 | `framework/*`（含新增 6 项）、`devtools/*`、`tools/*` | 39 | 3 | **36** | 3 | 13 | 20 |
| Batch 2 | `bazel/*`、`guest/graphics/{egl,gbm,gles}/`、`guest/xta64/`、`contracts/*`、`runtime/*/android/`、`app/*` | 33 | 6 | **27** | 2 | 10 | 15 |
| Batch 3 | `runtime/core/sentry/`、`guest/graphics/vaapi/`、`runtime/audio/native/`、`tests/bench/a64bench/`、`tests/devtools/` | 20 | 5 | **15** | 1 | 7 | 7 |
| Batch 4 | `runtime/display/native/` | 10 | 0 | **10** | 2 | 4 | 4 |
| Batch 5 | `runtime/core/shim/` | 14 | 0 | **14** | 1 | 5 | 8 |
| **合计** | **全仓手写源码** | **116** | **14** | **102** | **9** | **39** | **54** |

### 推荐执行波次

1. **Wave 1（真实资源泄漏 Bug 与 `SAFE` 级独立 P0）**：`FW-N1`、`FW-2`、`FW-4`、`FW-7`、`FW-N2`、`DT-9`、`DT-15`、`AA-1`、`Rust-1`、`RD-1`、`RD-2`、`BG-6`。
2. **Wave 2（`CAUTION` 级热路径优化，须严格遵守历史不变量与专项验证）**：`BG-1`、`SH-2`、`SH-1`、`SH-4`、`SH-7`、`SH-8`、`BG-2`、`BG-3`、`RD-4`、`RD-6`。
3. **Wave 3（跨模块与包内高收益去重）**：`DT-1`/`DT-3`/`DT-4`/`DT-5`/`DT-8`/`DT-10`/`DT-11`/`DT-18`/`DT-19`、`BG-13`/`BG-14`/`BG-15`、`AA-2`/`AA-3`/`AA-4`/`AA-7`、`Go-2`/`Go-3`/`Go-4`、`Rust-2`～`Rust-5`、`RD-3`/`RD-5`、`SH-3`。
4. **Wave 4（P2 局部清理与框架内部精简）**：`FW-1`/`FW-3`/`FW-6`/`FW-8`/`FW-9`/`FW-10`/`FW-13`/`FW-N3`～`FW-N6` 及各模块 P2；每批提交前运行 `bazel test --build_tests_only //...` 与 `bazel build //app:rosetta_debug //app:rosetta_release`。

---

## 2. P0 — 真实泄漏 Bug / 高收益热路径 / 死代码清理（9 项）

### P0-1 (`FW-N1` · NEW · SAFE) `ParcelCancellableContinuation.invokeOnCancellation` 快完成竞态导致 Binder `DeathRecipient` 泄漏
- **位置**：`framework/worker/runtime/src/main/kotlin/com/github/rosetta/worker/parcel/ParcelCancellableContinuation.kt:37-67`，配合 `framework/worker/ksp/src/main/kotlin/com/github/rosetta/worker/ksp/AsyncBinderProcessor.kt:188-194`
- **问题证据**：KSP 生成的 `@AsyncBinder` stub 先 `scope.launch { cont.resumeWith(...) }` 再调 `cont.invokeOnCancellation { job.cancel() }`。业务方法快速完成时 `resumed` 已置 `true` 且 `unlink` 已跑完，随后 `invokeOnCancellation` 仍执行 `linkToDeath(death, 0)` 并回调 `onCancelToken`，该 `DeathRecipient` 永久不再 `unlink` 直至客户端进程退出。
- **不删功能方案**：在 `invokeOnCancellation` 入口加 `if (resumed.get()) return`，并在 `clientDeath = death` 赋值及 `linkToDeath` 后复检 `if (resumed.get()) { unlink(binder, death); clientDeath = null; return }`。
- **预计收益**：根除高频异步 Binder RPC 的 `DeathRecipient` 泄漏与多余一次 `oneway onCancelToken` 事务，零 API 变化。

### P0-2 (`DT-9` · PASS · SAFE) `tools/ksp2-bridge` 手写脆弱 JSON 解析器处理 Bazel Persistent Worker 协议
- **位置**：`tools/ksp2-bridge/Ksp2BridgeMain.kt:274-340`
- **问题证据**：手写字符串扫描解析 Bazel JSON Worker 请求，存在 `"requestId"` 子串误匹配 Bug。
- **简化方案**：改用仓库已引入的 `kotlinx.serialization.json` 解码 `WorkRequest` / 编码 `WorkResponse`，删除手写解析器。
- **预计收益**：净删 ~55 行脆弱解析代码，根除协议误解析 Bug。

### P0-3 (`DT-15` · PASS · SAFE) `tools/device` `runGoTests` 的 N+1 次 Bazel 调用
- **位置**：`tools/device/gotest.go:62-77`、`tools/device/build.go:63-108`
- **历史溯源**：`37cd144d` 迁移至纯 Bazel 时的实现疏漏，无隔离或行为依赖。
- **简化方案**：扩展 `bazelBuild` 一次返回 `target -> outputPath` 映射，删除循环内的重复 `bazelBuildSingle`。
- **预计收益**：多目标 Go 设备测试构建阶段从 N+1 次 Bazel 降至 1 次。

### P0-4 (`BG-1` · PASS · CAUTION) `guest/graphics/egl` 热路径每帧触发 `dlopen("libmobileglues.so", RTLD_NOLOAD)`
- **位置**：`guest/graphics/egl/src/desktop_gl.rs:99-123`、`platform/surfaces.rs:205,217`、`platform.rs:369`（共 17 处调用）
- **历史溯源**：`b3b5fcb6`、`de8c38e0` 用 `RTLD_NOLOAD` 探测已加载的 MobileGlues 且不强制纯 GLES 应用加载，同时等待 `proc_init()` 完成后 `mg_egl_dispatch()` 返回非空。
- **简化方案**：热路径（`eglSwapBuffers` / `eglMakeCurrent` 等）改为纯 `AtomicPtr::load` 零系统调用读取已解析分发指针；在 `eglInitialize`/`eglChooseConfig`/`eglBindAPI`/`eglCreateContext`/`eglGetProcAddress` 保留 `RTLD_NOLOAD` 探测并在成功时写入缓存。
- **历史红线（CAUTION）**：**严禁**将“未加载”负结果永久缓存到 `AtomicBool`/`OnceLock`（`proc_init()` 期间会短暂返回空，且应用可延后 `dlopen("libGL.so")`），改动后须复验 MobileGlues。

### P0-5 (`AA-1` · PASS · SAFE) `IDisplayListener` 重复广播状态且携带 4 个死参数
- **位置**：`IDisplayListener.aidl:5-11`、`DisplayRole.kt:292-314`、`DisplaySessionClient.kt:106-124`、`DisplayActivity.kt:70-71,334-376`
- **历史溯源**：`3fa7b2ca`、`623c857a` 演进残留冗余，无兼容性或性能回退风险。
- **简化方案**：删除 `onPointerLockChanged`/`onImeStateChanged`/`onIdleInhibitChanged`，仅保留 `onStateChanged` 与 `onClipboardChanged`，同步更新全部调用方。
- **预计收益**：状态广播 Binder IPC 减半，净删 ~45 行。

### P0-6 (`Rust-1` · PASS · SAFE) `tests/bench/a64bench` 残留 324 行零引用一次性调试子命令与重复 `fork`
- **位置**：`tests/bench/a64bench/src/main.rs:145-159,272-287,288-611`
- **简化方案**：删除 8 个无主一次性调试子命令（保留 `forkonly`/`forkloop`/`spinidle`/`dbt*`/`syscall-null`），收拢 5 处重复 `fork` 并修复 `procexe` `readlink` 残留字节 Bug（~335 行）。

### P0-7 (`RD-1` · PASS · SAFE) `runtime/display/native` 重复的 EGL/GLES FFI 声明与 52 个核心 API `dlopen`/`dlsym` 包装
- **位置**：`runtime/display/native/build.rs:16-17`、`src/probe/mod.rs:13-69`、`src/presenter/egl_api.rs:7-322`
- **历史溯源**：`739b72b2` 升 `minSdk=29` 清理了其余 `dlsym` 但遗留 `egl_api.rs`；`build.rs` 已直连 API 29 `EGL`/`GLESv2`。
- **简化方案**：52 个核心符号改 `extern "C"` 共用，仅保留 9 个扩展符号的 `eglGetProcAddress` 解析（~200–220 行；`probe`/`egl_api` 均受 Android cfg 门控不影响宿主测试）。

### P0-8 (`RD-2` · REVISE · CAUTION) `runtime/display/native` 用已启用的 `rustix` 替换手写 `unsafe libc` POSIX 封装
- **位置**：`Cargo.toml:33`、`stream_renderer.rs:468-548`、`syncobj_registry.rs:53-128,575-592`、`video/image_reader.rs:487-497`、`video/conn.rs:598-610`、`vsync.rs:509-521`
- **简化方案**：替换为已启用的 `rustix` 安全调用（~100–110 行 `unsafe`）。
- **历史红线（CAUTION）**：保留 macOS 宿主测试 `pipe` 分支与 `mmap`/`munmap` `unsafe`，严格等价保持 `MSG_CMSG_CLOEXEC` 与 `EFD_CLOEXEC | EFD_NONBLOCK`。

### P0-9 (`SH-2` · PASS · CAUTION) `runtime/core/shim` `Aliases::usage()` ~450+ 行不可达 x64 IR 遍历且 `resident()` 逐指令堆分配
- **位置**：`backend/aliases/allocation.rs:8-20,70-93`、`usage.rs:12-610`、`usage/operands.rs:9-533`、`vector/upper.rs:55`、`compile.rs:53`
- **历史溯源**：`68cfcd64`（基于 `94c48bb3`/`f07a82f3`）将保留寄存器驻留扩展至全部 A64 产物，真机 LuaJIT workload 从 4.37s 降至 2.35s、fib 从 3.20s 降至 2.07s；入口限定 `isa == Isa::A64`，x64/MMX/Vector/VEX 分支为早期通用遍历遗留。
- **简化方案**：仅删除不可达的 x64/MMX/Vector/VEX 遍历（非 A64 IR 返回 `Err(CompileError::Unsupported(...))`）；将 `vector_usage` 迁入 `upper.rs` 收敛为纯 `u32` 位掩码；`Aliases::resident()` 合并为单趟扫描（~450+ 行）。
- **历史红线（CAUTION）**：严禁改动 `68cfcd64` 的 A64 驻留阈值与载体选择语义；复跑 `native::resident` 与 `aliases/usage` 测试并确认 `build.rs` 编译器指纹覆盖。

---

## 3. P1 — 中高收益去重、热路径优化与边界收敛（39 项）

### 3.1 `framework/*`（零功能阉割内部优化与 Bug 修复，4 项）
1. **`FW-2` [REVISE · SAFE] `framework/uds` 修复 `UnixServerSocket` `bind()`/`close()` 并发 FD 泄漏竞态**
   - 位置：`framework/uds/src/main/java/com/github/rosetta/uds/UnixServerSocket.kt:77-108,197-203`
   - 方案：保留全部 `UnixServerSocket` 与 `UnixServerSocketFactory` 能力；引入独立于 `acceptLock` 的 `stateLock` 保护 `bind()`、`close()` 及选项下发，根除 `bind`/`close` 并发导致的监听 FD 永久泄漏，并清理 3 处空 `.onFailure {}`。
2. **`FW-4` [REVISE · SAFE] `framework/uds` 修复 `UnixSocket` 超时残留 `conn`/中断处理与 3 处漏检状态守卫**
   - 位置：`framework/uds/src/main/java/com/github/rosetta/uds/UnixSocket.kt:150-261,343-359,492-526`
   - 方案：保留全部 `java.net.Socket` 与 AF_UNIX 扩展契约；`connect(timeout)` 超时或捕获 `InterruptedException` 时关闭并置空 `conn`、复核 `closed.get()` 防竞态；提取单一 `requireConnected()` 统一 7 处守卫（修复 `setFileDescriptorsForSend`/`getAncillaryFileDescriptors`/`getPeerCredentials` 漏检 `closed`/`connected`）；合并 `translateRead`/`translateWrite` 并清理 3 处空 `.onFailure {}`（~20 行）。
3. **`FW-7` [REVISE · CAUTION] `framework/worker` `WorkerManager.Connection` 改用 `async(SupervisorJob, LAZY)` 并防止 `SupervisorJob` 泄漏**
   - 位置：`framework/worker/runtime/src/main/kotlin/com/github/rosetta/worker/WorkerManager.kt:30-54,104-105,166-170`
   - 方案：以 `private val job = SupervisorJob(scope.coroutineContext.job)` + `scope.async(job, CoroutineStart.LAZY)` 替换手写 `CompletableDeferred + launch`，根除 `runCatching` 吞 `CancellationException`；**红线**：必须挂载 `ready.invokeOnCompletion { job.complete() }` 防止每次 Worker 启停在父 scope 永久泄漏未完成的 `SupervisorJob`。
4. **`FW-N2` [NEW · SAFE] `framework/startup` 修复 `TaskRegistration.getCompute()` 并发双重实例化竞态**
   - 位置：`framework/startup/core/src/main/kotlin/com/github/rosetta/startup/task/TaskRegistration.kt:22-28`
   - 方案：改用 `private val computeLazy = lazy(LazyThreadSafetyMode.SYNCHRONIZED) { provider() }`，确保脱离 Hilt 的任意并发调用下仍严格满足 single-flight 语义。

### 3.2 `devtools/*` & `tools/*`（9 项）
5. **`DT-1` [REVISE · SAFE]** `devtools/cli/src/devtools_cli/net_addr.py:10-85`：用标准库 `ipaddress` 替代手写 IPv4/IPv6 解析器（~65 行）。
6. **`DT-3` [PASS · SAFE]** `spec.py:121-136`、`commands/runsc.py:259-264`：消除 `os.open` + `os.fdopen` 冗余封装与异常路径双关 FD 隐患。
7. **`DT-4` [PASS · SAFE]** `devtools/cli/src/devtools_cli/click_go.py:34-126,132-163`：合并两遍扫描归一化与命令类样板重复（~45 行）。
8. **`DT-5` [REVISE · SAFE]** `adb.py`、`commands/docker.py`、`metrics.py`、`session.py`、`runsc_port_forward.py`：提取 `ExecResult` 错误格式化（3 处）、`asyncio.Server` 关闭（4 处）与端口解析（3 处，排除 `runsc_lifecycle.py` 信号号，~65–70 行）。
9. **`DT-8` [REVISE · SAFE]** `tools/{apk-packer,hilt-bridge,ksp2-bridge,lint-bridge}`：提取共享 `expandArgs`（6 份）、`FIXED_ZIP_TIME`（5 处）、`zipDeterministic`（2 处，~110–130 行）。
10. **`DT-10` [PASS · SAFE]** `tools/gradle-bridge`：合并 Task 基类 13 属性、`reSignApk`/`reSignAab`、`captureStdout`/`runCapture` 与 sourceSet 重置（~100 行）。
11. **`DT-11` [PASS · SAFE]** `tools/gobind-bazel/main.go` 与 `tools/hosted-abi/main.go`：抽取共享 Go 标准库索引与导出表加载器（~55 行）。
12. **`DT-18` [PASS · SAFE]** `tools/device`：收拢散落的 `shell`/`run-as` 包装与 3 处借壳调用 `(&upstreamRun{d: b.d}).installed(...)`（~45 行）。
13. **`DT-19` [PASS · SAFE]** `tools/device`：复用包内已有 `waitUntil`/`writeJSON`/`readJSON` 与统一 `runsc` 清理块（~50 行）。

### 3.3 `bazel/*` & `guest/graphics/{egl,gbm,vaapi}/`（8 项，已历史溯源）
14. **`BG-2` [PASS · SAFE]** `guest/graphics/egl/src/wayland.rs:466-509`（修正路径，非 `platform/wayland.rs`）：`867d03a8` 已固定 `MAX_SWAPCHAIN_SLOTS = 6`（修复 120 Hz 钉死 76 FPS），将 3 个每帧 `Vec` 改为栈上定长数组 `[T; MAX_SWAPCHAIN_SLOTS]` 零风险。
15. **`BG-3` [REVISE · SAFE]** `guest/graphics/egl/src/{platform.rs,platform/surfaces.rs,platform/config.rs,display.rs}`：合并单次 EGL 调用内重复 `REG.lock()`（保持调用 `window.lock()`/后端 FFI 前释放 `REG`）。
16. **`BG-6` [PASS · SAFE]** `guest/graphics/gbm/src/bo.rs:193-209`：修复 `623c857a` 笔误 `expected_planes.max(4)` → `min(4)`，恢复单平面格式平面数上限校验。
17. **`BG-13` [REVISE · SAFE]** `bazel/toolchains/{ndk,android_sdk}/extensions.bzl`：合并重复工具函数与四份排除表，修复 Windows Python 路径漂移（~150–180 行）。
18. **`BG-14` [PASS · SAFE]** `bazel/rules/jvm_proto.bzl:6-212`：合并两个代码生成规则近百行逐字重复（~90 行）。
19. **`BG-15` [PASS · SAFE]** `bazel/` `apk_audit.py`/`aab_audit.py` 与 `apk_pack.bzl`：抽取重复审计逻辑（~80–100 行）。
20. **`Rust-2` [REVISE · CAUTION]** `guest/graphics/vaapi/src/{driver.rs,picture.rs,image.rs}`：`Surface` 4 扁平字段收敛为带载 `SurfState` 枚举（~40 行）；**历史红线**（`65799c54`）：保留 `Idle` 态 `owner_ctx: Option<VAContextID>`、`va_destroy_context` 清理与读回锁序不变量。
21. **`Rust-3` [REVISE · CAUTION]** `guest/graphics/vaapi/src/{picture.rs,h264.rs,hevc.rs}`：拆分 `pack_frame` 借用消除每帧 `pic_bufs` 克隆与 7 次查表（~65 行）；**历史红线**（`65799c54`）：严格维持释放全局锁后再调用 `V4l2Decoder::submit_frame` 的并发不变量。

### 3.4 `runtime/*/android/` & `app/*`（4 项，已历史溯源）
22. **`AA-2` [REVISE · CAUTION]** `app` `DisplayPreferences.Snapshot` → `DisplayUiState` 消除 12 字段平铺拷贝与 3 处 `resolvedScale` 镜像（~45 行）；**历史红线**（`025afaff` UI p50 1.40ms）：保持 `@Immutable`/`@Stable` 与 `@Stable interface Actions`，防破坏 Compose 跳过重组优化。
23. **`AA-3` [PASS · SAFE]** `app` `DisplaySessionClient.kt`：统一 7 处 `runOnUiThread` 与 `send` 辅助（~20 行）。
24. **`AA-4` [REVISE · CAUTION]** `runtime/core/android` `EngineContainerHost.kt`：合并双 Map（`sandboxes`/`containers`）与 3 处 FD 领养样板（~30 行）；**历史红线**（`71b012b9`）：保留 `workers()` 的 `distinctBy { it.rootID }` 与即时取消下移交 FD 的确定性关闭。
25. **`AA-7` [PASS · CAUTION]** `app` 提取 22 处重复按压缩放点击样板 & 合并 `RosettaTheme` 双份 `ColorScheme`（~120–150 行）；**历史红线**（`025afaff`）：按压缩放点击辅助**必须**将缩放值读取延后至 `graphicsLayer { scaleX = ...; scaleY = ... }` 绘制阶段，严禁在组合期读取导致重组风暴回退。

### 3.5 `runtime/core/sentry/` & `tests/devtools/`（4 项，已历史溯源）
26. **`Go-2` [REVISE · CAUTION]** `pkg/sentry/extensions/{v4l2,virtgpu}`：抽取跨扩展重复的宿主 FD 映射、sysfs、ABI 与 `SCM_RIGHTS`（~200–250 行）；**历史红线**（`aedab894`/`b1b15ccd`）：保留 `virtgpu` 多 fence `SYNC_IOC_MERGE` 与 `fdnotifier` epoll 唤醒语义，同步更新 `go_stateify`。
27. **`Go-3` [REVISE · CAUTION]** `pkg/engine` & `internal/layer`：抽取重复 tar 打包/解包与文件系统辅助（~150–200 行）；**历史红线**（`7aa70f63`/`46dd9f01`）：保留 `apply`/`extract` 的 `TypeDir`/`TypeLink`、`clampTime` 与 `mapHostErr` 差异。
28. **`Go-4` [PASS · SAFE]** `pkg/sentry/boot`：清理三份容器状态镜像、死字段 `virtgpuSocket`、冗余 `SetupCreds`、重复凭证构造与多余 `root*NS` 判空（~120–160 行）。
29. **`Rust-4` [REVISE · SAFE]** `tests/devtools`：重构夹具返回结构，消除 `Args[len-N]` 魔改与 `config.json` 往返读写（~100 行）。

### 3.6 `runtime/display/native/` & `runtime/audio/native/`（5 项，已历史溯源）
30. **`Rust-5` [PASS · SAFE]** `runtime/audio/native/src/activity.rs`：`6c2f4e0c` 迁移 Tokio `watch::channel` 后的残留包装，单线程 `ActivitySender` 移除 `Arc<Mutex<...>>`（~35–45 行）。
31. **`RD-3` [PASS · SAFE]** `runtime/display/native/src/presenter/egl_shader.rs:194-262`：`739b72b2` 已升 `minSdk=29`（强制 GLES 3.0+），删除不可达 GLES 2.0 降级路径（~35 行）。
32. **`RD-4` [PASS · CAUTION]** `runtime/display/native/src/presenter/ahb_2d.rs:459-467`：**历史红线**（`55f8efc7`）：保留 64 KiB `UNSEALED_STRIP_BYTES` L2 条带缓冲（防读回 WC gralloc 显存），仅改 `[MaybeUninit<u8>; UNSEALED_STRIP_BYTES]`（仅读 `pread_exact` 写入切片）消除零初始化并复跑 2D 脏区单测。
33. **`RD-5` [REVISE · CAUTION]** `runtime/display/native` 清理只写不读死字段与无效赋值（~30 行）；**红线**：严禁删除 `wayland/shell.rs:102-103` 的 `LayerRecord::{configured_w, configured_h}`。
34. **`RD-6` [PASS · CAUTION]** `runtime/display/native/src/video/`：移除两把冗余 `Mutex` 并合并 7 处 `get_decoder` 与 3 处 EOS 逻辑（~60 行）；**历史红线**（`6c2f4e0c`）：移除 `release_lock` 依赖 `state` 锁内 `awaiting_images.is_empty()` 单帧在途不变量，须复验硬解连续播放与快速启停防 BufferQueue 丢帧。

### 3.7 `runtime/core/shim/`（5 项，已历史溯源）
35. **`SH-1` [REVISE · CAUTION]** `runtime/signal.rs:182-197` 等：**历史红线**（`acbf8dd4`）：通用 `has_source_fixup()` 保持内核 `pthread_sigmask` 查询；仅对 `BirthMask::execution()` 独占掩码的托管执行线程提供受控快路径（配合 `Mask::block()` 置位）并将逐段/逐页循环判定外提；严禁采用 `blocked_depth`，复跑 `source_compare.rs:238-275`。
36. **`SH-3` [REVISE · CAUTION]** `ir.rs:34-557`、`src/ir/*.rs`、`target.rs:118`、`source.rs:92`、`recovery.rs:136`：移除 57 处未使用 `serde` derive（`f07a82f3` 批量添加遗留）；**白名单（必须保留的 14 个 `ir` 类型）**：`Width`、`Register`、`Value`、`Tls`、`Flags`、`Binary`、`CarryBinaryKind`、`UnaryKind`、`SimdWidth`、`VectorBinary`、`VectorCompare`、`VectorShift`、`VectorShuffle`、`VectorUnary` 及 `Artifact`/`RecoveryTable`/`Target`/`Source`/`ArtifactIdentity` 传递依赖。
37. **`SH-4` [PASS · CAUTION]** `runtime/cache.rs:303-453`：**历史红线**（`9a1c5ea1`、`7b51c6ff` 冷启动 17.4→13.1s）：保留全部启用态块编解码、`Cache::holds` 过滤与目录 `flock`；改为 `Option<ActiveCache>` 使禁用态零线程/零编码，启用态独占锁 FD 消除 `try_clone()` `dup`/`close`，保留禁用态 `flush()` no-op。
38. **`SH-7` [PASS · CAUTION]** `runtime/gate.rs:139-142`：**历史红线**（`8a54d818` 缺页重试）：仅删第 140 行与 `Self::read` 重合的只读 `resident(..., false)`，**严禁触动第 150–163 行 `write: true` 预触页**；复跑 `native::execution` 与 `source_compare`。
39. **`SH-8` [PASS · SAFE]** `backend/shadow.rs:473-485`、`hosted/state/run.rs:83-88`：`shadow_load` 字段解构消除 `.collect::<Vec<u32>>()`，`run.rs:85` 改栈数组 `[0u64; Frame::IC_LINES]` 消除 `.to_vec()`。

---

## 4. P2 — 局部冗余、框架内部精简与小规模去重（54 项）

### 4.1 `framework/*`（零功能阉割内部精简，11 项）
| 编号 | 裁决 | 位置 | 不删功能内部优化要点与约束 |
|---|---|---|---|
| `FW-1` | REVISE · SAFE | `framework/startup/core` 反死锁协程 5 文件 | 保留 100% `triggerBlocking` 与反死锁语义：移除单实现内部接口 `ContextElementInterceptor` 与 `O(N)` `fold`（直接 $O(1)$ 查 `MainDispatcherInterceptor` + `ContinuationInterceptor`）；简化 `MainDispatcherInterceptor.kt:31-35` `isImmediate`；去掉 `BlockingMainCoroutineDispatcher<T>` 泛型与 `asDelayable` 强转（~45 行） |
| `FW-3` | REVISE · SAFE | `framework/startup/core` `StartupReportFormatter.kt:11-227` | 保留全部文本/Mermaid/Chrome Trace 导出能力：提取 `ROW_FORMAT`、`appendMermaidClass`、`formatError`；`formatChromeTraceJson` 改为单 `StringBuilder` 流式直写消除中间 `ArrayList`（~25–30 行） |
| `FW-6` | REVISE · SAFE | `framework/startup/core` `TaskCompute.kt:33-41,142-171` | 清理 `private State.Failed` 6 个永不读取内部字段，并将失败采样移入 `session?.let`（**保留** `TaskRegistration.timeoutMs`） |
| `FW-8` | REVISE · SAFE | `framework/worker` `WorkerTree.kt:176`、`WorkerManager.kt:70-71`、`RoleFactory.kt:26-32` | 在 `RoleFactory` 统一 `IllegalArgumentException` 校验，删除 `WorkerTree.spawn` 无用查表（若冻结 `WorkerManager` 构造签名则保留参数或提供重载） |
| `FW-9` | REVISE · SAFE | `framework/worker` `SupervisorService.kt:41-50`、`WorkerTree.kt:54` | 合并 `readyGate + tree` 为单一 `CompletableDeferred<WorkerTree>`；`WorkerManager.store` 改 `internal val` 复用避免重复 `WorkerStore`（零公开 API 改动） |
| `FW-10` | REVISE · SAFE | `framework/worker` `ServiceBinding.kt:46` | 仅删除私有冗余标志 `reaping`（**红线**：保持公开方法 `awaitConnected()` 与 `intent.component` 判空不动） |
| `FW-13` | REVISE · SAFE | `framework/worker/ksp` `RosettaProcessProcessor.kt:152-160,202-227` | 删第 152 行冗余 `require` 使第 159 行精确报错可达；`buildString` 替代重型 DOM/Transformer XML 生成 |
| `FW-N3` | NEW · SAFE | `framework/startup/core` `StartupEngine.kt:79-87,104-138` | 提取 `private inline fun executeTrigger` 消除 `triggerBlocking` 与 `trigger` ~20 行重复遥测骨架 |
| `FW-N4` | NEW · SAFE | `framework/worker` `WorkerTree.kt:236-256`、`WorkerStore.kt:62` | `died()` 合并两次 `factories.get()`；`WorkerStore` 增加轻量 `readyIds()` 供 `reserveWithPressure` 跳过全表 JSON 反序列化 |
| `FW-N5` | NEW · SAFE | `framework/startup/ksp` `HiltTaskModuleEmitter.kt:243-265` | 合并重复的 `formatStringListLiteral` 与 `formatStringSetLiteral`（~12 行） |
| `FW-N6` | NEW · SAFE | `framework/uds/Utils.kt:29-33` | 删除 `rethrowAsIOExceptionCompat()`，直接调用 SDK API 21+ `ErrnoException.rethrowAsIOException()` |

### 4.2 `devtools/*` & `tools/*`（9 项）
| 编号 | 裁决 | 位置 | 简化要点与复核约束 |
|---|---|---|---|
| `DT-2` | PASS · SAFE | `devtools/cli/src/devtools_cli/io_util.py:49-50` | 用 `strip` 替代 `re.sub` |
| `DT-6` | PASS · SAFE | `devtools/cli` `runsc_port_forward.py:159-160`、`session.py:47,57-60` | 删死校验与简化过度泛化的 `close_stdout` |
| `DT-7` | PASS · SAFE | `devtools/android` `DevToolsProvider.kt:125-129` | 改用标准库 `stackTraceToString()` |
| `DT-12` | REVISE · SAFE | `tools/xta64-elf-patch/src/elf.rs:56-127,178-217,280-304` | 双遍 ELF 解析合并为单遍（~45 行） |
| `DT-13` | PASS · SAFE | `tools/xta64-elf-patch/src/main.rs:32-36` | 删除写盘后多余的 `fs::metadata` 长度复核 |
| `DT-14` | PASS · SAFE | `tools/xta64-bindings/src/execution.rs:96-107` | 去掉外部 `gofmt` 子进程调用 |
| `DT-16` | PASS · SAFE | `tools/device/audio.go:8`、`main.go:25` | 移除未使用工厂参数 `pkg` |
| `DT-17` | PASS · SAFE | `tools/device/upstream.go:241-248` | 用标准库 `slices.Contains` 替代手写 `contains` |
| `DT-20` | PASS · SAFE | `tools/device/box64bench.go:23` | 删除未使用常量 `benchFlags` |

### 4.3 `bazel/*`、`guest/*`、`contracts/*`、`runtime/*/android/`、`app/*`（15 项，已历史溯源）
| 编号 | 裁决 | 位置 | 简化要点与历史约束 |
|---|---|---|---|
| `BG-4` | REVISE · SAFE | `guest/graphics/egl/src/platform/image.rs` | 清理 `DmabufAttrs` 4 个死字段与重复属性对收集（~25–30 行） |
| `BG-7` | PASS · SAFE | `guest/graphics/gbm/src/surface.rs:132-158` | 消除 `gbm_surface_needs_free_buffers` 重复扫描槽位 |
| `BG-8` | REVISE · CAUTION | `guest/graphics/gles/src/lib.rs:36,154-169,226-251` | `override_GetStringi` 消除单元素 `Vec` 分配（**保留** `glGetIntegerv(GL_NUM_EXTENSIONS)` 避免越界触发 `GL_INVALID_VALUE`） |
| `BG-9` | REVISE · CAUTION | `guest/xta64/src/run.rs:31-41,46-68` | `CURRENT_RUN` 改用 `.get()`/`.set()` 删 `try_with`（~15 行；**历史红线** `93b3881d`：保留 `compiler_fence(Ordering::SeqCst)` 并复跑 Box64 信号测试） |
| `BG-10` | PASS · SAFE | `guest/xta64/build.rs:10-22,66-68,124` | 删死 `.allowlist_type("bridge_t")` 与无消费者环境变量回退 |
| `BG-11` | REVISE · SAFE | `guest/xta64` `xta64_payload` + `pack_payload.py` | 合并入 `bundle_tree`（需在 `stage_bundle.py` 加可选 `sha256sums`，~65 行） |
| `BG-12` | REVISE · SAFE | `bazel/rules/transitions.bzl:3-122` | 收敛 3 个单文件 transition 规则（~50–60 行；保留 `platform_binary`/`platform_target` 独立） |
| `BG-16` | PASS · SAFE | `guest/graphics/rules.bzl`、`cosmocc/extensions.bzl`、`elf_audit.py` | 清理零散 Starlark 样板与死分支（~55–65 行） |
| `BG-17` | PASS · SAFE | `contracts/shim-abi/BUILD.bazel:10-18` | 合并 `:sources` 与 `:rust_srcs` |
| `AA-5` | REVISE · CAUTION | `app` `DashboardLaunchScreen`/`DashboardRestoreScreen` | 提取重复帧循环 helper（~30 行；**历史红线** `a4b99551`/`025afaff`：保留 `onFrame(0f)` 预应用、首帧 `withFrameNanos` 时钟锚定与 `AndroidUiDispatcher.Main`） |
| `AA-6` | REVISE · SAFE | `app` `MainActivity` ↔ `DashboardHost` | 消除双份状态镜像（保留 `EngineRole`/`SentryRole` 现有字段） |
| `AA-8` | REVISE · SAFE | `app` `DisplaySettingsSheet.ValueSlider` | 改用稳定版 `Slider`（~15 行） |
| `AA-10` | REVISE · SAFE | `app` & `runtime` | 合并重复 `"display:"` worker 名拼接与 `logicalStatusText`（保留 `DisplayRole` 信任边界 `vulkanDriverPath` 校验） |
| `AA-11` | PASS · SAFE | `app` `ArcaneBootstrap.kt:268-269,289-290` | 删除死代码与 `@Suppress("UNREACHABLE_CODE")` |
| `AA-16` | PASS · SAFE | `app/benchmark` `StartupBenchmarks.kt:22` | 修正过时 KDoc 命令 |

### 4.4 `runtime/core/sentry/`、`guest/graphics/vaapi/`（7 项，已历史溯源）
| 编号 | 裁决 | 位置 | 简化要点与历史约束 |
|---|---|---|---|
| `Go-5` | REVISE · CAUTION | `pkg/hosted/host`（含 `stubhost_arm64.go:487`） | 删死字段 `GuestLo`、`ErrUnconfirmedBootstrap`（`a3c41acf` 后不可达）；合并 `Close`/`abort` 时**必须保留** `DetachAsync` 与 `AbortAsync` 区分以维持 `killArmed` 不变量（~30–40 行） |
| `Go-6` | REVISE · CAUTION | `pkg/sentry/fsimpl/decorfs` | 删除 `vfs_unlink.go`/`save_restore.go` 中 `381f5b55` 后的负缓存死分支（~15–20 行）；**历史红线**：`vfs_open.go` 的 `S_IFBLK` 防御纵深须确保块设备绝不落入 `openSpecialFile`（fail-closed 返回 `ENXIO`/`EPERM`），严禁删 `hostFile() == nil` 与 `childrenSet` |
| `Go-7` | REVISE · SAFE | `pkg/engine` | 复用 `assets.*Mount*` 与标准库 `tls.VersionName`（~20 行） |
| `Go-8` | REVISE · SAFE | `pkg/sentry/gateway/{publish,redirect}.go` | 合并同包重复 UDP 转发循环（~60–70 行；保留 `network/proxy.go` 独立） |
| `Rust-6` | REVISE · SAFE | `guest/graphics/vaapi/src/v4l2.rs` | 移除构造期已保证的 `V4l2Decoder.started` 检查（~15 行；确保 `open()` 失败时 `OutBuf::drop` 正常 `munmap`） |
| `Rust-7` | REVISE · CAUTION | `guest/graphics/vaapi` | 合并 `pinned_captures`/`deferred_requeues` 并立即构造 `CapturePinGuard`（~25 行；**历史红线** `65799c54`：保留引用计数归零时触发延迟 `requeue_capture` 语义） |
| `Rust-8` | PASS · SAFE | `guest/graphics/vaapi` `V4l2Caps` | 15 个扁平字段收敛为 `[Option<(u32, u32)>; 5]`（~30–35 行；保留 `has_p010`） |

### 4.5 `runtime/display/native/`（4 项，已历史溯源）
| 编号 | 裁决 | 位置 | 简化要点与历史约束 |
|---|---|---|---|
| `RD-7` | REVISE · SAFE | `runtime/display/native/src/wayland/` | 合并 4 份父表面遍历循环；简化 `grab_handlers.rs` 为 `WmGrabKind` + 2 个具体实现（~100 行） |
| `RD-8` | REVISE · SAFE | `runtime/display/native/src/video/protocol.rs` 等 | 消除镜像 DTO（`NativeVulkanDriver`/`NativeVideoCodecCap`）与 `WaylandServer` 死方法（~45–50 行；用 `cfg_attr` 保护无 `uniffi` 宿主构建） |
| `RD-9` | PASS · SAFE | `runtime/display/native/src/syncobj_registry.rs` | 合并 `TimelineSyncobj` 重复查询分支并消除 `recompute_signaled_locked` 临时 `Vec`（~25–30 行；不改变共享页 `Release`/`Acquire` 原子序） |
| `RD-10` | REVISE · SAFE | `runtime/display/native` | 清理 `DmabufPlane.fd`（保留 `88c537c8` 多平面 FD 校验）、`VsyncPresenter::stop`；`SsdTitlebarCache` 复用无 `scale` 的 `TitlebarSpec`（~25 行） |

### 4.6 `runtime/core/shim/`（8 项，已历史溯源）
| 编号 | 裁决 | 位置 | 简化要点与历史约束 |
|---|---|---|---|
| `SH-5` | REVISE · CAUTION | `runtime/signal/run.rs:32`、`signal/control.rs:49-93,107-119` | 将 `install_atomic_wake()` 迁入 `bind_interrupt()`/`create_wake()` 现有 `Mask::block()` 区间；**历史红线**（`8a50e5cc` 刻意保留首次执行懒建 socketpair 契约）：确认单测无 FD 计数假设并复跑 `local_wake`/`control_signals`/`x64_atomic` |
| `SH-6` | REVISE · CAUTION | `atomic_sync.rs`、`run_control.rs`、`syscall/futex.rs`、`queue*.rs`（6 处） | 收拢统一 futex 辅助或复用 `rustix::thread::futex`（**历史红线** `5e571ac7`/`a1303785`：显式区分跨进程 `SHARED` 与进程内 `PRIVATE`，保留各自 `EAGAIN`/`EINTR`/`abort` 策略） |
| `SH-9` | REVISE · CAUTION | `runtime/core/shim/src/state/execution.rs:107-125,191-212` | `finish_execution_bridge` 消除 440/160 字节自克隆（**历史红线** `ad5647c9`/`8a54d818`：保留 `if` 分支 `x87_selectors`/`mxcsr` 高 32 位清零与 `stack_record = 0`，不动 `FPCR`/`FPSR` 切换契约，复跑 `native::execution::bridge`） |
| `SH-10` | REVISE · SAFE | `runtime/core/shim/src/recovery/vector.rs:123-401` | 将 278 行 12 个 `if let` 链 + 7 处 `unreachable!()` 改为单一穷举 `match self` 并拆出写入 helper |
| `SH-11` | PASS · SAFE | `backend/control/x64/atomic.rs:93-151`、`backend/memory/{atomic,rmw,exclusive}.rs` | 统一 4 组 A64 原子指令手工位编码辅助方法 |
| `SH-12` | PASS · SAFE | `ir/control.rs:105-107`、`state/flags.rs:227,231`、`source/fold.rs:26-31` | 删除 3 处被前置条件完全覆盖/恒假的冗余分支 |
| `SH-13` | PASS · CAUTION | `frontend/x64.rs:71-72,85-111` | `is_pause`/`is_int3` 先按 `instruction.opcode()` 预过滤或合并单次前缀扫描；**历史红线**（`3d5c6355`）：保持字节级语义不变，严禁放行 CET `F3 0F 1E` 等非 `F3 90` 形式，复跑 `tests/x64_control.rs` |
| `SH-14` | REVISE · SAFE | `source.rs:217-233`、`hosted/code.rs:106-141` | 修复相邻段合并 $O(N^2)$ concat（先累 `Vec<u8>` 再转 `Arc<[u8]>`）；抽 `clear_entries(&mut self)`（**红线**：严禁合并 `pressure/` 4 文件） |

---

## 5. 附录：驳回与防回归红线清单

以下候选经交叉复核、框架零阉割复审或 `git log --follow` 历史溯源证实为**必须保留的实测性能优化、真实防护不变量或误报**，后续代理**不得**实施：

### 历史实测性能优化保留（1 项，防性能回归）
1. **`Go-1` `runtime/core/sentry/pkg/hosted/files/table.go` 自适应 LRU/LIRS 影子缓存统计**：由 `5d67da2a`、`80037722`、`43cbf693` 联合引入。固定预算 LRU 在超预算循环访问（128/512 文件循环）下全部未命中；自适应 LRU/LIRS 影子统计与退役合批在真机实测复用率达 **90.05% / 89.86%**，锁等待 p50 **0.89 µs**。退回单一 `simplelru.LRU` 会导致严重性能回归，严禁替换。

### 交叉复核与框架复审整项驳回（13 项）
2. **`FW-5` `framework/startup` 所谓“无用 `withContext`”与 4 个公开包装类**：源码核验全模块仅 3 处 `withContext` 且全部支撑核心语义（`MainDispatcherInterceptor`、`RootContext`、`TaskExecutionContext`），属原审计误报；公开框架类型全部保留。
3. **`FW-11` `WorkerService` `frozenLaunch` 与 3 处 `check(!ending.get())`**：真实进程生命周期不变量与异步边界竞态防护。
4. **`FW-12` `RoleFactoryRegistry.get(Class)` 双层 `requireNotNull`**：处理 `Class.cast` 可空返回值的最小安全写法。
5. **`BG-5` `egl`/`gles` `dladdr` 去重**：已有 `OnceLock` 缓存，两 crate 为独立 `cdylib`，不宜为 30 行新建共享 crate。
6. **`AA-9` `DisplayRole`/`VideoDecoderHost` JNA 缓存**：JNA 已内置全局缓存，4 行懒加载无需抽象。
7. **`AA-12` `DisplayActivity.kt:604-605` `AtomicLong`**：位于 companion object，无收益。
8. **`AA-13` `ExecutorRole.kt:54` / `NdkBinderInterop.kt:38` 判零**：调用上下文报错与 FFI 边界防崩溃各具职责。
9. **`AA-14` `DisplayInputBridge` / `DisplayPointerGestureRecognizer`**：4 行 nitpick 且零分配热路径不宜引入 `Pair` 装箱。
10. **`AA-15` `ISentryListener` / `IExecSessionListener` 合并**：各自仅 6 行且生命周期语义独立，合并 ROI 为负。
11. **`Go-9` `pkg/roles/sentry` `server_android_arm64.go:266-271`**：释放 `s.mu` 后的双检锁竞态防护，并非不可达。
12. **`Go-10` 4 处跨包微重复**：分散在 4 个无关包，合并净减 <15 行且增加泛型/分支复杂度。
13. **`Rust-9` `collect_h264_buffers` / `collect_hevc_buffers` 合并**：各自清晰且 H.264 额外处理 IQ 矩阵，强抽泛型仅省 ~15 行。
14. **`Rust-10` `prepare_image_readback` / `audio/build.rs`**：`images.contains_key` 是有效 fail-fast，其余仅 <6 行 nitpick。

### 局部子方案 / 误报剔除（4 项）
1. **`Go-6` `decorfs`**：`hostFile() == nil` 与 `childrenSet` 均合法可达，严禁删除；`S_IFBLK` 须维持 fail-closed `ENXIO`/`EPERM`。
2. **`RD-5` `wayland/shell.rs:102-103`**：`LayerRecord::{configured_w, configured_h}` 在 `layout.rs` 实际被读取，严禁删除。
3. **`SH-1` `blocked_depth: Cell<u32>` 原方案**：遗漏继承掩码、信号处理器内核自动屏蔽与外部 `pthread_sigmask`，会打挂 `source_compare.rs:238-275` 并在截断 backing 上触发 `SIG_DFL` SIGBUS 杀进程。
4. **`SH-14` 合并 `runtime/control/pressure/` 4 文件**：`pressure.rs`、`policy.rs`、`sampling.rs`、`wake.rs` 职责与单测清晰一一对应，符合 `AGENTS.md` 模块组织规范。
