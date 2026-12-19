# 应用界面、显示控制与启动管线

[文档目录](../README.md) · [总体架构](overview.md) · [模块职责](modules.md) · [构建指南](../development/building.md) · [运行指南](../guide/running.md)

**`app/` 是建立在通用框架之上的原生 Android 客户端，基于 Jetpack Compose + Hilt + DataStore，集成内嵌 Arcane 管理界面（`rosetta/ui` OCI 镜像）、全屏虚拟显示界面（`DisplayScreen`）以及基于 `StartupEngine` 的并发冷启动 DAG 与 Baseline/Startup Profile 预热体系。**

---

## 界面结构与设计一致性

`MainActivity` 继承自 `runtime/display/client/android` 的 `DisplayActivity`（内部收口底层原生 `SurfaceView`/`SurfaceHolder` 与 `RGBA_8888` 窗口配置），是唯一的应用 Activity，仅作为 37 行生命周期壳层，将全部窗口、视图栈与界面编排委托给 Hilt `@ActivityScoped` 注入的 `MainStage`（同时在 `attach` 时向 `:boss` 注册 `DisplayExtension`，供宿主机 `devtools display open/close` 远程驱动显示页）。显示目标的容器 ID、名称和主题存进 `MainViewModel` 的 `SavedStateHandle`，重建界面时按目标重新连接；主进程内 `ArcaneBootstrap` 与 `DisplayClient`（经 `framework/process/runtime` 的 `@Singleton BossClient`）共用引用计数 `BIND_AUTO_CREATE | BIND_IMPORTANT` 租约连接 `:boss`（保证前台 `top-app` 调度组继承），`DisplayClient` 内部通过 `DeathHandle`（`binder.linkDeathHandle`）感知 `display:<containerId>` 死亡并即时清理会话。`MainStage` 实现 `DefaultLifecycleObserver` 并管理常驻三层栈：

1. **底层（`DisplayActivity` 显示表面）**：承载零拷贝 `ASurfaceControl` 硬件显示表面，经 `DisplayActivity.isDisplaySurfaceActive` 与 `displaySurface: StateFlow<DisplaySurface?>` 驱动 `DisplayController`，并由 `libasl.display.client.so` 的 `ALooper` 线程直发输入；
2. **中层（`dashboardContainer`）**：永久挂载进程级 `DashboardHost` WebView，切入显示页时仅置为 `View.INVISIBLE` 而不从视图树卸载，彻底避免切回仪表盘时重载页面或丢失滚动位置；
3. **顶层（透明 `ComposeView`）**：托管 `DashboardScreen`（冷启动/恢复覆盖层）、`DisplayScreen`（悬浮快捷条与设置抽屉），以及由 `DisplayTransitionHost` 统一驱动的进出转场遮罩。

```mermaid
flowchart LR
    ACT["MainActivity<br/>37 行 DisplayActivity 壳"] --> STG["MainStage<br/>@ActivityScoped 三层栈 & 生命周期"]
    STG --> BARS["WindowSystemBars<br/>@ActivityScoped 全面屏与系统栏"]
    STG --> TR["DisplayTransitionHost<br/>Idle / Entering / Exiting 状态机"]
    STG --> VM["MainViewModel<br/>显示目标"]
    VM -->|无目标| D["DashboardScreen<br/>@ActivityScoped · 常驻 WebView"]
    VM -->|有目标| S["DisplayScreen<br/>DisplayActivity 表面 + DisplayClient"]
    D --> H["DashboardHost<br/>进程级 WebView"]
    S --> C["DisplayController<br/>悬浮 HUD、偏好与转场"]
    C --> N["runtime/display/client<br/>DisplayActivity · DisplayClient · libasl.display.client.so"]
```

| Kotlin / Rust 模块 | 职责 |
|---|---|
| `app`、`app.di` | 进程与 `MainActivity : DisplayActivity()` 壳、`MainStage` 三层视图栈、`MainViewModel`、Hilt 模块（`ActivityModule` 等） |
| `app.arcane` | 容器引导、登录凭据和 Docker API 通信 |
| `app.dashboard`、`app.dashboard.launch` | `@ActivityScoped` 的 `DashboardScreen`/`DashboardPrompts`/`DashboardSnapshot`、常驻网页桥与启动/恢复覆盖层 |
| `app.display`、`app.display.controls` | `DisplayTransitionHost` 进出转场状态机、`DisplayController`（消费 `DisplayClient` 的 HUD/偏好/返回键控制器）、`DisplayTransitionOverlay`、悬浮快捷条与触控设置抽屉 |
| `runtime/display/client/{android,native}` | 开箱即用的显示客户端 `DisplayActivity`、`DisplayClient`（内含 `DisplayConnection`/`DisplayClipboardSync`，直接暴露 UniFFI `DisplayInputClient`）与 `libasl.display.client.so`（原生 `ALooper` 触控/按键/手势/视口缩放、输入法与 `SOCK_SEQPACKET` 直发） |
| `app.preferences`、`app.ui`、`app.ui.theme` | DataStore 偏好、`WindowSystemBars` 全面屏/沉浸式系统栏单一所有者与共享 Compose 主题 |

