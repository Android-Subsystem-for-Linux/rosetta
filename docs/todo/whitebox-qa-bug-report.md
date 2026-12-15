# 全仓白盒测试与功能验收共识 Bug 清单（Agent 上下文）

本文件属于 `docs/todo/`，记录针对 Rosetta 仓库提交 `f1b23301` 的全仓白盒代码审计、功能验收、质量门实测、真机非破坏性体检与多角色交叉复审共识结果，供后续代理按优先级逐项修复；全部修复或明确关闭后按仓库约定删除。

> **排除范围**：本清单已严格排除 [docs/architecture/overview.md](../architecture/overview.md) 中的已知架构限制（仅支持 4 KiB 页、不做 TTY 降级、336 GiB VA 窗口等）以及 [docs/todo/media-and-platform-gaps.md](media-and-platform-gaps.md) 已记录的规划缺口（`asl_input` 麦克风采集、V4L2/VA-API 硬件视频编码、Vulkan 1.2+ 真机盲区）。写入本清单的 **39 条缺陷**均经至少 2–4 个独立角色回读源码质证并达成全员共识。

---

## 1. 评审团队、执行流程与实测基线

### 1.1 团队角色与流程
本次验收由 6 个专业角色协同完成，历经 **Phase 1（方案评审会与覆盖率对齐）→ Phase 2（全模块深度白盒审计与自动化/真机实测）→ Phase 3（逐条源码质证与交叉复审会）**：

| 角色 | 负责范围 |
|---|---|
| **架构技术总监 (`architect-director`)** | 跨语言契约（Protobuf / `shim-abi` / `platform/asl/wire` / NDK Binder / gobind / UniFFI）、模块与命名边界、全局并发与生命周期 |
| **操作系统容器专家 (`os-container-expert`)** | `runtime/core/sentry/`（`platform/asl`、`decorfs`、`gateway`、`pkg/engine`、`extensions/*`）、`runtime/core/shim/`（DBT/SMC/信号/Seccomp/缓存）、`guest/xta64/`、`guest/graphics/` |
| **Android 系统资深研发 (`android-senior-dev`)** | `framework/{binder,worker,startup,uds,bionic-compat,mimalloc}`、`runtime/{core,audio,display}/android`、`runtime/{audio,display}/native`、`devtools/android` |
| **产品经理 (`product-manager`)** | App 与 `devtools/cli` 端到端用户旅程、异常恢复、零配置与命名边界、文档与文案一致性 |
| **UI 体验设计师 (`ui-ux-designer`)** | `app/` Compose UI、WebView 集成、启动/转场体验、全屏 Display HUD 与键鼠/手势/IME、RTL/挖孔/无障碍 |
| **测试开发工程师 (`sdet-engineer`)** | 全仓 Bazel 质量门实跑、`bazel/lint/` 与 `tools/device/` 审计、真机 `951bc1ce0622` 非破坏性体检与只读 CLI 探活 |

### 1.2 自动化质量门与真机非破坏性体检结果

- **Bazel 全仓质量门**（`bazel 9.3.3` on `darwin_arm64`，`bazel test --build_tests_only --keep_going //...`）：
  - 解析目标 **207** 个（204 主仓非 `manual` 目标 + 3 个 `@gfxstream` 目标）：**194 PASSED / 0 FAILED / 13 SKIPPED**（耗时 72.3s）。
  - Debug/Release APK 与 AAB 共 4 项审计全部通过（各 22 个 16 KB `.so`、35 个构建衍生资产、5 个 DEX）。
  - **关键观测**：`//runtime/core/sentry/pkg/...` 下 13 个核心 Linux/Android Go 单测包在 macOS 宿主为 `SKIPPED`（需通过 `--config=rbe` 或真机 `tools/device -- go` 执行）；`//tests/devtools:devtools_integration_test` 在未设置 `DEVTOOLS_ANDROID_DEVICE` 时空跑跳过。
- **真机 `951bc1ce0622`（`22101317C`，Android 14 / API 34，Release 构建）非破坏性体检**：
  - 活跃进程均无 `FATAL` / `ANR` / `SIGSEGV`：`com.github.rosetta.app`（PSS 162.5 MB）、`:supervisor`（FGS，PSS 15.7 MB）、`dockerd`、`runsc-sandbox`（PSS 90.2 MB）、`arcane`。
  - `dumpsys gfxinfo`：1,152 帧中 Janky 23 帧（2.00%，p50 11ms / p95 16ms / p99 36ms，长尾 2 帧 550ms/800ms）。
  - `logcat` 观测到主进程启动期 3 次 `Invalid resource ID 0x00000000` 与 `system_server` 高频 `ProcessStats: Tracking association (:supervisor BTop -> :worker3)` 状态层级告警。
  - 只读探活验证：`content read --uri content://com.github.rosetta.app.devtools/help` 与 `devtools runsc list` 全链路连通，并现场复现 `BUG-35`（`/help` 文案漂移）。

---

## 2. 全仓白盒覆盖矩阵与已验证安全路径

| 模块 / 子系统 | 覆盖状态 | 自动化单测盲区提示 | 已验证安全的关键不变量 |
|---|---|---|---|
| `contracts/{proto,shim-abi}` & `platform/asl/wire` | 已全覆盖 | 有单测 + 编译期布局断言 | `tools/hosted-abi`、`xta64-bindings` 尺寸/偏移一致；Protobuf 枚举均拒绝 `*_UNSPECIFIED` |
| `runtime/core/sentry/pkg/sentry/platform/asl` | 已全覆盖 | macOS 跳过（需 RBE/真机） | Vyukov 队列 RCsc StoreLoad 配对与 `uint32` 回绕安全；映射通道 `MappingDeadBit` 仲裁正确 |
| `runtime/core/sentry/pkg/sentry/fsimpl/decorfs` | 已全覆盖 | macOS 跳过（需 RBE/真机） | `acquireBuckets` 升序加锁防死锁；seqlock 降级 `LOCK_SH` 与 `scrubBucket` `attrEpoch` 校验正确 |
| `runtime/core/sentry/pkg/sentry/gateway` & `pkg/engine` | 已全覆盖 | `tunnel.go` 检出 `BUG-05` | `gateway` socket 配额原子配对；`ports.go`/`proxy.go` 端口发布失败回滚正确 |
| `runtime/core/sentry/pkg/sentry/extensions/*` | 已全覆盖 | **0 Go 单测高危区** | `extensions/shim` 校验与 memfd 清理安全；`virtgpu`/`v4l2`/`vinput`/`hostdev` 检出 `BUG-02`–`BUG-04`、`BUG-06`、`BUG-10` |
| `runtime/core/shim` & `guest/xta64` | 已全覆盖 | `xta64` 缺 Clippy 与单测 | `RunControl` 二次检查、`filter.rs` seccomp BPF、`cache.rs` 编译器指纹与 `xta64` `siglongjmp` 退栈安全 |
| `guest/graphics/{egl,gbm,gles,vaapi,agent}` | 已全覆盖 | `egl` 0 单测，`egl/gbm/gles` 缺 Clippy | `vaapi` `OutBuf` RAII `munmap` 与双向 `STREAMOFF` 正确 |
| `framework/{binder,worker,startup,uds}` | 已全覆盖 | **0 JVM 单测高危区** | `PARCELABLE_WRITE_RETURN_VALUE`、`SharedByteStream` 背压取消、Room WAL/IMMEDIATE、`QueuedWork` 跨进程隔离安全；检出 `BUG-07`、`BUG-11`、`BUG-13`、`BUG-15` |
| `runtime/{core,audio,display}/{android,native}` | 已全覆盖 | `audio/native` 仅 2 单测 | `NdkBinderInterop` `decStrong` 配对、Oboe 实时回调无锁、`multitouch`/`pointer`/`ime` 状态机安全；检出 `BUG-12`、`BUG-14`、`BUG-31`、`BUG-33` |
| `app/` & `devtools/{android,cli}` | 已全覆盖 | `app` 0 JVM 单测 | 命名边界（App 零 `asl` 泄露）、`DevToolsProvider` 三重权限校验、冷启动 DAG 与 `ArcaneBootstrap` 升级闭环安全；检出 `BUG-01`、`BUG-08`、`BUG-09`、`BUG-16`–`BUG-26`、`BUG-32`、`BUG-34`–`BUG-36` |
| `bazel/lint/` & `tools/` | 已全覆盖 | `tools/device` 仅 1 单测 | 16 KB 页对齐与 APK/AAB 审计有效；检出 `BUG-27`–`BUG-30`、`BUG-37`–`BUG-39` |

