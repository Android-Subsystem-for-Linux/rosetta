# 应用界面、显示控制与启动管线

[文档目录](../README.md) · [总体架构](overview.md) · [模块职责](modules.md) · [看板娘设定](../assets/mascot.md) · [运行指南](../guide/running.md)

**`app/` 是构建在通用框架之上的原生 Android 客户端（采用 Jetpack Compose + Hilt + DataStore）。** 它通过 `SplitComponentFactory` 自动适配可选的 `split_graphics` 分包（无需二次跳转 Activity），整合了独立的 `:webui` 本地管理界面（`app/webui/`）与全屏虚拟显示器（`DisplayScreen`），并通过 `StartupEngine` 并发冷启动 DAG 缩短首屏等待时间。

---

## 界面结构与三层视图栈

`app/base/` 只声明了唯一的启动入口 `MainShellActivity`（继承 `FragmentActivity`，配置 `MAIN/LAUNCHER`、`singleTop`、`Theme.Rosetta.Starting` 和 `android.app.lib_name = asl.graphics.client`）。在 Android 系统（AMS）实例化该 Activity 之前，`SplitComponentFactory` 会按 `priority` 查询 `ActivityOverride` SPI：

- **已安装 `split_graphics`（包括单体包）**：`DisplayActivityOverride` 直接实例化 `DisplayShellActivity`（它继承 `DisplayActivity`，并通过 `FeatureHiltBridge` 注入跨分包依赖），不依赖反射、没有二次跳转，还能完整延续冷启动 `SplashScreen`。
- **未安装 `split_graphics`**：退回到 `base.apk` 自带的 `MainShellActivity`，只加载 `MainFragment`，用来显示仪表盘 WebView 和透明 Compose 覆盖层。
- **壳 Activity 与 Fragment 的职责划分**：两个壳 Activity 本身都很薄，只做四件事：
  1. 安装 `SplashScreen`；
  2. 实现只读的 `MainShellHost`（由 Hilt `ActivityModule` 直接暴露 `SplashScreen` 与可选的 `DisplayShellExtension`）；
  3. 把 AndroidX `ComponentActivity` 没自带的 `onTopResumedActivityChanged` 和 `onWindowFocusChanged` 回调转发给 `@ActivityScoped ActivityWindowDispatcher`（绑定为只读 `ActivityWindowEvents`）；
  4. 调用 `MainFragment.install`，将 `MainFragment` 同步挂进固定 ID 容器 `@id/main_fragment_container`（避开 `GameActivity` 动态 `contentViewId` 带来的状态恢复问题）。
  
  页面业务全部收口到 Fragment：`MainViewModel` 归属 `MainFragment`，`DashboardScreen`、`DashboardPrompts` 和 `DashboardSnapshot` 均为 `@FragmentScoped`。

```mermaid
flowchart LR
    MF["AndroidManifest · SplitComponentFactory"] --> SPI{"ActivityOverride SPI"}
    SPI -->|"已装 split_graphics"| DISP["DisplayShellActivity · app/graphics"]
    SPI -->|"仅 base"| BASE["MainShellActivity · app/base"]
    DISP & BASE -->|"MainShellHost + ActivityWindowEvents"| FRAG["MainFragment + MainViewModel + WindowSystemBars"]
    FRAG --> D["DashboardScreen → 常驻 WebView（DashboardHost）"]
    DISP --> EXT["DisplayShellExtensionImpl · 转场与悬浮 HUD"]
    EXT --> C["runtime/graphics/{kotlin,rust}/client · ASurfaceControl 与输入引擎"]
```

### 常驻三层视图栈与连接租约

| 层次 | 视图载体 | 职责 |
|---|---|---|
| 底层（仅 `split_graphics`） | `DisplayActivity` 显示表面 | 承载零拷贝 `ASurfaceControl` 表面，由 `libasl.graphics.client.so` 的 `ALooper` 线程直发输入 |
| 中层 | `dashboardContainer` | 永久挂载进程级 `DashboardHost` WebView；切入显示页仅置 `View.INVISIBLE`，返回不重载 |
| 顶层 | 透明 `ComposeView` | 托管启动/恢复覆盖层，以及可选 `DisplayShellExtension` 悬浮 HUD 与转场遮罩 |

