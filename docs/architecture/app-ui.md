# 应用界面、显示控制与启动管线

[文档目录](../README.md) · [总体架构](overview.md) · [模块职责](modules.md) · [构建指南](../development/building.md) · [运行指南](../guide/running.md)

**`app/` 是建立在通用框架之上的原生 Android 客户端，基于 Jetpack Compose + Hilt + DataStore，集成内嵌 Arcane 管理界面（`rosetta/ui` OCI 镜像）、全屏虚拟显示界面（`DisplayScreen`）以及基于 `StartupEngine` 的并发冷启动 DAG 与 Baseline/Startup Profile 预热体系。**

---

## 界面结构与三层视图栈

`app/`（`base.apk`）在 `AndroidManifest.xml` 中配置框架通用的 `com.github.asl.foundation.split.SplitComponentFactory` 并仅声明唯一入口 Activity `MainActivity`（`MAIN/LAUNCHER`、`launchMode="singleTop"`、`Theme.Rosetta.Starting` 与 `<meta-data android:name="android.app.lib_name" android:value="asl.display.client" />`）：

- **零跳转分包实例化（`SplitComponentFactory` + `ActivityOverride` SPI）**：AMS 启动 `MainActivity` 前，`SplitComponentFactory.instantiateActivity` 经 `SplitServiceCache` 按 `priority` 降序询问已安装的 `ActivityOverride` SPI 提供者：
  - **已安装 `split_display`（含全量单包）**：`app/display/` 注册的 `DisplayActivityOverride`（`priority = 100`）直接返回 `DisplayDashboardActivity()`（`@AndroidEntryPoint : DisplayActivity()`，由 `framework/hilt` 的 `FeatureHiltBridge` 注入 `base` 与 `display` 依赖并由 `GameActivity` 自动读取 `MainActivity` 清单中的 `android.app.lib_name`），全程零反射、零二次 `startActivity` 跳转、100% 保留冷启 `SplashScreen` 延续；
  - **未安装 `split_display`**：无人接管并自动回落到 `base.apk` 内的 `MainActivity`（`@AndroidEntryPoint : ComponentActivity()`，不读取 `lib_name`），仅挂载仪表盘 WebView 与透明 Compose 覆盖层，同样原生延续 `SplashScreen`。
- **状态与 Boss 连接**：显示目标的容器 ID、名称和主题存于 `MainViewModel` 的 `SavedStateHandle`（与 `MainStage`、`WindowSystemBars` 一同留在 `base` 并由 `BaseSingletonBridge`/`BaseActivityBridge` 向 `app/display` 暴露）；主进程内 `ArcaneBootstrap` 与 `DisplayClient` 共用 `framework/process/runtime` 提供的进程级单例 `BossClient` 引用计数 `BIND_AUTO_CREATE | BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` 租约连接 `:boss`（确保前台 `top-app` 调度组与能力双跳继承）；`DisplayClient` 内部经 `DeathHandle`（`binder.linkDeathHandle`）感知 `display:<containerId>` 死亡并即时清理会话。`MainStage` 在 `attach` 时经 `ApkServiceLoader` 挂载可选 `MainStageContributor` SPI（装有 `split_devtools` 时由 `app/devtools` 的 `DevToolsStageContributor` 通过 `BinderDiscovery.instance.publish` 发布 `DisplayExtension`，供宿主机 `devtools display open/close` 远程驱动显示页，零 `Boss` 连接依赖；未安装 `split_display` 时 `open` 直接抛出 `FeatureNotInstalledException`）。
- **常驻视图栈**（由实现 `DefaultLifecycleObserver` 的 `@ActivityScoped MainStage` 统一维护，装有 `split_display` 时经 `@Binds` 注入的 `DisplayStageExtension` 接入显示底层与 HUD）：