---

## 3. 全员共识确认 Bug 清单（共 39 项）

总计：**P1 严重级 9 项** · **P2 中等级 21 项** · **P3 低优先级 9 项**。

### 3.1 P1 高危缺陷（阻断交互 / 崩溃 / 永久泄漏 / FD 劫持，9 项）

#### BUG-01：Display 进入转场在 `kmsActive=true && !firstFramePresented` 时无超时兜底且返回键被劫持，形成全屏死锁
- **严重级**：**P1**（最高优先体验阻断；产品经理建议作为发版必解项，架构/Android/UI 共识定级 P1）
- **提报与复审**：提报 `product-manager` / `ui-ux-designer` / `android-senior-dev`；复审一致通过 `architect-director`
- **源码位置**：
  - `app/src/main/java/com/github/rosetta/app/display/DisplayController.kt:167-191, 384-393`
  - `app/src/main/java/com/github/rosetta/app/display/DisplayTransitionOverlay.kt:70-107, 129-133, 162-180`
  - `app/src/main/java/com/github/rosetta/app/display/DisplayScreen.kt:275-287`
  - `app/src/main/java/com/github/rosetta/app/display/DisplayUiState.kt:110-113`
- **根因与代码证据**：
  1. `DisplayController.kt:384-393` 仅在 `state.firstFramePresented == true` 或 `!state.kmsActive`（延迟 350ms）时调用 `triggerRevealOnce()`；当 `kmsActive == true && !firstFramePresented` 时不启动任何超时看门狗。
  2. `DisplayTransitionOverlay` 在 `State.Entering` 期间通过 `pointerInput` 吞掉全部触摸事件且无返回/取消按钮；同时 `DisplayScreen.kt:276-277` 隐藏了带返回按钮的 `DisplayConnectionOverlay`。
  3. 此时 `uiState.isConnectedAndReady` 已为 `true`，`DisplayController.handleBackNavigation()` 拦截系统返回键并向被遮罩的客体发送 `KEY_ESC`，无法触发 `requestExit()`。
- **触发路径与影响**：容器内 Wayland 合成器已打开 `/dev/dri/card0`（`kmsActive=true`）但首帧渲染挂起或首帧提交失败时，界面永久停留在冻结仪表盘截图上，触控与返回键全部失效，用户只能强杀 App。
- **建议修复方向**：
  1. 在 `DisplayController.handleBackNavigation()` 中，只要 `transitions.isCoveringEnter` 为 `true`，系统返回键无条件执行 `requestExit()`；
  2. 为进入转场增加最大等待超时（如 3–5s），超时后自动撤除遮罩或在连接胶囊中展示可点击的「返回」按钮。

#### BUG-02：`DRM_IOCTL_SYNCOBJ_EVENTFD` 等待协程与 `drmSyncobj` 形成自引用计数环，永久泄漏协程、宿主 FD/mmap 与客体 `eventfd`
- **严重级**：**P1**
- **提报与复审**：提报 `os-container-expert`；复审一致通过 `architect-director`、`android-senior-dev`
- **源码位置**：
  - `runtime/core/sentry/pkg/sentry/extensions/virtgpu/syncobj_wait.go:189-241`
  - `runtime/core/sentry/pkg/sentry/extensions/virtgpu/syncobj.go:113-118`
- **根因与代码证据**：`ioctlSyncobjEventfd` 在 `syncobj_wait.go:192` 调用 `sobj.incRef()`，后台等待 goroutine 持有该引用并在循环中等待 `ready()` 或 `sobj.closed == true`。但 `sobj.closed = true` 仅在 `drmSyncobj.decRef` 发现 `s.refs.Add(-1) == 0` 时才置位。由于等待协程自身持有 1 个引用，即使 guest 销毁全部 syncobj 句柄并关闭 `/dev/dri/*`，引用计数也永远无法归零。
- **触发路径与影响**：Guest（Vulkan/Mesa WSI 或异常退出的图形客户端）对未到达的 timeline 点注册 `DRM_IOCTL_SYNCOBJ_EVENTFD` 后销毁 syncobj 或进程退出，每次永久泄漏 1 个 Sentry goroutine、1 个 `drmSyncobj`、2 个宿主 FD（`carrierFD`/`notifyFD`）、4 KiB mmap 页、宿主 `SyncobjRegistry` 表项与 guest `eventfd`。
- **建议修复方向**：将用户态句柄存活计数与后台 waiter 引用分离（在最后一个用户态句柄释放时通过独立 `cancelCh` 唤醒并终止所有 eventfd waiter），并对单个 syncobj 挂起的 eventfd waiter 数量设上限。

#### BUG-03：V4L2 驱动多处解锁后操作宿主裸 FD，导致 FD Use-After-Close 与跨子系统宿主 FD 劫持
- **严重级**：**P1**
- **提报与复审**：提报 `os-container-expert`；复审一致通过 `architect-director`、`android-senior-dev`
- **源码位置**：
  - `runtime/core/sentry/pkg/sentry/extensions/v4l2/ioctl_stream.go:36-42, 57-63, 140-176`
  - `runtime/core/sentry/pkg/sentry/extensions/v4l2/dmabuf.go:156-164`
  - `runtime/core/sentry/pkg/sentry/extensions/v4l2/ioctl_bufs.go:293-328`
- **根因与代码证据**：
  1. `ioctlExpBuf` 在 `v.mu.Unlock()`（L156）之后才对已拷贝的 `srcToken`/`srcFence` 调用 `unix.FcntlInt(..., F_DUPFD_CLOEXEC, 0)`；
  2. `videoDmaBufFD.DupAcquireFenceFD()` 在 `d.mu.Unlock()` 后才对 `srcFence` 调用 `F_DUPFD_CLOEXEC`；
  3. `sendOutputToHostLocked` / `sendCaptureToHostLocked` 未对 `s.obj` 调用 `IncRef()` 即取出裸 `s.obj.Backing.FD()` 并临时解锁发送 `SendMsgRights`；`ioctlStreamOn` 遍历 `v.outSlots`/`v.capSlots` 期间也在解锁窗口内面临切片重分配风险。
