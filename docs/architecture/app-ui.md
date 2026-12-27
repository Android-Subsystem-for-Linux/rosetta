# 应用界面、显示控制与启动管线

[文档目录](../README.md) · [总体架构](overview.md) · [模块职责](modules.md) · [构建指南](../development/building.md) · [运行指南](../guide/running.md)

**`app/` 是建立在通用框架之上的原生 Android 客户端，基于 Jetpack Compose、Hilt 与 DataStore 构建。** 它集成宿主原生 WebUI（`app/webui/`，运行于独立 `:webui` `LifecycleService` 进程）、全屏虚拟显示界面（`DisplayScreen`），并通过 `StartupEngine` 并发冷启动 DAG 与 Baseline/Startup Profile 预热缩短首屏时间。

---

## 界面结构与三层视图栈

`app/base/` 在 `AndroidManifest.xml` 中配置通用的 `SplitComponentFactory`，仅声明唯一入口 Activity `MainActivity`。该入口配置了 `MAIN/LAUNCHER`、`launchMode="singleTop"`、`Theme.Rosetta.Starting` 以及 `android.app.lib_name = asl.graphics.client`。

### 零跳转分包实例化

AMS 创建 `MainActivity` 前，`SplitComponentFactory.instantiateActivity` 经 `SplitServiceCache` 按 `priority` 降序查询已安装的 `ActivityOverride` SPI：

- **已安装 `split_graphics`（含全量单包）**：`app/graphics/` 的 `DisplayActivityOverride` 直接返回 `DisplayDashboardActivity`（继承 `DisplayActivity`，经 `FeatureHiltBridge` 注入跨包依赖）。全程零反射、零二次 `startActivity` 跳转，并完整延续冷启 `SplashScreen`。
- **未安装 `split_graphics`**：无提供者接管，自动回落到 `base.apk` 内的 `MainActivity`，仅挂载仪表盘 WebView 与透明 Compose 覆盖层，同样原生延续 `SplashScreen`。

### 状态管理、Supervisor 连接与 DevTools 扩展

- **状态保存**：显示目标的容器 ID、名称与主题存在 `MainViewModel` 的 `SavedStateHandle`。它与 `MainStage`、`WindowSystemBars` 一并留在 `base`，经 `BaseSingletonBridge`/`BaseActivityBridge` 向 `app/graphics` 暴露。
- **Supervisor 与 WebUI 连接租约**：主进程内 `DisplayClient` 经进程级单例 `SupervisorClient` 引用计数租约连接 `:supervisor`；`WebUiClient` 独立于 `:supervisor` 直接以 `BIND_AUTO_CREATE | BIND_IMPORTANT` 绑定应用层 `:webui` 进程，保障 `top-app` 调度组继承且零侵入 `framework/process/`。`DisplayClient` 经 `DeathHandle` 感知 `graphics:<containerId>` 退出并即时清理会话。
- **DevTools 扩展**：`MainStage` 在 `attach` 时经 `ApkServiceLoader` 挂载 `MainStageContributor` SPI。装有 `split_devtools` 时，`DevToolsStageContributor` 通过 `BinderDiscovery` 发布 `DisplayExtension` 供宿主机远程驱动显示页。未装 `split_graphics` 时 `open` 直接抛出 `FeatureNotInstalledException`。

### 常驻视图栈

`@ActivityScoped MainStage` 统一维护三层常驻视图栈，装有 `split_graphics` 时经 `@Binds` 注入的 `DisplayStageExtension` 接入显示底层与悬浮 HUD：

| 层次 | 视图载体 | 职责 |
|---|---|---|
| 底层（仅 `split_graphics`） | `DisplayActivity` 显示表面 | 承载零拷贝 `ASurfaceControl` 硬件显示表面，驱动 `DisplayController` 并由 `libasl.graphics.client.so` 的 `ALooper` 线程直发输入 |
| 中层 | `dashboardContainer` | 永久挂载进程级 `DashboardHost` WebView；切入显示页时仅置 `View.INVISIBLE` 而不卸载，切回仪表盘时不重载页面或丢失滚动位置 |
| 顶层 | 透明 `ComposeView` | 托管 `DashboardScreen` 启动/恢复覆盖层，以及可选 `DisplayStageExtension` 的悬浮 HUD 与进出转场遮罩 |