显示进出转场由 `@ActivityScoped` 的 `DisplayTransitionHost` 以单一状态机（`Idle` / `Entering` / `Exiting`）集中管理：

- **进入显示页**：先用 `PixelCopy` 冻结当前仪表盘覆于顶层并等待 **2 帧 VSync** 锁存遮罩，再经 `WindowSystemBars` 进入沉浸式隐去系统栏并挂载 `mSurfaceView`；等待 `DisplayState.firstFramePresented`（在分辨率/方向与当前窗口匹配或超时前拦截旧方向陈旧帧；超过 300 ms 未到达时柔和展开状态胶囊），随后以 260 ms 缓动穿透淡出。
- **退出显示页**：先将 `dashboardContainer` 以 `alpha = 0.004f` + 硬件层预热，等待 `WebView.postVisualStateCallback`（上限 180 ms）与 **1 帧 VSync** 后执行 **220 ms** 缩放淡入动画（`scale 0.94 → 1.0`、圆角 `24 dp → 0`）；动画完成后再等待 **2 帧 VSync** 确认不透明仪表盘被 `SurfaceFlinger` 锁存，随后才提交关闭销毁 `mSurfaceView`/`ASurfaceControl`，彻底消除退出黑闪与残影。退出仅断开前端表面与输入通道，容器继续在后台运行。
- **返回手势**：显示模式下由 Compose `BackHandler` 拦截（优先关闭抽屉与软键盘，正常连接态按偏好向客体发送 `Esc` / `Alt+←` / `Super`，防止误触退出；退出显示统一由悬浮快捷条「退出显示」触发）。

- **原生与 WebUI 统一视觉、字体与全面屏**：`RosettaTheme`（Compose，`Shapes` 阶梯 `6/8/10/12/16/20/26 dp` + `pill`）与 `3rdparty/arcane` 前端（CSS `--radius` `6–32 px`）保持 1:1 对应的暖色 Light / Dark / OLED 表面色、统一字体（APK 打包 `HarmonyOS Sans SC` 6 字重经 `/__rosetta_fonts/` 与 Compose 共用，等宽用 `JetBrains Mono`）及底部浮动净距（`max(24 dp, insets.bottom + 10 dp)`）。`WindowSystemBars` 配置透明边缘到边缘显示并在 Kotlin 与 `values{,-night}/themes.xml` 关闭系统强制导航栏对比度遮罩（`isNavigationBarContrastEnforced = false` / `android:enforceNavigationBarContrast`），使手势条与底色无缝融合。
- **主界面（`DashboardScreen`）**：由进程级协调器 `DashboardHost` 持有并预热 `DashboardBrowser`（系统 WebView，永久附着于 `dashboardContainer`，锁定 `LayoutAlgorithm.NORMAL` 与 `textZoom = 100`，通过 `DashboardViewport` 实时下发 `--rosetta-font-scale` 响应系统字号缩放；运行时 `densityDpi` 变化时以 `saveState`/`restoreState` 原地重建 WebView 刷新 Chromium DIP 缩放），自动登录本地 `rosetta-ui`（`http://127.0.0.1:3552`）并经 `assets/bridge.js` 向本机同源提供 `window.rosettaBridge`（包含 `getStatus`、`readConfig`/`updateConfig`（`daemon.json`）、`probeRegistry`、`openDisplay`/`getDisplayState`/`listDisplays` 与浮层返回拦截；容器显示/音频开关由 Arcane 前端直接写入 Docker `dev.asl.{display,audio}` 标签）。
- **全屏显示界面（`DisplayScreen`）**：通过 `DisplayControl` 绑定目标容器的 `DisplayTrade`，将 `DisplayActivity` 表面交给 `ASurfaceControl`（Tier 1）物理全屏直扫；经 `updateSafeInsets` 将 `WindowInsets.displayCutout` 物理挖孔安全区及宿主时区（`ASL_HOST_TZ`）原子写入 `/mnt/asl/run/display/safe-insets.env`，系统手势/导航栏安全区独立供原生 HUD 避让：
  - **视口、手势与软键盘自动抬升**：Rust 输入引擎（`libasl.display.client.so`，经 `DisplayInputClient` 封装）支持 `1.0×–4.0×` 视口缩放/双指平移与完整三指手势（轻点开关软键盘、上滑 `Super` 概览、下滑 `Super+V` 快捷设置、左右滑 `Alt+Tab`/`Alt+Shift+Tab` 切窗）。软键盘展开时，`DisplayScreen` 合并 `WindowInsets.ime` 与顶部辅助键栏高度为 `occludedBottomPx`：一方面经 `DisplayControl.setImeOcclusion` 通知支持独占区的客体合成器（如 Phosh），另一方面在客体未自留独占区时将 120 ms `Animatable` 平滑插值的光标矩形经 `DisplayInputClient.updateImeViewport` 交给 Rust 引擎，即使在 `1.0×` 缩放下也自动垂直抬升视口（无光标时回退最近 5 s 触控点，旋转/重置缩放时保持抬升，退出会话彻底复位）。
  - **输入与同步**：多点直触（默认，长按右键默认关闭，日常右键由快捷条触发）/ 触控板 / 触控指针模式切换、标准 Linux `evdev` 键鼠与 10 点触控零拷贝直发、`GameTextInput` 原生中文/Emoji 输入法、Android ↔ 客体双向剪贴板同步，以及防休眠抑制（`KEEP_SCREEN_ON`）。
  - **悬浮 HUD 分层**：包括可自由拖动、吸附贴边、无操作 2.5 s 自动半透明收折的悬浮球（`DisplayFloatingHandle`）；展开后的单行等宽悬浮快捷条（`DisplayQuickBar`：概览、Esc、键盘、单次右键、退出显示、更多）及底部控制面板（`DisplayControlHub` / `DisplayShortcutsSheet` / `DisplaySettingsSheet`）；软键盘上方的扩展按键条与粘滞修饰键（`DisplayExtraKeysBar`）；以及悬浮虚拟鼠标（`DisplayVirtualMousePod`）。