- **触发路径与影响**：多线程解码器（VA-API/FFmpeg 在 seek、动态分辨率切换或退出时）并发调用 `EXPBUF`/`QBUF`/`STREAMON` 与 `STREAMOFF`/`REQBUFS(0)`/`close`，并发关闭后被其他 Sentry 模块复用的宿主 FD 号会被误 `dup` 或发送给宿主/暴露给 guest。
- **建议修复方向**：在持有 `v.mu`/`d.mu` 期间完成非阻塞 `F_DUPFD_CLOEXEC`；`sendOutputToHostLocked`/`sendCaptureToHostLocked` 在解锁前对 `s.obj` 执行 `IncRef()`、RPC 返回后 `DecRef()`，`ioctlStreamOn` 在锁内收集引用快照再解锁发送。

#### BUG-04：`virtgpu` 与 `hostdev/syncfile` 在未持锁或解锁后操作宿主 FD，与 `Close()` 竞态
- **严重级**：**P1**
- **提报与复审**：提报 `os-container-expert`；复审一致通过 `architect-director`、`lead`
- **源码位置**：
  - `runtime/core/sentry/pkg/sentry/extensions/virtgpu/syncobj.go:63-67, 125-153`
  - `runtime/core/sentry/pkg/sentry/extensions/internal/hostdev/syncfile.go:92-96, 119-131`
- **根因与代码证据**：
  1. `syncobjNotifyCB.NotifyEvent` 无锁读取 `cb.sobj.notifyFD` 并执行 `unix.Read(cb.sobj.notifyFD, drain[:])`，与 `decRef()` 置 `-1` 后 `fdnotifier.RemoveFD` + `unix.Close(notifyFD)` 竞态；
  2. `HostFence.Complete` 在 `f.mu.Unlock()`（L92）后调用 `fdnotifier.UpdateFD(int32(hostFD))`（L95），期间 `DecRef()` 可关闭并释放 `hostFD`。
- **触发路径与影响**：宿主事件通知与 guest 销毁 syncobj/`sync_file` 并发时，可能从已被复用的无关宿主 FD 中读走 8 字节，或对无关 FD 执行 `epoll` 状态修改，引发协议失步或卡死。
- **建议修复方向**：`NotifyEvent` 在 `s.mu` 保护下检查 `s.notifyFD >= 0` 并完成非阻塞 `Read`，`decRef` 在 `RemoveFD` 后经 `s.mu` 同步再 `Close`；`HostFence.Complete` 在持锁或持有额外临时引用期间完成 `fdnotifier.UpdateFD`。

#### BUG-05：`engine/tunnel.go` HTTP/2 CONNECT 隧道未监听 `r.Context().Done()`，客户端断开时永久泄漏协程与 Unix Socket FD
- **严重级**：**P1**
- **提报与复审**：提报 `os-container-expert`；复审一致通过 `architect-director`、`android-senior-dev`
- **源码位置**：`runtime/core/sentry/pkg/engine/tunnel.go:72-92`
- **根因与代码证据**：`ServeHTTP` 子协程仅在 `r.Body` 结束时调用 `api.CloseWrite()`（`SHUT_WR`），主协程阻塞在 `api.Read(buffer)` 且全程未监听 `r.Context().Done()`。对于只读长流（`docker logs -f`、`docker events`、`docker stats` 或不读 stdin 的 `attach`），写半关闭不会促使 `dockerd` 终止读取端。
- **触发路径与影响**：宿主机经 `devtools docker` 执行流式 Docker 命令后 Ctrl-C 或断连，每次永久泄漏 1 个 `ServeHTTP` goroutine、1 个 `docker.sock` Unix Socket FD 与 1 个 `dockerd` 服务端连接协程。
- **建议修复方向**：在 `ServeHTTP` 注册 `stop := context.AfterFunc(r.Context(), func() { _ = api.Close() }); defer stop()`，确保 HTTP/2 流取消时立即打断阻塞的 `api.Read`。

#### BUG-06：`vinput.Hub.Close()` 与 `pumpLoop()` 对同一宿主 seqpacket socket FD 必然双关（Double-Close）
- **严重级**：**P1**
- **提报与复审**：提报 `os-container-expert`；复审一致通过 `architect-director`、`android-senior-dev`
- **源码位置**：`runtime/core/sentry/pkg/sentry/extensions/vinput/device.go:84-96, 118-140`
- **根因与代码证据**：`Hub.Close()` 取出 `fd := h.connFD; h.connFD = -1` 后在 L94 直接执行 `unix.Close(fd)`；随后正在 `unix.Recvmsg(fd, ...)` 中的 `pumpLoop()` 退出内层循环，在 L140 **无论 `h.connFD` 是否已为 `-1` 均无条件再次执行 `_ = unix.Close(fd)`**；且在 L116 解锁与 L119 陷入内核之间若 `Close()` 抢先关闭 `fd`，`Recvmsg` 会操作已被复用的宿主 FD。
- **触发路径与影响**：每次关闭启用虚拟输入设备的图形容器时必然触发 double-close，并发场景下会静默关闭 Sentry 内其他模块刚分配的同号宿主 FD。
- **建议修复方向**：`fd` 的 `unix.Close` 所有权唯一归属 `pumpLoop()`；`Hub.Close()` 仅在持锁时执行 `unix.Shutdown(fd, unix.SHUT_RDWR)`（或通过独立唤醒通道通知退出），由 `pumpLoop()` 退出时统一关闭。

#### BUG-07：`SupervisorService.onCreate()` 无条件调用 2 参数 `startForeground()`，后台绑定崩溃且缺失 `targetSdk 37` FGS 类型参数
- **严重级**：**P1**
- **提报与复审**：提报 `android-senior-dev`；复审一致通过 `architect-director`、`product-manager`、`ui-ux-designer`
- **源码位置**：
  - `framework/worker/runtime/src/main/kotlin/com/github/rosetta/worker/SupervisorService.kt:44-46, 122-139`
  - `framework/worker/runtime/src/main/AndroidManifest.xml:15-20`
- **根因与代码证据**：`SupervisorService` 声明了 `android:foregroundServiceType="specialUse"` 且 `targetSdk = 37`，但 `onCreate()` 无条件调用 `startFgs()`，且使用已废弃的 2 参数 `startForeground(ID, notification)`（未传 `FOREGROUND_SERVICE_TYPE_SPECIAL_USE`）。
- **触发路径与影响**：当 `DisplaySessionClient` 等调用方通过 `bindService(..., BIND_AUTO_CREATE)` 在后台或非前台启动豁免窗口拉起 `:supervisor` 时，`onCreate()` 内调用 `startForeground()` 在 Android 12+ 直接抛出 `ForegroundServiceStartNotAllowedException`，导致 `:supervisor` 进程崩溃。
- **建议修复方向**：将 `startFgs()` 移至 `onStartCommand()`（避免纯 `bindService` 触发 `startForeground`），并在 API 34+ 显式使用 `ServiceCompat.startForeground(this, ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)`。