| 层次 | 视图载体 | 职责 |
|---|---|---|
| 底层（仅 `split_display`） | `DisplayActivity` 显示表面 | 承载零拷贝 `ASurfaceControl` 硬件显示表面，经 `DisplayActivity.isDisplaySurfaceActive` 与 `displaySurface: StateFlow<DisplaySurface?>` 驱动 `DisplayController`，由 `libasl.display.client.so` 的 `ALooper` 线程直发输入 |
| 中层 | `dashboardContainer` | 永久挂载进程级 `DashboardHost` WebView，切入显示页时仅置为 `View.INVISIBLE` 而不从视图树卸载，避免切回仪表盘时重载页面或丢失滚动位置 |
| 顶层 | 透明 `ComposeView` | 托管 `DashboardScreen`（冷启动/恢复覆盖层）以及可选 `DisplayStageExtension`（`DisplayScreen` 悬浮快捷条/设置抽屉与 `DisplayTransitionHost` 进出转场遮罩） |

```mermaid
flowchart LR
    MF["AndroidManifest（base 唯一入口）<br/>SplitComponentFactory · MainActivity"] -->|"instantiateActivity"| SPI{"ActivityOverride SPI"}
    SPI -->|"split_display 已装"| DISP["DisplayDashboardActivity<br/>（app/display · @AndroidEntryPoint : DisplayActivity）"]
    SPI -->|"未装 display（回落 super）"| BASE["MainActivity<br/>（app base · @AndroidEntryPoint : ComponentActivity）"]
    DISP & BASE -->|"原生 @Inject + by viewModels()"| STG["MainStage + MainViewModel<br/>（base @ActivityScoped / @HiltViewModel）"]
    STG --> BARS["WindowSystemBars<br/>@ActivityScoped 全面屏与系统栏"]
    STG --> D["DashboardScreen → DashboardHost<br/>常驻 WebView"]
    DISP -->|"注入 @Binds DisplayStageExtension"| EXT["DisplayStageExtensionImpl<br/>DisplayTransitionHost · DisplayPreferences"]
    EXT --> S["DisplayScreen → DisplayController"]
    S --> N["runtime/display/{kotlin,rust}/client<br/>DisplayActivity · DisplayClient · libasl.display.client.so"]
```

### 模块分工

| Kotlin / Rust 模块 | 归属包 | 职责 |
|---|---|---|
| `app`、`app.di` | `base` | 进程与 `MainActivity : ComponentActivity()` 壳、`MainStage`、`MainStageHost`、`MainStageContributor` SPI、`DisplayStageExtension` 契约、`MainViewModel`、Hilt 模块（`ActivityModule`、`AppModule`）与跨 Split 入口点 `BaseSingletonBridge` / `BaseActivityBridge` |
| `app/devtools` | `split_devtools` | `DevToolsStageContributor`（`@AutoService(MainStageContributor::class)`，经 `BinderDiscovery.publish` 将 `MainStage` 发布为 `DisplayExtension` 跨进程端点） |
| `app.arcane` | `base` | 容器引导、AndroidKeyStore 凭据加密（`ArcaneCredentials`）和基于共享 `OkHttpClient` 派生的本地 Docker API 通信（`DockerSocketClient`） |
| `app/base`（`app.dashboard`、`app.dashboard.launch`）与 `app/shell-bridge` | `base` | `@ActivityScoped` 的 `DashboardScreen`/`DashboardPrompts`/`DashboardSnapshot`、常驻网页桥（基于 `framework/grpcjsb` `GrpcJsbServer` 暴露 `asl.dashboard.{DashboardService,DashboardHostService}`，并经 `SplitHandlerRegistry.discover` 与强类型 `DashboardServiceContributor : GrpcJsbServiceSpi` 自动挂载 Split 扩展 gRPC 服务；未装 `split_display` 时 `OpenDisplay` 返回 `FAILED_PRECONDITION`，`DisplayBridgeService` 返回 `UNIMPLEMENTED`）、TypeScript 壳脚本（`app/shell-bridge/` 编出 `assets/dashboard/shell_bridge.js`，通过 `@asl/grpcjsb` 消费框架）与启动/恢复覆盖层 |
| `app.preferences`、`app.ui`、`app.ui.theme` | `base` | `AppPreferences`、`TouchModifiers`、`UiMotion`、`WindowSystemBars` 与共享 `RosettaTheme` |
| `app/display`（`app.display`、`app.display.controls`、`DisplayPreferences`） | `split_display` | `DisplayActivityOverride` SPI、`@AndroidEntryPoint DisplayDashboardActivity`、`DisplayActivityModule`（`@Binds DisplayStageExtensionImpl` + `provideDisplayActivity`）、`DisplayBridgeServiceImpl` + `DisplayGrpcServiceContributor`（实现 `DashboardServiceContributor` SPI 暴露 `asl.dashboard.DisplayBridgeService`）、`DisplayPreferences`、`DisplayTransitionHost`、`DisplayController`、`DisplayScreen`、悬浮快捷条与触控设置抽屉 |
| `runtime/display/{kotlin,rust}/client` | `split_display` | 开箱即用的前台显示客户端：`DisplayActivity`、`DisplayClient`（内含 `DisplayConnection`/`DisplayClipboardSync`，直接暴露 UniFFI `DisplayInputClient`）与 `libasl.display.client.so`（原生 `ALooper` 触控/按键/手势/视口缩放、输入法与 `SOCK_SEQPACKET` 直发） |