```mermaid
flowchart LR
    MF["AndroidManifest · base 唯一入口<br/>SplitComponentFactory · MainActivity"] -->|"instantiateActivity"| SPI{"ActivityOverride SPI"}
    SPI -->|"split_graphics 已装"| DISP["DisplayDashboardActivity<br/>app/graphics · DisplayActivity"]
    SPI -->|"未装 graphics · 回落 super"| BASE["MainActivity<br/>app/base · ComponentActivity"]
    DISP & BASE -->|"原生 @Inject + viewModels"| STG["MainStage + MainViewModel"]
    STG --> BARS["WindowSystemBars<br/>全面屏与系统栏"]
    STG --> D["DashboardScreen → DashboardHost<br/>常驻 WebView"]
    DISP -->|"注入 DisplayStageExtension"| EXT["DisplayStageExtensionImpl<br/>转场与显示偏好"]
    EXT --> S["DisplayScreen → DisplayController"]
    S --> N["runtime/graphics/{kotlin,rust}/client<br/>DisplayActivity · DisplayClient"]
```

### 模块分工

| 模块 | 归属包 | 职责 |
|---|---|---|
| `app`、`app.di` | `base` | `MainActivity` 壳、`MainStage`、`MainStageContributor`/`DisplayStageExtension` SPI、`MainViewModel` 与跨 Split Hilt 入口点 |
| `app/devtools` | `split_devtools` | `DevToolsStageContributor`，经 `BinderDiscovery` 将 `MainStage` 发布为 `DisplayExtension` 跨进程端点 |
| `app/webui/{go,kotlin,ts}` | `base` | 宿主原生管理界面：独立 `:webui` `LifecycleService`（`WebUiService`、`WebUiControl`、`WebUiClient`、`WebUiCredentials`、`WebUiHostBridge`）、`gobind` `libasl.webui.so` 与 SvelteKit 前端（合入 `src/lib/rosetta/{bridge,shell}.ts`，打包至 `assets/webui/`） |
| `app/base` | `base` | `DashboardScreen`、常驻 WebView 与 `GrpcJsbServer`（暴露 `DashboardService`/`DashboardHostService`，按 SPI 挂载扩展服务） |
| `app.preferences`、`app.ui` | `base` | `AppPreferences`、触控手势修饰符、动效规范、`WindowSystemBars` 与共享 `RosettaTheme` |
| `app/graphics` | `split_graphics` | `DisplayActivityOverride`、`DisplayDashboardActivity`、`DisplayGrpcServiceContributor`（实现 `DashboardServiceContributor` SPI，贡献 `DisplayBridgeService` gRPC 服务）、`DisplayPreferences`、转场状态机与悬浮 HUD |
| `runtime/graphics/{kotlin,rust}/client` | `split_graphics` | 前台显示客户端：`DisplayActivity`、`DisplayClient`（含连接与剪贴板同步）及原生输入/IME 引擎 `libasl.graphics.client.so` |

---

## 仪表盘、全屏显示与统一权限

### 仪表盘与统一视觉