#### BUG-08：Display 剪贴板粘贴双缺陷——超 128 KiB 静默丢弃仍发 `Ctrl+V` 谎报成功，且跨通道无序竞态
- **严重级**：**P1**
- **提报与复审**：提报 `product-manager` / `android-senior-dev` / `ui-ux-designer`；三方交叉复审一致确认 **P1**
- **源码位置**：
  - `runtime/display/android/src/main/kotlin/com/github/rosetta/sys/display/DisplayClipboardSync.kt:44-58, 75`
  - `app/src/main/java/com/github/rosetta/app/display/DisplayController.kt:490-494`
  - `runtime/display/android/src/main/kotlin/com/github/rosetta/sys/display/DisplayControl.kt:41-42`
- **根因与代码证据**：
  1. `DisplayClipboardSync.pushAndroidClipboardToGuest()` 对超过 `MAX_CLIPBOARD_BYTES`（128 KiB）的文本静默跳过推送（却仍覆盖 `lastSyncedText`）且无状态返回，`DisplayController.onPasteClipboard()` 随后无条件发送 `Ctrl+V` 并弹出“已同步剪贴板并粘贴”Toast。
  2. `setClipboard` 经 `@Oneway` Binder → `DisplayRole` → `AgentBridge` UDS → `asl-guest-agent` → Wayland 多跳异步传递，而 `Ctrl+V` 零等待经低延迟 `SOCK_SEQPACKET` 直发，跨通道无顺序保证（且未传 `force = true`）。
- **触发路径与影响**：复制 >128 KiB 文本或刚复制新文本后点击「粘贴」，客体粘贴出上一次的旧内容或空白，UI 却弹出成功提示。
- **建议修复方向**：`pushAndroidClipboardToGuest()` 返回明确结果（`Synced` / `Empty` / `TooLarge`），超限时禁止写入 `lastSyncedText`、禁止发 `Ctrl+V` 并给出明确 Toast 提示；将粘贴专用剪贴板同步改为可等待 `AgentBridge` 写入确认的 `suspend` 调用（带 `force = true`），确认后再发 `Ctrl+V`。

#### BUG-09：`devtools docker` 在 USB 闪断或 `adbd` 重启后不重建 `adb forward`，隧道永久假死
- **严重级**：**P1**
- **提报与复审**：提报 `product-manager`；复审一致通过 `os-container-expert`、`lead`
- **源码位置**：`devtools/cli/src/devtools_cli/commands/docker.py:200, 262-280`
- **根因与代码证据**：`run_docker_spec()` 仅在启动时调用一次 `device.forward()` 并将固定端口传入 `H2ConnectPool`。当 `_relay_docker_conn()` 建连失败进入异常处理（L272-280）时，仅调用 `device.start_supervisor()`，既不重建 `adb forward`、不更新 `H2ConnectPool` 端口，也不重试当前请求。
- **触发路径与影响**：USB 线松动重连、设备重启或 `adb kill-server` 后，宿主机 `devtools docker` 仍存活占着 socket，但所有 `docker --context rosetta` 命令永久失败，必须手动重启隧道。
- **建议修复方向**：在 `open_connect` 失败恢复链路中检查并重建 `adb forward`、刷新 `H2ConnectPool` 目标端口，并对首次建连执行一次受限重试。

---

### 3.2 P2 中等缺陷（并发竞态 / 泄漏 / 体验缺陷 / 质量门盲区，21 项）

#### BUG-10：`virtgpu` 原子提交在验证与执行间释放 `kms.mu` 引发 TOCTOU，且宿主 RPC 失败未回滚状态与已销毁 FB
- **严重级**：**P2**
- **提报与复审**：提报 `os-container-expert`；复审通过 `architect-director`
- **源码位置**：`runtime/core/sentry/pkg/sentry/extensions/virtgpu/kms_atomic.go:72-95, 305-437`
- **根因与代码证据**：`ioctlModeAtomic` 验证 `cand` 后于 L94 释放 `kms.mu`，进入 `executeCommit`（L305）重新加锁后未重新校验并发 `RMFB`/模式变更；且在调用 `host.atomicCommit`（L404）之前已覆写 `kms` 状态并淘汰旧 FB，RPC 失败（L417-437）时未回滚状态却已释放旧 FB。
- **触发路径与影响**：宿主显示服务重启/RPC 失败或并发 DRM master 调用 `RMFB` 时，Sentry KMS 状态与宿主永久失步导致后续提交失败或黑屏。
- **建议修复方向**：在 `executeCommit` 获锁且 `pendingFlip == nil` 后重跑 `validateCandidateLocked`；推迟释放 `retired` FB 并在 `rpcErr != nil` 时回滚 `kms` 状态快照。

#### BUG-11：`BinderReplyRouter` 取消竞态下 `AssetFileResult` 未实现 `Closeable` 导致 `ParcelFileDescriptor` 延迟泄漏
- **严重级**：**P2**（`android-senior-dev` 原报 P1；`architect-director` 与 `os-container-expert` 共识校准为 P2）
- **提报与复审**：提报 `android-senior-dev`；复审通过 `architect-director`、`os-container-expert`
- **源码位置**：
  - `framework/binder/runtime/src/main/kotlin/com/github/rosetta/binder/BinderReplyRouter.kt:39-44`
  - `framework/worker/runtime/src/main/kotlin/com/github/rosetta/worker/parcel/AssetFileResult.kt:9`
- **根因与代码证据**：`BinderReplyRouter` 在回包到达但 `!cont.isActive` 时仅对 `Closeable` 调用 `close()`；`AssetFileResult` 内含 `ParcelFileDescriptor?` 却未实现 `Closeable`，取消竞态下已反序列化的 `mnt.erofs` FD 需依赖 GC Finalizer 延迟释放。
- **建议修复方向**：让 `AssetFileResult` 实现 `Closeable` 关闭 `file`，并在 `framework/binder` KSP 中校验含 `ParcelFileDescriptor` 的 `suspend` 返回值必须实现 `Closeable`。

#### BUG-12：`openBinderTransport` 在 `unix.Eventfd` 失败时泄漏 `+1 AIBinder` 强引用
- **严重级**：**P2**
- **提报与复审**：提报 `architect-director`；复审通过 `os-container-expert`、`android-senior-dev`
- **源码位置**：`runtime/core/sentry/pkg/hosted/host/binder_android_arm64.go:94-103`
- **根因与代码证据**：先调用 `worker.TakeBinder()` 取得 `+1` 强引用 `AIBinder*`，随后若 `unix.Eventfd` 失败直接返回错误，未调 `AIBinder_decStrong(raw)` 释放。
- **建议修复方向**：将 `unix.Eventfd` 移到 `worker.TakeBinder()` 之前执行，或在失败路径释放 `raw`。

#### BUG-13：`WorkerTree.reserveWithPressure()` 并发槽位耗尽时缺少重试循环，误抛 `ComponentsExhausted`
- **严重级**：**P2**
- **提报与复审**：提报 `android-senior-dev`；复审通过 `architect-director`、`lead`
- **源码位置**：`framework/worker/runtime/src/main/kotlin/com/github/rosetta/worker/WorkerTree.kt:251-272`
- **根因与代码证据**：多个并发 `spawn` 打满 512 槽位后，被同一个 `slotReleased` 唤醒，L271 仅尝试一次 `action()`，抢占失败的协程未在 `COMPONENT_RELEASE_TIMEOUT`（20s）内继续等待即立刻抛出 `ComponentsExhausted`。
- **建议修复方向**：用 `withTimeout(COMPONENT_RELEASE_TIMEOUT)` 包裹 `while (true)` 尝试-等待循环，捕获 `ComponentsExhausted` 后继续等待下一次 `slotReleased`。