---

## 仪表盘、全屏显示与统一权限

### 仪表盘与统一视觉

- **设计系统与字体**：`RosettaTheme`（Compose，`Shapes` 阶梯 `6/8/10/12/16/20/26 dp` + `pill`）与 `3rdparty/arcane` 前端（CSS `--radius` `6–32 px`）保持 1:1 对应的暖色 Light / Dark / OLED 表面色、共享字体（`HarmonyOS Sans SC` 6 字重与 `JetBrains Mono Variable` 统一打包于无压缩 `assets/fonts.erofs`：Compose 经 `AppFonts` + `ErofsArchive` + AppFuse 偏移 0 `ParcelFileDescriptor` 走标准 `Font(fileDescriptor = ...)` 懒加载，Arcane WebView 经 `/__rosetta_fonts/` 同源流式直读，并同时通过 `RosettaFontImage` SPI 共享至开启字体/显示的容器）及底部浮动净距（`max(24 dp, insets.bottom + 10 dp)`）。`WindowSystemBars` 配置透明边缘到边缘显示并关闭系统导航栏对比度遮罩（`isNavigationBarContrastEnforced = false`）。
- **常驻 WebView 与同源 gRPC 桥接**：进程级 `DashboardHost` 持有并预热 `DashboardBrowser`（锁定 `LayoutAlgorithm.NORMAL` 与 `textZoom = 100`，经 `DashboardViewport` 与 `DashboardHostService/WatchCommands` 流式下发 `--rosetta-font-scale`/安全区/姿态；运行时 `densityDpi` 变化时以 `saveState`/`restoreState` 原地重建），自动登录本地 `rosetta-ui`（`http://127.0.0.1:3552`）并经 `framework/grpcjsb`（`assets/grpcjsb/bootstrap.js` + `assets/dashboard/shell_bridge.js`）向本机同源提供强类型 Protobuf gRPC 服务（`DashboardService`：`GetStatus`、`ReadConfig`/`UpdateConfig`、`ProbeRegistry`、`OpenDisplay`、`OpenPermissions`、`ReportFirstPage`；`DashboardHostService`：`WatchCommands` 服务端流、`ReportFrame`/`ReportScheme`/`ReportOverlay` 与二进制 `SaveDownload`；`split_display` 通过 `DashboardServiceContributor` 动态挂载 `DisplayBridgeService`：`GetDisplayState`/`ListDisplays`）。Arcane 本地环境容器面板直接读写 Docker `dev.asl.{display,audio,codec,camera}` 标签。

### 显示进出转场状态机

`DisplayTransitionHost`（`@ActivityScoped`）以单一状态机（`Idle` / `Entering` / `Exiting`）集中管理显示页进出，消除切换黑闪与残影：