- **连接隔离**：`DisplayClient` 通过进程级单例 `SupervisorClient`（带引用计数租约）连接 `:supervisor`，并用 `DeathHandle` 监听 `graphics` 进程退出；`WebUiClient` 则独立于 `:supervisor`，直接以 `BIND_AUTO_CREATE | BIND_IMPORTANT` 绑定 `:webui`，既能继承 `top-app` 优先级，又完全不侵入 `framework/process/`。
- **DevTools 扩展**：安装 `split_devtools` 后，`DevToolsFragmentContributor` 会通过 `BinderDiscovery` 发布 `DisplayExtension` 端点，让电脑端可以远程开关显示页；如果设备未安装 `split_graphics`，调用该入口会直接抛出 `FeatureNotInstalledException`。

### 应用侧模块分工

| 模块 | 分包归属 | 职责 |
|---|---|---|
| `app`、`app.di`、`app.base`、`app.preferences`、`app.ui` | `base` | `MainShellActivity`、`MainFragment`、`MainShellHost`、`ActivityWindowEvents`、`MainViewModel`、`DashboardScreen`、常驻 WebView、`GrpcJsbServer`、`AppPreferences` 与 `RosettaTheme` |
| `app/webui/{go,kotlin,ts}` | `base` | 独立 `:webui` `LifecycleService`、`libasl.webui.so` 与打包至 `assets/webui/` 的 SvelteKit 前端（含 `shell.ts`） |
| `app/devtools` | `split_devtools` | `DevToolsFragmentContributor`，将 `MainFragment` 发布为 `DisplayExtension` 跨进程端点 |
| `app/graphics` | `split_graphics` | `DisplayActivityOverride`、`DisplayShellActivity`、`DisplayShellExtensionImpl`、`DisplayGrpcServiceContributor`、`DisplayPreferences`、转场状态机与悬浮 HUD |
| `runtime/graphics/{kotlin,rust}/client` | `split_graphics` | 前台显示客户端：`DisplayActivity`、`DisplayClient` 与原生输入/IME 引擎 `libasl.graphics.client.so` |

---

## 仪表盘、全屏显示与统一权限

### 仪表盘、共享字体与同源 gRPC