#### BUG-14：`android_window_bridge.cpp` 全局静态 AHB 回调指针无并发同步，存在数据竞争与 UAF 隐患
- **严重级**：**P2**
- **提报与复审**：提报 `android-senior-dev`；复审通过 `architect-director`、`os-container-expert`
- **源码位置**：
  - `runtime/display/native/bridge/android_window_bridge.cpp:100-128`
  - `runtime/display/native/src/session.rs:355-364`
- **根因与代码证据**：非原子全局变量 `gExternalAhbResolver` 与 `gExternalAhbOpaque` 在 gfxstream 渲染线程回调读取与 `RunningSession::stop_blocking()` 注销置空并 `drop(Arc::from_raw(...))` 之间无互斥同步，构成 C++ 数据竞争与潜在 UAF。
- **建议修复方向**：在 `android_window_bridge.cpp` 中使用 `std::mutex` 串行化注册/注销与 `dispatchExternalAhbResolver`，保证注销返回后无在途回调持有旧 `opaque`。

#### BUG-15：`IOUtils.openPipe()` 挂载于 `GlobalScope`，对端挂起不读时永久占用 `Dispatchers.IO` 线程与 FD
- **严重级**：**P2**
- **提报与复审**：提报 `android-senior-dev`；复审通过 `architect-director`、`product-manager`
- **源码位置**：
  - `framework/worker/runtime/src/main/kotlin/com/github/rosetta/worker/IOUtils.kt:41-78`
  - `devtools/android/src/main/kotlin/com/github/rosetta/devtools/DevToolsProvider.kt:93-109`
- **根因与代码证据**：`IOUtils.openPipe` 在无生命周期绑定的 `GlobalScope.launch(Dispatchers.IO)` 中执行阻塞 `Os.write` 且无写超时；若 `adb shell content read` 被挂起既不读也不关读端，管道 64 KiB 满后永久卡死，即使 `DevToolsProvider.shutdown()` 也无法取消回收。
- **建议修复方向**：接收调用方 `CoroutineScope`（如 `DevToolsProvider.scope`）或使用可中断 `poll` + 合理空闲写超时。

#### BUG-16：`devtools docker` 重复启动时未探测存活监听者即 `os.unlink` Unix socket，劫持先启实例
- **严重级**：**P2**（`product-manager` 原与 BUG-17 合并报 P1；`os-container-expert` 复审建议拆分为独立两项并校准为 P2）
- **提报与复审**：提报 `product-manager`；复审通过 `os-container-expert`、`lead`
- **源码位置**：`devtools/cli/src/devtools_cli/net_addr.py:83-89`
- **根因与代码证据**：`listen_unix_socket()` 发现目标路径为 socket 时直接 `os.unlink(target)`，未先探测是否有存活进程监听，重复运行 `devtools docker` 会删掉旧实例的 `~/.rosetta/docker.sock` 并使其残留占用 `adb forward`。
- **建议修复方向**：`unlink` 前先尝试非阻塞 `connect`，仅在 `ECONNREFUSED`（stale socket）时删除；若连接成功则明确报错提示已有实例运行。

#### BUG-17：`devtools docker` 启动强依赖宿主机 `docker` CLI，未安装时阻断纯 `DOCKER_HOST` 隧道
- **严重级**：**P2**
- **提报与复审**：提报 `product-manager`；复审通过 `os-container-expert`、`lead`
- **源码位置**：`devtools/cli/src/devtools_cli/commands/docker.py:233, 325-355`
- **根因与代码证据**：`run_docker_spec()` 强制调用本机 `docker context inspect/create/update`，在仅使用 Python Docker SDK/Podman/curl 的宿主机上直接因 `ENOENT` 退出，无法仅暴露 `DOCKER_HOST` 隧道。
- **建议修复方向**：当未显式指定自定义 `--context` 且宿主机找不到 `docker` 可执行文件时，在 stderr 打印提示并继续保持隧道服务。

#### BUG-18：软键盘弹出时 `DisplayFloatingHandle` 与 `DisplayExtraKeysBar` 右侧按钮重叠
- **严重级**：**P2**（`ui-ux-designer` 原报 P1；`product-manager` 复审校准为 P2）
- **提报与复审**：提报 `ui-ux-designer`；复审通过 `android-senior-dev`、`product-manager`
- **源码位置**：
  - `app/src/main/java/com/github/rosetta/app/display/DisplayScreen.kt:150-169, 237-266`
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplayExtraKeysBar.kt:103-118`
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplayFloatingHandle.kt:79-91`
- **根因与代码证据**：`hudSafeInsets.bottom` 仅包含 `imeBottomPx`，未叠加紧贴 IME 顶部的 `DisplayExtraKeysBar` 实际高度（单行 ~47dp，展开 `Fn` ~94dp），导致停靠右下角的悬浮球直接压在 `Fn` 与「收起键盘」按钮上。
- **建议修复方向**：通过 `onSizeChanged` 采集 `DisplayExtraKeysBar` 实时高度并叠加进 `hudSafeInsets.bottom`，让悬浮球自动上移避让。

#### BUG-19：`DisplaySessionClient.onSurfaceDestroyed()` 在主线程同步 `runBlocking(500ms)`，存在转场掉帧与 ANR 风险
- **严重级**：**P2**
- **提报与复审**：提报 `android-senior-dev`；复审通过 `product-manager`、`ui-ux-designer`
- **源码位置**：`app/src/main/java/com/github/rosetta/app/display/DisplaySessionClient.kt:150-166, 192-193, 323`
- **根因与代码证据**：主线程 `surfaceDestroyed()` 与 `close()` 经 `runBlocking` 同步跨进程等待 `target.detachSurface(gen)`（上限 500ms），当 `DisplayRole` 繁忙或处于冻结边缘时直接阻塞主线程导致明显掉帧或叠加 ANR。
- **建议修复方向**：缩短同步等待上限（如 100–150ms），并在 `DisplayRole` 侧实现高优先级非阻塞撤离信号（先原子切换 presenter 拒绝新帧，再异步释放资源）。

#### BUG-20：`DashboardBrowser.recreateForDensityChange()` 销毁重建 WebView 时未触发恢复遮罩，导致明显闪烁
- **严重级**：**P2**
- **提报与复审**：提报 `android-senior-dev` / `ui-ux-designer`；复审通过 `product-manager`
- **源码位置**：`app/src/main/java/com/github/rosetta/app/dashboard/DashboardBrowser.kt:196-216, 345-359`
- **根因与代码证据**：`densityDpi` 变化（如折叠屏展开/合盖、系统缩放变更）调用 `replaceView()` 销毁旧 WebView 并挂载全新空白 WebView，未像 `onRenderProcessGone` 那样调用 `onRestoring()` 覆盖 `DashboardRestoreScreen` 快照遮罩，导致裸白/黑屏闪烁。
- **建议修复方向**：在 `replaceView()` 前触发 `onRestoring()`，待新 WebView `onPainted()` 后淡出遮罩。