| 阶段 | 关键步骤与防闪烁保障 |
|---|---|
| **进入显示页** | `PixelCopy` 冻结当前仪表盘覆于顶层并等 **2 帧 VSync** 锁存遮罩 → 经 `WindowSystemBars` 进入沉浸式隐去系统栏并启用 `DisplayActivity.isDisplaySurfaceActive` → 等 `DisplayState.firstFramePresented`（拦截旧方向陈旧帧；超 300 ms 柔和展开状态胶囊）→ 260 ms 穿透淡出 |
| **退出显示页** | 将 `dashboardContainer` 以 `alpha = 0.004f` + 硬件层预热 → 等 `WebView.postVisualStateCallback`（上限 180 ms）与 **1 帧 VSync** → 220 ms 缩放淡入动画（`scale 0.94 → 1.0`、圆角 `24 dp → 0`）→ 再等 **2 帧 VSync** 确认不透明仪表盘被 `SurfaceFlinger` 锁存后才关闭 `DisplayActivity` 显示表面与 `ASurfaceControl`（容器在后台继续运行） |
| **返回手势** | 显示模式下由 Compose `BackHandler` 拦截（优先关闭抽屉与软键盘，正常连接态按偏好发送 `Esc` / `Alt+←` / `Super` 防止误触退出；退出统一由悬浮快捷条触发） |

### 全屏显示与前台客户端交互

`DisplayScreen` 通过 `DisplayController` 与 `runtime/display/{kotlin,rust}/client`（`DisplayActivity`、`DisplayClient` 及直出 UniFFI `DisplayInputClient`）绑定目标容器的 `DisplayRole`：