- **主题与圆角**：`RosettaTheme`（Compose）与 `app/webui/ts` 前端保持 1:1 对应的暖色 Light / Dark / OLED 表面色、圆角阶梯及底部浮动净距；`WindowSystemBars` 配置透明边缘到边缘显示并关闭导航栏对比度遮罩。
- **共享字体**：`HarmonyOS Sans SC`（6 字重）与 `JetBrains Mono Variable` 统一封装于 `lib/arm64-v8a/libasl.erofs.fonts.so`（逻辑名 `fonts.erofs`，16 KiB ELF64 只读 `.so`）。Compose 经 `ErofsArchive.mapEntryByteBuffer` 零拷贝 `MappedByteBuffer` 与 `AndroidFont`（`Font.Builder(buffer.duplicate())`）懒加载，WebView 经 `/__rosetta_fonts/` 同源流式直读，外部浏览器由 `WebUiService` 经 `AssetSlices.locateErofsSlice("fonts.erofs")` 传给 Go `staticfs.go` 按请求懒开区间（兼容 fat APK 与 AAB 分包、零空闲常驻 FD），容器经 `RosettaFontImage` SPI 共享，详见[运行期资产](../subsystems/kernel/assets-and-rootfs.md#宿主工具资产与-ui-字体)。
- **常驻 WebView**：进程级 `DashboardHost` 持有并预热空白 `DashboardBrowser`（锁定 `LayoutAlgorithm.NORMAL` 与 `textZoom = 100`）；拿到 `:webui` 动态监听端口后（默认 `http://127.0.0.1:3552`，冲突回落随机端口）绑定动态 `origin`、写入 `mintLocalSession()` 会话 Cookie 并直开首页。`densityDpi` 变化时以 `saveState`/`restoreState` 原地重建。
- **同源 gRPC 服务**：经 `framework/grpcjsb` 向本机同源提供 `DashboardService` 与 `DashboardHostService`，装有 `split_graphics` 时经 `DashboardServiceContributor` SPI（`DisplayGrpcServiceContributor`）挂载 `DisplayBridgeService`。WebUI 本地容器面板直接读写 `dev.asl.{graphics,audio,codec,camera}` 标签。

### 显示进出转场状态机

`DisplayTransitionHost`（`@ActivityScoped`）以单一状态机（`Idle` / `Entering` / `Exiting`）集中管理显示页进出，消除切换黑闪与残影：

| 阶段 | 关键步骤与防闪烁保障 |
|---|---|
| **进入显示页** | `PixelCopy` 冻结当前仪表盘并等 **2 帧 VSync** 锁存遮罩 → 进入沉浸式并启用 `DisplayActivity` 显示表面 → 等 `firstFramePresented`（超 300 ms 展示状态胶囊）→ 260 ms 穿透淡出 |
| **退出显示页** | 硬件层预热 `dashboardContainer` → 等 `postVisualStateCallback` 与 **1 帧 VSync** → 220 ms 缩放淡入 → 再等 **2 帧 VSync** 确认锁存后关闭显示表面（容器继续运行） |
| **返回手势** | 显示模式下由 `BackHandler` 拦截：优先关抽屉与软键盘，正常连接态按偏好发送 `Esc` / `Alt+←` / `Super` 防误退；退出由悬浮快捷条触发 |

### 全屏显示与前台客户端交互

`DisplayScreen` 经 `DisplayController` 与 `runtime/graphics/{kotlin,rust}/client` 绑定目标容器的 `GraphicsService`：

- **全面屏适配**：显示表面交给 `ASurfaceControl`（Tier 1）物理全屏直扫；`DisplayEdgeTracker` 统一处理挖孔、系统手势区与旋转，详见[全面屏适配](../subsystems/graphics/desktop.md#全面屏挖孔系统手势与旋转)；系统导航栏安全区独立供原生 HUD 避让。
- **触控、手势与输入法**：`libasl.graphics.client.so` 在 `ALooper` 线程处理多点直触、触控板、触控指针与 `1.0×–4.0×` 缩放平移。同时承载三指手势、`GameTextInput` 中文/Emoji 输入与双向剪贴板同步，经 `SOCK_SEQPACKET` 直发 `InputHub`。
- **软键盘避让与悬浮 HUD**：软键盘展开时合并 `WindowInsets.ime` 与辅助键栏高度，一方面经 `setImeOcclusion` 通知支持独占区的客体，另一方面由 Rust 引擎平滑抬升光标视口（即使在 `1.0×` 下也自动抬升）。HUD 分层包含可自动收折悬浮球、快捷条、底部控制抽屉、软键盘扩展键条与虚拟鼠标。

### 统一运行期权限与配置持久化

运行期权限统一经 `RuntimePermission` SPI（`RuntimePermissionRegistry.inspect`）按 `(order, id)` 收集并实时查询授权状态：

| 顺序 | 权限 ID | 声明模块 | 用途 |
|---:|---|---|---|
| 100 | `notifications` | `framework/process/runtime` | Android 13+ 后台运行状态通知 |
| 200 | `bluetooth` | `runtime/bluetooth/kotlin` | Android 12+ 蓝牙扫描/连接/广播（`neverForLocation`）或 API 29–30 兼容权限 |
| 300 | `microphone` | `runtime/audio/kotlin` | `asl_input` 麦克风采集与 `microphone` FGS 租约 |
| 400 | `camera` | `runtime/camera/kotlin` | `/dev/video0..N` 摄像头采集与 `camera` FGS 租约 |

- **只读总览、系统授权**：`DashboardPermissionsDialog` 仅展示全部适用权限的「已授权 / 未授权 / 前往设置」实时状态；点击未授权项直接唤起 Android 系统弹窗，永久拒绝项与底部入口跳转系统设置。
- **展示时机与刷新**：仪表盘首次稳定停留 3 秒且存在未确认的新增权限时自动弹出一次，之后随时可从「Rosetta 设置 → 应用权限」打开；每次 `ON_RESUME` 与系统回调同步最新状态，仅对新增授权子系统触发 `onGranted`。
- **偏好持久化**：已确认能力、被拒记录与界面/显示偏好经 Jetpack DataStore（`AppPreferences`、`DisplayPreferences`）持久化于 `<dataDir>/files/datastore/`。

---

## 并发冷启动 DAG（`StartupEngine`）与加载交接

`RosettaApplication` 通过 `framework/startup` 的 `StartupEngine` 按进程路由启动任务：

- **主界面进程**：执行 `DashboardStartupTasks`，从 `t=0` 三路并行预热 `DataStore`、空白 WebView、`WebUiClient` 绑定 `:webui` 与 `:supervisor` / `engine` 连接。
- **`:supervisor` 进程**：执行 `SupervisorStartupTasks`，打开 `supervisor.db` 并以非阻塞 `ISOLATE` 任务清理已卸载 Split 的 `ZstdBundle` 孤儿目录。
- **`:webui`、`:employee*` 与测试进程**：零启动任务，保持最小启动开销（`WebUiService.onCreate()` 仅设置 `PR_SET_DUMPABLE`）。

```mermaid
flowchart TB
    A["RosettaApplication<br/>StartupEngine 按进程路由"] --> B["MainActivity 启动页<br/>角色动画 → 静帧 → 状态胶囊与骨架"]
    A --> P["preferences · 隔离预热"]
    A --> W["dashboard_browser<br/>t=0 预热空白 WebView + CookieManager"]
    A --> WC["webui_connect<br/>t=0 直接 bindService :webui"]
    A --> ENG["supervisor_engine<br/>t=0 并行连 :supervisor → engine socketPath"]
    ENG --> LP["loopback_default_ip · 隔离"]
    WC & ENG --> WR["webui_ready<br/>ensureStarted + mintLocalSession"]
    WR & W --> D["dashboard_load<br/>绑定动态 origin 打开 /containers"]
    D --> E["Svelte 挂载当前环境列表或空状态"]
    E --> F["网页桥通知并等待<br/>postVisualStateCallback"]
    F --> G["启动界面原位淡出<br/>reportFullyDrawn"]
    B --> G
```

- **免密本地会话与 Profile 优化**：`:webui` 与 `engine` 均就绪后，`webui_ready` 经同 UID Binder 调用 `WebUiControl.ensureStarted(socketPath)` 与 `mintLocalSession()`（内存直签、零密码校验、零 Argon2id），将 `Set-Cookie` 写入 `CookieManager` 并立即 `flush()`；外部浏览器访问 `http://127.0.0.1:<port>` 或 `http://localhost:<port>`（`adb forward`）继续维持本地会话鉴权。首屏交接完成调用 `reportFullyDrawn()`，Release 包同时内置 Baseline 与 Startup Profile。
- **本地资产拦截与三级 WebView gRPC 桥接兼容**：`DashboardBrowser` 在 `shouldInterceptRequest` 中直接服务 `/__rosetta_fonts/*` 与 APK 压缩资产 `assets/webui/*`（仅 `/api/*` 与 WebSocket 放行到 `127.0.0.1:<port>`），并向 `AndroidWebViewGrpcJsbBridge` 注入本地资产 `documentFetcher` 兼容 WebView 74–105；原壳脚本逻辑已并入 `app/webui/ts/src/lib/rosetta/shell.ts`（在外部浏览器由 `isGrpcJsbAvailable()` 门控安全空转）。按系统 WebView 版本自动适配：

| WebView Chromium 版本 | 传输通道 | 载荷编码 | 脚本注入方式 |
|---|---|---|---|
| **≥ 116** | `WEB_MESSAGE_LISTENER` | 原生 `ArrayBuffer` 零 Base64 二进制帧 | `DOCUMENT_START_SCRIPT` |
| **82 – 115** | `WEB_MESSAGE_LISTENER` | Base64 文本帧 | 106+ 用 `DOCUMENT_START_SCRIPT`；82–105 用内置 `<head>` 注入 |
| **74 – 81（API 29 原装）** | 主线程校验同源 `@JavascriptInterface` + `evaluateJavascript` | Base64 文本帧 | 内置 `WebViewHtmlScriptInjector` `<head>` 注入 |

### 启动骨架与状态交接

- **启动主题**：仅设于 `MainActivity`（浅粉底色 `#FAD2E8`，288 × 288 dp 画布、192 dp 安全圆）；API 31+ 播放单次 1000 ms 原生 `AnimatedVectorDrawable`，API 29–30 显示静态 PNG 肖像。
- **0–900 ms 就绪**：不展示骨架，启动界面 260 ms 穿透淡出（角色放大 6%）。
- **超过 900 ms**：480 ms 收拢动画将角色缩入底部状态胶囊，下方浮现与网页 1:1 对应的 Compose `DashboardSkeleton`。
- **就绪与错误卡**：网页桥上报首屏并经 `postVisualStateCallback` 确认绘制后淡出；服务失败或前台连续 45 秒未就绪（后台暂停计时）时，状态胶囊展开错误卡提供原始错误与重试按钮。

### WebView 渲染进程恢复

退后台再返回时，若渲染进程存活则直接复用画面；若被系统回收（`onRenderProcessGone(didCrash = false)`）：

- 离开前台时由 `DashboardSnapshot` 经 `PixelCopy` 截取原始画面。回到前台后，由 `DashboardRestoreScreen` 通过 `haze-blur-android`（8 dp 高斯模糊，API 31+ 走 `RenderEffect`，API 29–30 走 `RenderScript`）铺设模糊背景并重建 WebView。
- 若 300 ms 内完成 `postVisualStateCallback` 则 120 ms 无缝淡出；超时展示“正在恢复页面”胶囊，仅在恢复失败时退回错误卡。

---

## 启动页素材管线

构建期消费的启动页静态肖像（`mascot-splash-still.png`）存放在 `app/artwork/`（其余角色设定与品牌展示图归档于 `docs/assets/mascot/`，详见[看板娘与视觉设定](../guide/mascot.md)）。Bazel（`//app/base:splash_portraits`）在构建期将静态肖像按 288 dp 画布采样为 ldpi～xxxhdpi 六种密度的 PNG 供 API 29–30 使用，API 31+ 则播放原生动画矢量图。

[App Lint 配置](../../app/base/lint.xml)对动画矢量底图豁免 `VectorPath`/`VectorRaster`，并对 Split 清单 `dist:title` 消费的 `feature_*_title` 配置 `UnusedResources` 豁免。显示 HUD 图标与文案归属 `app/graphics/src/main/res/`，随 `split_graphics` 以 `--package-id 0x81` 独立打包。

官方参考：[AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen) · [迁移与启动主题](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)。