- **窗口与权限**：`DashboardViewport` 把系统栏、安全区和折叠铰链统一传给原生覆盖层与网页。运行期权限（通知、蓝牙及后续扩展硬件能力）统一经 `framework/foundation` 的 `RuntimePermissionRequest` SPI（`@AutoService` + `RuntimePermissionRegistry`）声明并按优先级排序；仪表盘可交互且处于前台稳定 3 秒后，由单一 `DashboardPermissionsDialog` 将所有尚未提示且未授权的能力汇总呈现在一个弹窗内（单项紧凑展示、多项支持按需勾选），通过 `RequestMultiplePermissions` 一次性拉起系统授权并在恢复前台后回调各子系统的 `onResult`，已提示 ID 集合统一持久化在 `AppPreferences`。
- **配置持久化**：全部界面与显示偏好经 Jetpack DataStore（`AppPreferences`、`DisplayPreferences`）持久化于 `<dataDir>/files/datastore/`。

---

## 并发冷启动 DAG（`StartupEngine`）与加载交接

`RosettaApplication` 通过 `framework/startup` 提供的 `StartupEngine` 按进程精确路由启动任务（`@Trigger(processes = ...)`）：仅主界面进程执行 `DashboardStartupTasks`，`:boss` 进程只执行 `BossStartupTasks`（打开 `boss.db`），`:employee*` 与测试进程零启动任务。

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
- **三级 WebView 桥接兼容（覆盖至 API 29 / Chromium 74+）**：`assets/bridge.js` 只向本机同源 `http://127.0.0.1:3552` 暴露 `window.rosettaBridge`：WebView ≥ 106 走 `WEB_MESSAGE_LISTENER` + `DOCUMENT_START_SCRIPT`；82–105 走 `WEB_MESSAGE_LISTENER` + `shouldInterceptRequest` `<head>` 注入；API 29 原装 Chromium 74–81 降级为主线程校验同源的 `@JavascriptInterface` + `evaluateJavascript` + `<head>` 注入。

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

角色原图归档在 `docs/design/`。Bazel（`//app:splash_portraits`）在构建期按 288 dp 画布将 `docs/design/mascot-splash-still.png` 逐级采样为 ldpi～xxxhdpi 六种密度的 `mascot_splash_still.png`；受早期设备硬件矢量绘制开销限制，API 29–30 直接显示静态肖像，API 31+ 播放原生 AVD。[App Lint 配置](../../app/lint.xml)仅对动画矢量底图豁免 `VectorPath` 与 `VectorRaster`。

官方参考：[AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen) · [迁移与启动主题](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)。