#### BUG-21：`kmsActive=false` 空屏等待态下系统返回键不退出显示
- **严重级**：**P2**
- **提报与复审**：提报 `product-manager`；复审通过 `android-senior-dev`、`ui-ux-designer`
- **源码位置**：
  - `app/src/main/java/com/github/rosetta/app/display/DisplayController.kt:158-192`
  - `app/src/main/java/com/github/rosetta/app/display/DisplayScreen.kt:182-204`
- **根因与代码证据**：容器已连接但未启动桌面合成器（`!displayState.kmsActive`）时界面仅展示空闲提示，但 `handleBackNavigation()` 仅判断 `!uiState.isConnectedAndReady`，按系统返回仍向空屏发 `Esc` 而非退出显示。
- **建议修复方向**：当 `!uiState.displayState.kmsActive` 时系统返回手势直接调用 `requestExit()`，或在空屏提示卡增加「返回仪表盘」按钮。

#### BUG-22：`DisplaySessionClient` 4 秒轮询超时统一吞并所有失败原因，笼统提示「显示会话不可用」
- **严重级**：**P2**（注：原 `CAND-29` 中 `DevToolsProvider` 堆栈项已在交叉复审中驳回，仅保留本项）
- **提报与复审**：提报 `product-manager`；复审通过 `android-senior-dev`、`ui-ux-designer`
- **源码位置**：`app/src/main/java/com/github/rosetta/app/display/DisplaySessionClient.kt:249-262`
- **根因与代码证据**：`findDisplayWithRetry()` 固定轮询 40 × 100ms（4s），超时后无论原因是容器已停止、未设 `dev.rosetta.display=true`、冷启动慢还是 Worker 崩溃，均统一落入笼统的 `R.string.display_unavailable`。
- **建议修复方向**：区分容器状态/超时/绑定异常并给出可操作的差异化提示文案（并评估适当放宽冷启动探测窗口）。

#### BUG-23：三个底部面板 `SheetDragHandle` 仅装饰无下滑手势；`DisplayQuickBar` 窄屏英文标签截断
- **严重级**：**P2**
- **提报与复审**：提报 `ui-ux-designer` / `product-manager`；复审通过 `android-senior-dev`
- **源码位置**：
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplayControlHub.kt:96-98`
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplayShortcutsSheet.kt:162-164`
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplaySettingsSheet.kt:103-105`
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplayQuickBar.kt:55-135, 177-185`
- **根因与代码证据**：
  1. 三个抽屉顶部绘制了 `SheetDragHandle()` 却未绑定垂直拖拽关闭手势；
  2. `DisplayQuickBar` 单行 6 个 `weight(1f)` 按钮在 360dp 窄屏上每格仅 ~50dp，英文 `Right-click`/`Exit display` 在 `10.sp maxLines=1` 下必然省略号截断。
- **建议修复方向**：为三个面板的头部把手区补充下滑关闭手势；为 `DisplayQuickBar` 使用紧凑英文文案（`Right`/`Exit`，保留完整 `contentDescription`）或在窄屏自适应排版。

#### BUG-24：`MicroHud` 遗漏左侧挖孔且窄屏溢出；多处物理 `cutoutInsets.left/right` 赋给逻辑 `start/end` 致 RTL 反转
- **严重级**：**P2**
- **提报与复审**：提报 `ui-ux-designer`；复审通过 `android-senior-dev`、`product-manager`
- **源码位置**：
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplayGestureFeedbackLayer.kt:81-82, 101-104, 250-303`
  - `app/src/main/java/com/github/rosetta/app/display/DisplayScreen.kt:150-169, 308-309`
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplayExtraKeysBar.kt:113-114`
  - `app/src/main/java/com/github/rosetta/app/dashboard/launch/DashboardSkeleton.kt:157-160, 184`
- **根因与代码证据**：`MicroHud` 仅读取 `cutoutInsets.right`、`start` 硬编码 `12.dp`，且三个可交互胶囊在单行 `Row` 中无换行；同时在 `android:supportsRtl="true"` 下，上述多处直接把物理 `left/right` 传入逻辑 `padding(start, end)`，RTL 语言下挖孔留白反转到错误一侧。
- **建议修复方向**：按 `LocalLayoutDirection.current` 转换物理左右挖孔边距（或改用 `PaddingValues.Absolute`），并将 `MicroHud` 容器改为 `FlowRow`。

#### BUG-25：Display 无障碍语义缺失——`HoldMouseButton` 无法被 TalkBack 操作、`SwitchRow` 双焦点节点、符号键缺朗读标签
- **严重级**：**P2**（注：原 `CAND-36` 中强制 48dp HUD 热区项已在交叉复审中驳回，仅保留无障碍语义缺陷）
- **提报与复审**：提报 `ui-ux-designer`；复审通过 `android-senior-dev`、`product-manager`
- **源码位置**：
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplayVirtualMousePod.kt:233-281`
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplaySettingsSheet.kt:581-621`
  - `app/src/main/java/com/github/rosetta/app/ui/theme/RosettaTheme.kt:364-390`
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplayShortcutsSheet.kt:358, 396-408`
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplayExtraKeysBar.kt:66-69`
- **根因与代码证据**：`HoldMouseButton` 仅用裸 `pointerInput` 无 `semantics`/`onClick`，TalkBack 与 Switch Access 无法点击；`SwitchRow` 外层 `Row.clickable` 与内部 `Switch.onCheckedChange` 产生重复焦点节点；`pressableSurface` 缺 `Role.Button` 与 `selected` 语义；方向/回车符号键无 `contentDescription`。
- **建议修复方向**：为 `HoldMouseButton` 补充 `Role.Button` + `onClick` 语义；`SwitchRow` 改为整行 `toggleable(..., role = Role.Switch)` 且 `Switch(onCheckedChange = null)`；补齐 `pressableSurface` 与符号键无障碍语义。

#### BUG-26：`DashboardNotificationDialog` 在展示瞬间即持久化“已提示”，中途打断永久丢失首次引导
- **严重级**：**P2**（`product-manager` 原报 P1、`ui-ux-designer` 原报 P3；交叉复审折中校准为 P2）
- **提报与复审**：提报 `product-manager` / `ui-ux-designer`；复审通过 `android-senior-dev`
- **源码位置**：`app/src/main/java/com/github/rosetta/app/dashboard/DashboardNotificationDialog.kt:113-122`
- **根因与代码证据**：延迟 3s 后将 `visible = true` 的同一时刻即写入 `model.notificationPromptShown()`，若弹窗刚出现用户切后台/来电/进程被杀，将永久失去首次通知引导。
- **建议修复方向**：将 `model.notificationPromptShown()` 移至「开启通知」「暂时不用」或主动 `onDismissRequest` 回调中。

#### BUG-27：4 个高风险客体 Rust crate 缺失 `rust_clippy_test`，绕过全仓 Clippy `-Dwarnings` 质量门
- **严重级**：**P2**（`sdet-engineer` 原报 P1；`architect-director` 与 `os-container-expert` 校准为 P2，聚焦 4 个业务客体 crate）
- **提报与复审**：提报 `sdet-engineer`；复审通过 `architect-director`、`os-container-expert`
- **源码位置**：
  - `guest/graphics/egl/BUILD.bazel`（17 `.rs`，0 单测）
  - `guest/graphics/gbm/BUILD.bazel`
  - `guest/graphics/gles/BUILD.bazel`
  - `guest/xta64/BUILD.bazel`（9 `.rs`，0 单测）