- **全面屏适配**：将 `DisplayActivity` 显示表面交给 `ASurfaceControl`（Tier 1）物理全屏直扫；`DisplayClient` 内部的 `DisplayEdgeTracker` 统一处理挖孔、系统手势区与横竖屏（挖孔模式由显示设置的「挖孔区域」偏好传入），机制见[全面屏：挖孔、系统手势与旋转](../subsystems/display/desktop.md#全面屏挖孔系统手势与旋转)；系统导航栏安全区独立供原生 HUD 避让。
- **视口、手势与软键盘避让**：`libasl.display.client.so` 在 `ALooper` 线程原生处理多点直触（默认）/ 触控板 / 触控指针切换、`1.0×–4.0×` 双指缩放平移、三指手势（轻点软键盘、上滑 `Super`、下滑 `Super+V`、左右滑 `Alt+Tab`）、`GameTextInput` 中文/Emoji 输入与双向剪贴板同步，经 `SOCK_SEQPACKET` 直发至 `InputHub`。软键盘展开时合并 `WindowInsets.ime` 与辅助键栏高度：一方面经 `setImeOcclusion` 通知支持独占区的客体（如 Phosh），另一方面在客体未自留独占区时将 120 ms 平滑插值的光标矩形经 `DisplayInputClient.updateImeViewport` 交给 Rust 引擎，即使在 `1.0×` 下也自动垂直抬升视口（无光标回退最近 5 s 触控点）。`DisplayClient` 内部同步闭环事件循环、震动反馈与 `FLAG_KEEP_SCREEN_ON`。
- **悬浮 HUD 分层**：含可拖动贴边、2.5 s 自动半透明收折的悬浮球（`DisplayFloatingHandle`）、单行等宽快捷条（`DisplayQuickBar`）、底部控制面板（`DisplayControlHub` / `DisplayShortcutsSheet` / `DisplaySettingsSheet`）、软键盘顶部扩展按键条（`DisplayExtraKeysBar`）与悬浮虚拟鼠标（`DisplayVirtualMousePod`）。

### 统一运行期权限与配置持久化

运行期权限统一经 `framework/foundation/kotlin` 的 `RuntimePermission` SPI（`@AutoService` + `RuntimePermissionRegistry.inspect(context)`）按 `(order, id)` 排序收集并实时查询 Android 授权状态：

| 顺序 | 权限 ID | 声明模块 | 用途 |
|---:|---|---|---|
| 100 | `notifications` | `framework/process/runtime` | Android 13+ 后台运行状态通知 |
| 200 | `bluetooth` | `runtime/bluetooth/kotlin` | Android 12+ 扫描/连接/广播（`neverForLocation`）或 API 29–30 兼容权限 |
| 300 | `microphone` | `runtime/audio/kotlin` | `asl_input` 麦克风采集与 `microphone` FGS 租约 |
| 400 | `camera` | `runtime/camera/kotlin` | `/dev/video0..N` 摄像头采集与 `camera` FGS 租约 |

`DashboardPermissionsDialog` 仅作权限需求与实时状态总览（始终展示全部适用权限的「已授权 / 未授权 / 前往设置」状态，无应用内勾选框与「允许」按钮），所有授权与撤销均委托 Android 原生权限弹窗（点击单项未授权行）或系统应用详情设置页（永久拒绝项与底部「系统设置」按钮）。仪表盘交互稳定 3 秒后若存在未授权且未确认的新能力会自动展示一次，之后随时可从「Rosetta 设置」页的「应用权限」按钮重新打开；每次 `ON_RESUME` 与系统授权回调均通过 `PermissionStateTracker` 同步最新状态并仅对新增授权子系统触发 `RuntimePermission.onGranted(context)`。已确认能力 ID、被拒记录与界面/显示偏好通过 Jetpack DataStore（`AppPreferences`、`DisplayPreferences`）持久化于 `<dataDir>/files/datastore/`。

---

## 并发冷启动 DAG（`StartupEngine`）与加载交接

`RosettaApplication` 通过 `framework/startup` 提供的 `StartupEngine` 按进程精确路由启动任务（`@Trigger(processes = ...)`）：仅主界面进程执行 `DashboardStartupTasks`（其中 `warmPreferences` 直接预热共享 `DataStore<Preferences>`，零显示模块依赖），`:boss` 进程执行 `BossStartupTasks`（打开 `boss.db` 并以 `ISOLATE` 后台任务按需清理已卸载 Split 的 `ZstdBundle` 孤儿目录），`:employee*` 与测试进程零启动任务。

```mermaid
flowchart TB
    A["RosettaApplication<br/>StartupEngine 按进程路由"] --> B["MainActivity 启动页<br/>角色动画 → 静帧 → 状态胶囊与骨架"]
    A --> P["preferences（隔离预热）"]
    A --> CFG["arcane_config"]
    A --> ENG["boss_engine"]
    ENG --> LP["loopback_default_ip（隔离）"]
    ENG & CFG --> CONT["arcane_container"]
    A --> W["dashboard_browser<br/>（Main 预热 WebView + CookieManager）"]
    CONT & W --> SIGN["arcane_sign_in"]
    SIGN & W --> D["dashboard_load<br/>复用已预热 WebView 打开 /containers"]
    D --> E["Svelte 挂载当前环境列表或空状态"]
    E --> F["网页桥通知并测量导航<br/>postVisualStateCallback"]
    F --> G["启动界面原位淡出<br/>调用 reportFullyDrawn()"]
    B --> G
```

- **登录预热与 Profile 优化**：容器就绪后经 `HttpURLConnection` 请求 Arcane 认证接口并将 `Set-Cookie` 写入 `CookieManager` 立即 `flush()`，让 WebView 直接携带有效会话打开；首屏交接完成调用 `reportFullyDrawn()`。`app/` 接入 `androidx.profileinstaller` 并随 Release APK 打包由 `//app/benchmark` 采集的 Baseline Profile 与 Startup Profile（`app/profiles/{baseline,startup}-prof.txt`）。
- **三级 WebView gRPC 桥接兼容（覆盖至 API 29 / Chromium 74+）**：`AndroidWebViewGrpcJsbBridge` 按 `WebViewOriginPolicy` 仅向本机同源主帧 `http://127.0.0.1:3552` 统一托管 `assets/grpcjsb/bootstrap.js` 与 `assets/dashboard/shell_bridge.js`（均由 `esbuild` 降级至 `chrome74`）：WebView ≥ 116 走 `WEB_MESSAGE_LISTENER` + `ArrayBuffer` 零 Base64 二进制帧与 `DOCUMENT_START_SCRIPT`；82–115 走 `WEB_MESSAGE_LISTENER` Base64（106+ 用 `DOCUMENT_START_SCRIPT`，82–105 自动通过框架内置 `WebViewHtmlScriptInjector` 完成 `<head>` 注入）；API 29 原装 Chromium 74–81 降级为主线程校验同源的 `@JavascriptInterface` + `evaluateJavascript` Base64 + `<head>` 注入。

### 启动骨架与状态交接

- **启动主题**：仅设于 `MainActivity`（`@drawable/mascot_splash`，无独立图标底板的 `Theme.SplashScreen`，浅粉底色 `#FAD2E8`，288 × 288 dp 画布、192 dp 安全圆）。API 31+ 播放单次 1000 ms 原生 `AnimatedVectorDrawable`；API 29–30 显示静态 PNG 肖像（眨眼比耶姿态）。
- **0–900 ms 就绪**：不展示骨架，启动界面 260 ms 穿透淡出（角色放大 6%）。
- **超过 900 ms**：480 ms 收拢动画将角色沿弧线缩入底部状态胶囊（宽 ≤ 448 dp，导入内置镜像时显示真实字节进度），下方浮现与网页布局 1:1 对应的 Compose `DashboardSkeleton`（宽屏 ≥ 600 dp 自动切换侧栏 + 8 行表格 + 32 dp 底部引擎状态栏）。
- **就绪与错误卡**：网页桥上报首屏并经 `WebView.postVisualStateCallback` 确认已提交绘制后原位淡出（竖屏紧凑态做 320 ms 对位交接）。服务准备失败或前台连续 45 秒未就绪（后台暂停计时）时，状态胶囊向上展开错误卡展示可选中的原始错误与重试按钮。

### WebView 渲染进程恢复

正常退后台再返回时若渲染进程存活则直接恢复画面；若后台被系统回收（`onRenderProcessGone(didCrash = false)`）：

- 仪表盘离开前台时由 `DashboardSnapshot`（`onTopResumedActivityChanged(false)` / `onPause`）经 `PixelCopy.request` 截取页面原始 `Bitmap`；
- 回到前台由 `DashboardRestoreScreen` 通过 `dev.chrisbanes.haze:haze-blur-android`（`blurRadius = 8.dp`、`blurEnabled(true)`，API 31+ 走原生 `RenderEffect`，API 29–30 走 `RenderScript` 真高斯模糊）铺设模糊截图，同时新建 WebView 并 `restoreState`；300 ms 内完成 `postVisualStateCallback` 则 120 ms 无缝淡出，超过 300 ms 显示“正在恢复页面”状态胶囊，失败才退回错误卡。

---

## 启动页素材管线

角色原图归档在 `app/artwork/`。Bazel（`//app/base:splash_portraits`）在构建期按 288 dp 画布将 `app/artwork/mascot-splash-still.png` 逐级采样为 ldpi～xxxhdpi 六种密度的 `mascot_splash_still.png`；受早期设备硬件矢量绘制开销限制，API 29–30 直接显示静态肖像，API 31+ 播放原生 AVD。[App Lint 配置](../../app/base/lint.xml)对动画矢量底图豁免 `VectorPath`/`VectorRaster`，并对留在 `base` 供 Split 清单 `dist:title` 消费的 `feature_*_title` 资源配置精准 `UnusedResources` 豁免（显示 HUD 的 `ic_display_*` 图标与 `display_*` 多语言文案直接归属 `app/display/src/main/res/` 并随 `split_display` 独立打包为 `--package-id 0x81` 的 `resources.arsc`）。

官方参考：[AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen) · [迁移与启动主题](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)。