- **视觉主题与共享字体**：`RosettaTheme` 与 WebUI 保持 1:1 对应的 Light / Dark / OLED 色板与圆角规范。HarmonyOS Sans SC 和 JetBrains Mono 字体打包在 `libasl.erofs.fonts.so`（逻辑名 `fonts.erofs`）中，三处共用同一份零拷贝资产：Compose 通过 `ErofsArchive` 直接读取，WebView 通过本地拦截 `/__rosetta_fonts/` 读取（`:webui` 按请求临时打开所需区间，空闲时不占常驻文件句柄 FD），容器则通过 `HostFontImage` SPI 共享。详见[运行期资产](../subsystems/kernel/assets-and-rootfs.md#宿主工具资产与-ui-字体)。
- **常驻 WebView 与同源 gRPC**：`DashboardHost` 会在启动时预热空白的 `DashboardBrowser`（配置 `LayoutAlgorithm.NORMAL`、`textZoom = 100`）。拿到 `:webui` 的本地随机回环端口（`127.0.0.1:0`）后，绑定 `origin`，写入 `mintLocalSession()` 签发的 256-bit `rosetta_gate` Gate Cookie 和管理员会话 Cookie，并直接打开 `/containers`（不支持外部浏览器访问）。WebView 内通过 `framework/grpcjsb` 暴露 `DashboardService`、`DashboardHostService` 及可选的 `DisplayBridgeService`。此外，`:webui` 默认关闭后台轮询（`pollingEnabled = false`、`vulnerabilityThreatIntelEnabled = false`），Francis 走单机内存 + SQLite 模式且不监听 UDP，同时保留 Trivy `docker.sock` 扫描与 `:webui` 常驻能力。
- **统一的移动端设置页（`/settings`）**：把所有配置收口为面向单机 App 的 5 个分组——「外观与偏好」「容器与运行时」「安全与自动化」「数据、监控与通知」「应用与诊断」，支持本机中英文关键词与后端配置项联合搜索；`/agents/0` 仍保留，用于展示本机环境详情与功能开关。
- **原生壳深度集成与折叠屏适配**：
  - **输入法（IME）与安全区**：处于仪表盘界面（未打开全屏显示器）时，`MainFragment` 消费 `WindowInsets.ime`（防止子 `WebView` 二次缩放）并在键盘动画结束时一次性更新 `webContainer` 底部 padding；`DashboardViewport` 按非动画端点 `imeAnimationSource`/`imeAnimationTarget` 同步 `systemBars ∪ displayCutout`、`--rosetta-font-scale` 与 `ime_open` 状态（避免 60fps 推送风暴）。软键盘弹起时，把 `--rosetta-inset-bottom` 置为 `0px`、隐藏底栏（保持 `--mobile-floating-nav-offset` 稳定），并冻结 `IsMobile` 的矮屏判断，避免平板或折叠屏在键盘弹起时布局乱跳。
  - **`:webui` 自愈与原生能力桥接**：`DashboardHostService` 提供四组原生桥接能力：`RefreshLocalSession` 遇到 401 时合并并发请求并重签会话 Cookie，避免重复刷新；`ReadClipboard` / `WriteClipboard` 负责读写剪贴板；`OpenExternalUrl` 校验 `http`/`https` 协议后唤起系统 `ACTION_VIEW`；`SaveDownload` 通过系统文件选择器（SAF）按扩展名推断 MIME 类型，流式下载且不设固定读超时。如果 `:webui` 进程意外退出，`DashboardBackendRecovery` 会在前台弹出恢复覆盖层，重建新端口会话并保留当前页面路径；按系统返回键时会先发送单次 `Escape`，逐层关闭最顶层的浮层或分栏详情。
  - **折叠屏 `book` / `tabletop` 适配**：`DashboardViewport` 通过 Jetpack WindowManager 广播当前姿态（`posture`）与铰链位置（`--rosetta-hinge-*`）。处于 `book`（书本折叠）姿态时，自动折叠侧边栏、启用对齐铰链的 `ExpandedSplitPanel`（点列表行展开右侧详情，勾选框专注批量操作），并把居中弹窗偏移到单侧屏幕安全区；处于 `tabletop`（桌面半折）姿态时，按水平铰链上下切分终端、Compose 编辑器与日志控制区。内外屏切换导致 `densityDpi` 变化时，先检测 `window.devicePixelRatio`，只有发现 WebView `dipScale` 卡死时才退回重建 WebView。

### 显示进出转场与交互

`DisplayTransitionHost` 用单一状态机（`Idle` / `Entering` / `Exiting`）消除切换黑闪：

| 阶段 | 防闪烁与交互契约 |
|---|---|
| **进入显示页** | `PixelCopy` 冻结仪表盘并等 2 帧 VSync 锁存 → 沉浸式启用显示表面 → 等 `firstFramePresented`（超 300 ms 显状态胶囊）→ 260 ms 穿透淡出 |
| **退出显示页** | 硬件层预热 `dashboardContainer` → 等 `postVisualStateCallback` 与 1 帧 VSync → 220 ms 缩放淡入 → 再等 2 帧 VSync 后关闭显示表面（容器继续运行） |
| **返回与输入法** | `BackHandler` 优先关闭抽屉或软键盘，并按偏好发送 `Esc`/`Alt+←`/`Super` 防止误退；`libasl.graphics.client.so` 在 `ALooper` 线程处理多点触控、缩放平移、`GameTextInput` 中文/Emoji 输入和双向剪贴板；软键盘展开时合并 `WindowInsets.ime` 与辅助键栏高度，通知容器更新独占显示区并平滑抬升视口 |

全面屏挖孔、手势区与旋转策略见[输入与外接投屏 — 全面屏适配](../subsystems/graphics/input-and-external.md#3-全面屏挖孔系统手势与旋转)。

### 外接屏投屏引导与 OLED 伴侣界面（`app/graphics`）

插入 USB-C DP / HDMI 外接显示器时，`app/graphics` 与 `DisplayExternalController` 协同 `runtime/graphics/kotlin/client` 提供单输出投屏与手机伴侣交互（底层 KMS/输入机制见[显示与图形总体架构](../subsystems/graphics/architecture.md)）：

| 界面组件 | 触发时机与交互职责 |
|---|---|
| `DisplayExternalBanner` | 检测到外接屏且存在活跃图形容器时，在 Dashboard 与显示页顶部安全区展示引导条（默认不自动抢屏），支持一键投屏、直达外接屏设置与关闭 |
| `DisplayTouchpadCompanionOverlay` / `DisplayTabletOverlay` | 外接投屏期间，手机端自动切为纯黑 `#000000` OLED 触控板或压感数位板伴侣画布，同时隐藏悬浮球、虚拟鼠标和缩放胶囊以免冲突；数位板在绘制阶段的 `Canvas` 直接读取 `stylusIndicator`，避免 120–240 Hz 高频触控引发 Compose 重组 |
| `DisplayCompanionExpressKeysBar` | 竖屏时停靠顶部横栏，宽横屏（`≥ 640 dp`）切换为 `56 dp` 可左右镜像的侧边栏（`systemGestureExclusion ≤ 200 dp`），提供 `MMB` 笔拖、鼠标锁定、OLED 调暗、键盘、设置与退出投屏快捷项 |
| `OledDimWakeBox` | 仅在开启 OLED 调暗时包裹边缘控制条，压低亮度与透明度并拦截边缘误触唤醒；中央触控/绘图画布始终不拦截，事件直接传给底层 `SurfaceView` |
| `DisplayExternalSettingsSection` | 集成在显示设置面板中，统一管理自动投屏开关、桌面协作模式（`AUTO` / `FORCE_PRESENTATION` / `NATIVE_DESKTOP`）、6 档外接分辨率预设与伴侣模式（触控板 / 数位板比例与左手翻转） |

### 统一运行期权限与配置

运行期权限通过 `RuntimePermission` SPI 按 `(order, id)` 排序汇总。用户在仪表盘首次稳定停留满 3 秒且有新增未确认权限时，会弹出只读状态总览（点击直接唤起系统授权弹窗，之后也可随时在「设置 → 应用与模块」重新打开）：

| 顺序 | 权限 ID | 声明模块 | 用途 |
|---:|---|---|---|
| 100 | `notifications` | `framework/process/runtime` | Android 13+ 后台运行状态通知 |
| 200 | `bluetooth` | `runtime/bluetooth/kotlin` | 蓝牙扫描/连接/广播（12+ `neverForLocation`） |
| 300 | `microphone` | `runtime/audio/kotlin` | `asl_input` 麦克风采集与 `microphone` FGS 租约 |
| 400 | `camera` | `runtime/camera/kotlin` | `/dev/video0..N` 摄像头采集与 `camera` FGS 租约 |

应用偏好通过 Jetpack DataStore 保存在 `<dataDir>/files/datastore/`。

---

## 并发冷启动 DAG（`StartupEngine`）与恢复

`RosettaApplication` 按当前进程分配启动任务：主进程并行预热 DataStore、空白 WebView、`:webui` 绑定以及 `:supervisor`/`engine` 连接；`:supervisor` 只打开 `supervisor.db`；`:webui`、`:employee*` 与测试进程不跑任何启动任务。

```mermaid
flowchart TB
    A["RosettaApplication · StartupEngine 按进程路由"] --> B["MainShellActivity / MainFragment 启动页 · 动画与状态胶囊"]
    A --> P["preferences · 隔离预热"]
    A --> W["dashboard_browser · t=0 预热空白 WebView"]
    A --> WC["webui_connect · t=0 绑定 :webui"]
    A --> ENG["supervisor_engine · t=0 连接 :supervisor 与 engine"]
    WC & ENG --> WR["webui_ready · ensureStarted + mintLocalSession"]
    WR & W --> D["dashboard_load · 打开 /containers 并等待首帧回调"]
    B & D --> G["启动遮罩原位淡出 · reportFullyDrawn"]
```

- **免密本地会话**：`webui_ready` 通过同 UID Binder 调用 `mintLocalSession()`，在内存中直接签发 `rosetta_gate` 与管理员会话 Cookie（跳过 Argon2id 哈希），写入 `CookieManager` 后立即 `flush()`。`:webui` 只对持有该 Gate Cookie 的 App 内 WebView 放行。Release 包内置 Baseline 与 Startup Profile 以加速冷启动。
- **本地资产拦截与三级 WebView gRPC 桥接**：`DashboardBrowser` 在本地拦截并提供 `/__rosetta_fonts/*` 与 `assets/webui/*` 资源，只放行 `/api/*` 和 WebSocket 到 `127.0.0.1:<port>`。`app/webui/ts/src/lib/rosetta/shell.ts` 在内置 WebView 中提供同源壳交互（在无桥接的普通环境中由 `isGrpcJsbAvailable()` 拦截并静默空转）。按设备上 WebView 的 Chromium 版本自动选择传输通道：

| WebView Chromium 版本 | 传输通道 | 载荷编码 | 脚本注入 |
|---|---|---|---|
| **≥ 116** | `WEB_MESSAGE_LISTENER` | 原生 `ArrayBuffer` 零 Base64 二进制帧 | `DOCUMENT_START_SCRIPT` |
| **82 – 115** | `WEB_MESSAGE_LISTENER` | Base64 文本帧 | 106+ `DOCUMENT_START_SCRIPT`；82–105 内置 `<head>` 注入 |
| **74 – 81（API 29 原装）** | 主线程校验同源 `@JavascriptInterface` + `evaluateJavascript` | Base64 文本帧 | 内置 `WebViewHtmlScriptInjector` `<head>` 注入 |

- **启动骨架与超时处理**：0–900 ms 内就绪则直接以 260 ms 穿透淡出；超过 900 ms 收拢到底部状态胶囊，并显示 Compose `DashboardSkeleton` 骨架屏；若启动失败，或在前台累计 45 秒仍未就绪（切到后台会暂停计时），则展开错误卡。
- **WebView 渲染进程恢复**：离开前台时先用 `PixelCopy` 截取当前画面；如果系统在后台回收了 WebView 渲染进程（`onRenderProcessGone(didCrash = false)`），回来时会先用 `haze-blur-android`（8 dp 模糊）铺底遮罩并重建 WebView，300 ms 内完成首帧绘制就以 120 ms 无缝淡出。

---

## 启动页素材管线

看板娘的官方设定与构建素材归属见[看板娘与视觉设定](../assets/mascot.md)。API 31+ 由系统 SplashScreen 在 288 dp 的画布上播放 1000 ms 的原生 [AnimatedVectorDrawable](../../app/base/src/main/res/drawable-anydpi-v31/mascot_splash.xml)。[人物矢量](../../app/base/src/main/res/drawable-v31/mascot_splash_vector.xml)按部位分组，保留歪头、眨眼和抬手的运动轨迹。制作时在多个姿态下剔除被遮挡的细节、拟合可见轮廓和渐变，只合并同组内绘制顺序允许的近色路径。

更新矢量或动作时，按 1000 ms 的末帧同步导出 2048 × 2048 的透明头像 `app/artwork/mascot-splash-still.png`，保持构图、圆形边缘和留白一致。`//app/base:splash_portraits` 生成六档密度 PNG，供 API 29–30 静态开屏、启动覆盖层和状态胶囊使用。API 31+ 由 `SystemSplashHandoff` 在动画结束后将系统图标原位淡出，100 ms 内交接给同一张头像。

[App Lint 配置](../../app/base/lint.xml)对动画矢量豁免 `VectorPath` 和 `VectorRaster`，对 Split 的 `dist:title` 资源豁免 `UnusedResources`。

官方参考：[AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen) · [启动主题迁移](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)。