- **根因与代码证据**：上述 4 个含大量 `unsafe`/FFI/ELF 装载逻辑的客体 Rust crate 均未配置 `rust_clippy_test`，绕过了 `.bazelrc` 强制的 Clippy `-Dwarnings` 门禁。
- **建议修复方向**：为 4 个 crate 补齐对应平台 `rust_clippy_test` 目标（另可顺带将 `//bazel/toolchains/smoke` 纳入 `_RUST_2024_TARGETS`）。

#### BUG-28：`tools/device` 的 `runBaselineProfile` 未校验 JUnit `OK` 且未清理旧目录，失败时静默覆盖 `app/profiles/`
- **严重级**：**P2**（`sdet-engineer` 原报 P1；`architect-director` 与 `product-manager` 校准为 P2）
- **提报与复审**：提报 `sdet-engineer`；复审通过 `architect-director`、`product-manager`
- **源码位置**：`tools/device/install.go:64-119`（对照 `tools/device/instrument.go:24-34`）
- **根因与代码证据**：`am instrument -w` 在 JUnit 失败时退出码仍为 `0`，`runBaselineProfile` 仅检查 `code != 0` 且运行前未清空 `/sdcard/Android/media/com.github.rosetta.baselineprofile`，失败时会静默拉取旧产物覆盖源码树 `app/profiles/`。
- **建议修复方向**：运行前清空远端产物目录，运行后复用 `instrument.go` 的 `^OK \([1-9][0-9]* tests?\)\s*$` 正则校验日志。

#### BUG-29：`//bazel/lint:py_lint_test` 手工列表遗漏 6 个手写 Python 构建与代码生成脚本
- **严重级**：**P2**
- **提报与复审**：由 `architect-director` 与 `sdet-engineer` 独立发现并共同验证
- **源码位置**：`bazel/lint/BUILD.bazel:90-115`
- **根因与代码证据**：以下 6 个手写 `.py` 未纳入 `_PY_LINT_TARGETS`：`bazel/overlays/box64_codegen.py`、`bazel/toolchains/android_sdk/extract_linux_sdk.py`、`bazel/toolchains/ndk/extract_linux_ndk.py`、`bazel/toolchains/smoke/smoke.py`、`guest/graphics/pack_bundle.py`、`guest/xta64/gen_simple_wrappers.py`。
- **建议修复方向**：在各对应 `BUILD.bazel` 导出 `py_srcs` 并注册到 `_PY_LINT_TARGETS`。

#### BUG-30：`bazel/lint/no_handwritten_c_ffi.py` 漏检省略 ABI 字符串的隐式 `extern { ... }` 块
- **严重级**：**P2**
- **提报与复审**：提报 `sdet-engineer`；复审通过 `architect-director`、`os-container-expert`
- **源码位置**：`bazel/lint/no_handwritten_c_ffi.py:284-314`
- **根因与代码证据**：`_find_extern_blocks` 仅匹配 `extern` 后紧跟 `STRING` token 的形式，Rust 默认 `"C"` ABI 的 `extern { ... }` 与 Rust 2024 `unsafe extern { ... }` 会直接绕过门禁。
- **建议修复方向**：在 `_find_extern_blocks` 中同时匹配 `extern { ... }` 并按隐式 `"C"` ABI 纳入检查。

---

### 3.3 P3 低优先级缺陷（边缘行为 / 性能优化 / 工具卫生 / 文案漂移，9 项）

#### BUG-31：`VideoDecoderHost` 在 `QueuedWork` 单 Looper 线程同步初始化/释放 `MediaCodec`，多路硬解建流时短暂阻塞帧回调
- **严重级**：**P3**
- **提报与复审**：提报 `android-senior-dev`；复审通过 `architect-director`（限定为同进程多路建流抖动）、`product-manager`
- **源码位置**：`runtime/display/android/src/main/kotlin/com/github/rosetta/sys/display/VideoDecoderHost.kt:91-101, 232-326`
- **根因与代码证据**：同一 `display` Worker 进程内，新建/释放第二路 `MediaCodec` 的同步 Binder 耗时（20–100ms）会短暂卡住首路解码的 `MediaCodec.Callback`。
- **建议修复方向**：保留状态机在 `QueuedWork.dispatcher` 串行，按需将耗时的 `createByCodecName`/`configure`/`release` 移至 `Dispatchers.IO`。

#### BUG-32：启动屏静态缓存 `uiMode` 与 `density`，冷启动中途配置变更导致系统栏配色与几何定位错位
- **严重级**：**P3**（`ui-ux-designer` 原报 P2；`android-senior-dev` 与 `product-manager` 校准为 P3）
- **提报与复审**：提报 `ui-ux-designer`；复审通过 `android-senior-dev`、`product-manager`
- **源码位置**：
  - `app/src/main/java/com/github/rosetta/app/dashboard/DashboardScreen.kt:166-171`
  - `app/src/main/java/com/github/rosetta/app/dashboard/launch/DashboardLaunchScreen.kt:60, 71, 506, 542-543`
- **建议修复方向**：`onSurface` 实时读取 `activity.resources.configuration.uiMode`；`DashboardLaunchScreen` 动态读取 `resources.displayMetrics.density`。

#### BUG-33：原生输入引擎硬件鼠标 `MOTION_ACTION_CANCEL` 未强制释放已按下按键
- **严重级**：**P3**
- **提报与复审**：提报 `ui-ux-designer`；复审通过 `android-senior-dev`、`os-container-expert`、`product-manager`
- **源码位置**：`runtime/display/activity-native/src/engine.rs:199-257`
- **根因与代码证据**：`InputEngine::process_mouse()` 对 `MOTION_ACTION_CANCEL` 落入 `_ => {}`，若系统手势打断外接鼠标拖拽且取消事件保留非零 `button_state`，客体可能出现鼠标按键粘连。
- **建议修复方向**：显式匹配 `MOTION_ACTION_CANCEL`，当 `*prev_buttons != 0` 时调用 `emit_button_delta(&mut batch, *prev_buttons, 0, ts)` 并清零 `*prev_buttons`。

#### BUG-34：`DisplaySettingsSheet` 向终端用户直接展示底层工程术语 `Zero-readback KMS` / `零读回 KMS`
- **严重级**：**P3**
- **提报与复审**：提报 `ui-ux-designer`；复审通过 `android-senior-dev`、`product-manager`
- **源码位置**：`app/src/main/res/values/strings.xml:117`、`app/src/main/res/values-zh/strings.xml:117`、`app/src/main/java/com/github/rosetta/app/display/controls/DisplaySettingsSheet.kt:419`
- **建议修复方向**：改为面向终端用户的直白表述（如 `"Hardware accelerated · %1$s"` / `"硬件直出 · %1$s"`）。

#### BUG-35：`DevToolsProvider` `/help` 中英文文案存在两处漂移（真机实测复现）
- **严重级**：**P3**（`product-manager` 原报 P2；`ui-ux-designer` 与 `sdet-engineer` 校准为 P3）
- **提报与复审**：由 `product-manager` 发现、`sdet-engineer` 在真机 `951bc1ce0622` 实测复现；复审通过 `android-senior-dev`、`ui-ux-designer`
- **源码位置**：`devtools/android/src/main/res/values/strings.xml:6`、`devtools/android/src/main/res/values-zh/strings.xml:5`
- **根因与代码证据**：中英文首句均称“提供两条只读路径 / serves two read-only paths”，实际提供 3 条（`/host/devtools`、`/attach/...`、`/help`）；且误称 `/attach` 由 `devtools docker` 调用（实际 `devtools docker` 直连 `adb forward` 抽象 socket）。
- **建议修复方向**：同步修正中英文文案为“三条只读路径 / three read-only paths”并明确 `/attach` 仅由 `devtools runsc` 调用。

#### BUG-36：跨平台 `devtools` CLI 帮助与报错文案 14 处硬编码“Mac”
- **严重级**：**P3**（`product-manager` 原报 P2；`ui-ux-designer` 校准为 P3）
- **提报与复审**：提报 `product-manager`；复审通过 `ui-ux-designer`、`lead`
- **源码位置**：
  - `devtools/cli/src/devtools_cli/commands/runsc_lifecycle.py:99, 114, 147`
  - `devtools/cli/src/devtools_cli/commands/runsc_port_forward.py:27`
  - `devtools/cli/src/devtools_cli/commands/runsc_inspect.py:70, 95, 116, 170, 254, 282`
  - `devtools/cli/src/devtools_cli/commands/runsc_spec.py:57, 98, 143`
  - `devtools/cli/src/devtools_cli/metrics.py:59`
- **建议修复方向**：统一替换为“宿主机”或“本机”。

#### BUG-37：通用代码生成工具 `tools/gobind-bazel/main.go` 硬编码业务 Go build tag `rosetta_mobile_assets`
- **严重级**：**P3**（`architect-director` 原报 P2；`os-container-expert` 校准为 P3）
- **提报与复审**：提报 `architect-director`；复审通过 `os-container-expert`、`product-manager`
- **源码位置**：`tools/gobind-bazel/main.go:60`
- **建议修复方向**：为 `gobind-bazel` 增加 `-tag` 命令行参数，由调用方 Bazel 目标显式传入 `rosetta_mobile_assets`。

#### BUG-38：`tools/device/build.go` 的 `bazelBin()` 在未装 `bazelisk` 时未按 `.bazelversion` 定位已缓存 Bazel
- **严重级**：**P3**（`sdet-engineer` 原报 P2；`architect-director` 校准为 P3）
- **提报与复审**：提报 `sdet-engineer`；复审通过 `architect-director`、`product-manager`
- **源码位置**：`tools/device/build.go:52-60`
- **根因与代码证据**：宿主机未装 `bazelisk` 且 `PATH` 中 `bazel` 为旧版（如 8.3.1）时，未读取 `.bazelversion`（`9.3.3`）探测 `~/.gradle/bazel-toolchains/<ver>/<os>-<arch>/bazel`，导致内部 `bazel` 调用失败。
- **建议修复方向**：读取 `.bazelversion` 并优先探测 Gradle 桥接缓存目录中的匹配 Bazel 版本。

#### BUG-39：`tools/device/shim.go` 的 `runShim` 早期失败未生成 `emission/` 时，`retrieveEmission` 报错掩盖真实测试退出码
- **严重级**：**P3**
- **提报与复审**：提报 `sdet-engineer`；复审通过 `os-container-expert`、`product-manager`
- **源码位置**：`tools/device/shim.go:61-70`
- **建议修复方向**：当 `code != 0` 且 `retrieveEmission` 失败（或 `emission/` 目录不存在）时仅打印告警，保留并返回原始 `status(code)`。

---

## 4. Phase 3 交叉复审驳回与剔除记录（共 5 项）

以下候选在交叉复审会中经团队独立核查源码后**未通过共识，予以剔除**（确保不引入误报、伪需求或过度防御）：

| 原候选 | 原提报 | 裁决 | 驳回 / 剔除依据 |
|---|---|---|---|
| `CAND-35`（悬浮球 22% 边缘半隐易误触系统返回） | `ui-ux-designer` | **整项驳回** | `DisplayFloatingHandle.kt:166` 已显式调用 `.systemGestureExclusion()` 防误触，且半隐态受 `edgePeekEnabled` 开关控制，属远程桌面合理的防遮挡设计。 |
| `CAND-37`（`DisplayConnectionOverlay` 硬编码深色 Hex） | `ui-ux-designer` | **整项驳回** | `DisplayConnectionOverlay.kt:37-44` 刻意采用深色毛玻璃覆盖暗色 Wayland 画布以防进入桌面时闪白，非功能或视觉 Bug。 |
| `CAND-40`（`bazel/overlays` 写 `@rosetta//` / `/mnt/asl/` 与 `INTERP_SLOT_MAGIC` / `ROSETTA_*` 环境变量） | `architect-director` | **整项驳回** | Bazel 外部仓库 overlay 引用主仓目标本就需显式 `@rosetta//`，`/mnt/asl/...` 为客体图形栈既定挂载契约，`INTERP_SLOT_MAGIC` 与构建环境变量为仓内稳定内部契约，不构成缺陷。 |
| `CAND-29` 前半项（`DevToolsProvider` `/attach` 返回完整 Java 堆栈） | `product-manager` | **半项剔除** | `DevToolsProvider` 仅面向 `SHELL_UID`/root/自身调试，且 `devtools/android/src/main/res/values/strings.xml:6` 明确契约 `error is the full Java exception text`，属刻意设计（仅保留 `BUG-22`）。 |
| `CAND-36` 后半项（强制将悬浮球/扩展键栏等触控目标放大至 48dp） | `ui-ux-designer` | **半项剔除** | 全屏桌面悬浮控制件小于 48dp 是控制画面遮挡率的合理产品权衡，不应教条放大挤压视口（仅保留无障碍语义缺陷 `BUG-25`）。 |

---

## 5. 建议修复批次与验证命令

1. **第一批（P1 内核与宿主安全/稳定性，优先修复）**：`BUG-02`、`BUG-03`、`BUG-04`、`BUG-05`、`BUG-06`、`BUG-07`（同步为 `extensions/{virtgpu,v4l2,vinput}` 补最小 Go 单测）。
2. **第二批（P1 客户端与 CLI 核心体验）**：`BUG-01`、`BUG-08`、`BUG-09`。
3. **第三批（P2 并发、UI 交互与质量门补齐）**：`BUG-10`–`BUG-30`。
4. **第四批（P3 卫生与文案收口）**：`BUG-31`–`BUG-39`。

**统一回归验证命令**：
- 全仓质量门：`bazel test --build_tests_only //...`（建议在 RBE 或 Linux 环境下覆盖 13 个 macOS 跳过的 Go 核心单测）
- APK 构建：`bazel build //app:rosetta_debug //app:rosetta_release`
- 真机专项验证（需先确认无活跃容器后再安装）：`bazel run --config=local //tools/device -- instrument -serial <SERIAL> com.github.rosetta.app.DashboardLaunchTest` 及 `bazel run --config=local //tools/device -- go -serial <SERIAL>`
