# 应用界面、显示控制与启动管线

[文档目录](../README.md) · [总体架构](overview.md) · [模块职责](modules.md) · [看板娘设定](../assets/mascot.md) · [运行指南](../guide/running.md)

**`app/` 是建立在通用框架之上的原生 Android 客户端（Jetpack Compose + Hilt + DataStore）。** 它通过 `SplitComponentFactory` 零跳转适配可选 `split_graphics` 分包，集成独立 `:webui` 宿主原生管理界面（`app/webui/`）与全屏虚拟显示器（`DisplayScreen`），并经 `StartupEngine` 并发冷启动 DAG 缩短首屏时间。

---

## 界面结构与三层视图栈

`app/base/` 仅声明唯一入口 `MainShellActivity`（`FragmentActivity`、`MAIN/LAUNCHER`、`singleTop`、`Theme.Rosetta.Starting`、`android.app.lib_name = asl.graphics.client`）。AMS 创建前由 `SplitComponentFactory` 按 `priority` 查询 `ActivityOverride` SPI：

- **已安装 `split_graphics`（含单体包）**：`DisplayActivityOverride` 直接实例化 `DisplayShellActivity`（继承 `DisplayActivity`，经 `FeatureHiltBridge` 注入跨包依赖），零反射、零二次跳转并完整延续冷启 `SplashScreen`。
- **未安装 `split_graphics`**：回落 `base.apk` 的 `MainShellActivity`，仅托管 `MainFragment` 挂载仪表盘 WebView 与透明 Compose 覆盖层。
- **壳与 Fragment 职责边界**：两个壳 Activity 仅负责安装 `SplashScreen`、实现只读 `MainShellHost`（经 Hilt `ActivityModule` 直接暴露 `SplashScreen` 与可选 `DisplayShellExtension`）、把 AndroidX `ComponentActivity` 缺失的 `onTopResumedActivityChanged`/`onWindowFocusChanged` 转发至 `@ActivityScoped ActivityWindowDispatcher`（绑定为只读 `ActivityWindowEvents`），并调用 `MainFragment.install` 将 `MainFragment` 同步挂入固定 ID 容器 `@id/main_fragment_container`（避开 `GameActivity` 动态 `contentViewId` 的状态恢复问题）。`MainViewModel` 归属 `MainFragment`，`DashboardScreen`/`DashboardPrompts`/`DashboardSnapshot` 全部为 `@FragmentScoped`。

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

- **连接隔离**：`DisplayClient` 经进程级单例 `SupervisorClient` 引用计数租约连 `:supervisor` 并经 `DeathHandle` 感知 `graphics` 退出；`WebUiClient` 独立于 `:supervisor` 直接以 `BIND_AUTO_CREATE | BIND_IMPORTANT` 绑定 `:webui`，继承 `top-app` 且零侵入 `framework/process/`。
- **DevTools 扩展**：装有 `split_devtools` 时，`DevToolsFragmentContributor` 经 `BinderDiscovery` 发布 `DisplayExtension` 供宿主机远程开关显示页；未装 `split_graphics` 时抛出 `FeatureNotInstalledException`。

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

- **视觉与共享字体**：`RosettaTheme` 与 WebUI 保持 1:1 对应的 Light / Dark / OLED 色板与圆角阶梯。HarmonyOS Sans SC 与 JetBrains Mono 封装于 `libasl.erofs.fonts.so`（逻辑名 `fonts.erofs`）：Compose 经 `ErofsArchive` 零拷贝直读、WebView 经 `/__rosetta_fonts/` 本地拦截直读（`:webui` 按请求懒开区间，零空闲常驻 FD），容器经 `HostFontImage` SPI 共享，机制见[运行期资产](../subsystems/kernel/assets-and-rootfs.md#宿主工具资产与-ui-字体)。
- **常驻 WebView 与同源 gRPC**：`DashboardHost` 预热空白 `DashboardBrowser`（`LayoutAlgorithm.NORMAL`、`textZoom = 100`），拿到 `:webui` 随机回环端口（`127.0.0.1:0`）后绑定 `origin`、写入 `mintLocalSession()` 签发的 256-bit `rosetta_gate` Gate Cookie 与管理员会话 Cookie 并直开 `/containers`（不支持外部浏览器访问）；经 `framework/grpcjsb` 暴露 `DashboardService`/`DashboardHostService` 及可选 `DisplayBridgeService`。`:webui` 默认关闭后台轮询（`pollingEnabled = false`、`vulnerabilityThreatIntelEnabled = false`），Francis 走单机内存+SQLite 模式无 UDP 监听，保留 Trivy `docker.sock` 扫描与 `:webui` 常驻。
- **统一移动端设置架构（`/settings`）**：收敛全部配置入口为面向单机 App 的唯一 `/settings` 5 分组（「外观与偏好」「容器与运行时」「安全与自动化」「数据、监控与通知」「应用与诊断」），支持本机中英文关键词与后端配置联合检索；保留 `/agents/0` 承载本机环境详情与功能开关。
- **原生壳深度集成与折叠屏适配**：
  - **IME 与安全区**：`MainFragment` 在非原生显示态对 `webContainer` 施加底部 `WindowInsets.ime` 避让；`DashboardViewport` 同步 `systemBars ∪ displayCutout`、`--rosetta-font-scale` 与 `ime_open`，键盘打开时将 `--rosetta-inset-bottom` 置 `0px`、隐藏底栏并冻结 `IsMobile` 矮屏判定以防平板/折叠屏布局翻转。
  - **`:webui` 自愈与原语桥接**：`DashboardHostService` 提供 `RefreshLocalSession`（401 单飞重签会话 Cookie）、`ReadClipboard`/`WriteClipboard`、`OpenExternalUrl`（校验 `http`/`https` 后唤起系统 `ACTION_VIEW`）与 `SaveDownload`（SAF 依扩展名推断 MIME 且流式下载不设固定读超时）；`:webui` 进程退出时由 `DashboardBackendRecovery` 在前台拉起恢复覆层重建新端口会话并保留当前相对路由；系统返回键经单次 `Escape` 逐层关闭最顶层浮层或分栏详情。
  - **折叠屏 `book` / `tabletop`**：`DashboardViewport` 经 Jetpack WindowManager 广播 `posture` 与 `--rosetta-hinge-*`；`book` 态自动折叠侧边栏、启用对齐铰链的 `ExpandedSplitPanel`（轻点列表行展开右侧详情、勾选框专注批量操作）并将居中弹窗偏移至单屏安全区；`tabletop` 态按水平铰链上下切分终端、Compose 编辑器与日志控制区；内外屏 `densityDpi` 变化优先探测 `window.devicePixelRatio`，仅在 WebView `dipScale` 卡死时回退重建。

### 显示进出转场与交互

`DisplayTransitionHost` 以单一状态机（`Idle` / `Entering` / `Exiting`）消除切换黑闪：

| 阶段 | 防闪烁与交互契约 |
|---|---|
| **进入显示页** | `PixelCopy` 冻结仪表盘并等 2 帧 VSync 锁存 → 沉浸式启用显示表面 → 等 `firstFramePresented`（超 300 ms 显状态胶囊）→ 260 ms 穿透淡出 |
| **退出显示页** | 硬件层预热 `dashboardContainer` → 等 `postVisualStateCallback` 与 1 帧 VSync → 220 ms 缩放淡入 → 再等 2 帧 VSync 后关闭显示表面（容器继续运行） |
| **返回与输入法** | `BackHandler` 优先关抽屉/软键盘并按偏好发送 `Esc`/`Alt+←`/`Super` 防误退；`libasl.graphics.client.so` 在 `ALooper` 线程处理多点触控、缩放平移、`GameTextInput` 中文/Emoji 与双向剪贴板；软键盘展开时合并 `WindowInsets.ime` 与辅助键栏高度，通知客体独占区并平滑抬升视口 |

全面屏挖孔、手势区与旋转策略见[输入与外接投屏 — 全面屏适配](../subsystems/graphics/input-and-external.md#3-全面屏挖孔系统手势与旋转)。

### 外接屏投屏引导与 OLED 伴侣界面（`app/graphics`）

插入 USB-C DP / HDMI 外接显示器时，`app/graphics` 与 `DisplayExternalController` 协同 `runtime/graphics/kotlin/client` 提供单输出投屏与手机伴侣交互（底层 KMS/输入机制见[显示与图形总体架构](../subsystems/graphics/architecture.md)）：

| 界面组件 | 触发时机与交互职责 |
|---|---|
| `DisplayExternalBanner` | 检测到外接屏且存在活跃图形容器时，在 Dashboard 与显示页顶部安全区展示引导条（默认不自动抢屏），支持一键投屏、直达外接屏设置与关闭 |
| `DisplayTouchpadCompanionOverlay` / `DisplayTabletOverlay` | 外接投屏期间手机端自动切换为纯黑 `#000000` OLED 触控板或压感数位板伴侣画布（互斥隐藏悬浮球、虚拟鼠标与缩放胶囊）；数位板在绘制期 `Canvas` 读取 `stylusIndicator` 避免 120–240 Hz 重组 |
| `DisplayCompanionExpressKeysBar` | 竖屏停靠顶部横栏，宽横屏（`≥ 640 dp`）切换为 `56 dp` 可左右镜像侧边栏（`systemGestureExclusion ≤ 200 dp`），提供 `MMB` 笔拖、鼠标锁定、OLED 调暗、键盘、设置与退出投屏快捷项 |
| `OledDimWakeBox` | 仅在开启 OLED 调暗时包裹边缘控制条，压低亮度与透明度并拦截边缘误触唤醒，中央触控/绘图画布始终零拦截直通底层 `SurfaceView` |
| `DisplayExternalSettingsSection` | 集成于显示设置面板，统一管理自动投屏开关、桌面协作模式（`AUTO` / `FORCE_PRESENTATION` / `NATIVE_DESKTOP`）、6 档外接分辨率预设与伴侣模式（触控板 / 数位板比例与左手翻转） |

### 统一运行期权限与配置

运行期权限经 `RuntimePermission` SPI 按 `(order, id)` 聚合，仪表盘首次稳定停留 3 秒且有新增未确认项时弹出只读状态总览（点击直唤系统弹窗，可随时从「设置 → 应用与模块」重开）：

| 顺序 | 权限 ID | 声明模块 | 用途 |
|---:|---|---|---|
| 100 | `notifications` | `framework/process/runtime` | Android 13+ 后台运行状态通知 |
| 200 | `bluetooth` | `runtime/bluetooth/kotlin` | 蓝牙扫描/连接/广播（12+ `neverForLocation`） |
| 300 | `microphone` | `runtime/audio/kotlin` | `asl_input` 麦克风采集与 `microphone` FGS 租约 |
| 400 | `camera` | `runtime/camera/kotlin` | `/dev/video0..N` 摄像头采集与 `camera` FGS 租约 |

偏好经 Jetpack DataStore 持久化于 `<dataDir>/files/datastore/`。

---

## 并发冷启动 DAG（`StartupEngine`）与恢复

`RosettaApplication` 按进程路由启动任务：主进程并行预热 DataStore、空白 WebView、`:webui` 绑定与 `:supervisor`/`engine` 连接；`:supervisor` 打开 `supervisor.db`；`:webui`、`:employee*` 与测试进程零启动任务。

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

- **免密本地会话**：`webui_ready` 经同 UID Binder 调用 `mintLocalSession()`（内存直签 `rosetta_gate` 与管理员会话 Cookie，零 Argon2id），写入 `CookieManager` 并立即 `flush()`；`:webui` 仅对持有 Gate Cookie 的 App 内 WebView 放行。Release 包内置 Baseline 与 Startup Profile。
- **本地资产拦截与三级 WebView gRPC 桥接**：`DashboardBrowser` 拦截服务 `/__rosetta_fonts/*` 与 `assets/webui/*`（仅 `/api/*` 与 WebSocket 放行至 `127.0.0.1:<port>`）；`app/webui/ts/src/lib/rosetta/shell.ts` 在内置 WebView 提供同源壳交互（非桥接上下文由 `isGrpcJsbAvailable()` 门控空转）。按 WebView Chromium 版本自动选择传输：

| WebView Chromium 版本 | 传输通道 | 载荷编码 | 脚本注入 |
|---|---|---|---|
| **≥ 116** | `WEB_MESSAGE_LISTENER` | 原生 `ArrayBuffer` 零 Base64 二进制帧 | `DOCUMENT_START_SCRIPT` |
| **82 – 115** | `WEB_MESSAGE_LISTENER` | Base64 文本帧 | 106+ `DOCUMENT_START_SCRIPT`；82–105 内置 `<head>` 注入 |
| **74 – 81（API 29 原装）** | 主线程校验同源 `@JavascriptInterface` + `evaluateJavascript` | Base64 文本帧 | 内置 `WebViewHtmlScriptInjector` `<head>` 注入 |

- **启动骨架与超时**：0–900 ms 就绪直接 260 ms 穿透淡出；超 900 ms 收拢至底部状态胶囊并展示 Compose `DashboardSkeleton`；失败或前台累计 45 秒未就绪（后台暂停计时）展开错误卡。
- **WebView 渲染进程恢复**：离前台时 `PixelCopy` 截图；若系统回收渲染进程（`onRenderProcessGone(didCrash = false)`），用 `haze-blur-android`（8 dp 模糊）铺底并重建 WebView，300 ms 内绘出则 120 ms 无缝淡出。

---

## 启动页素材管线

看板娘官方视觉设定与构建/非构建资产边界单一维护于[看板娘与视觉设定](../assets/mascot.md)。构建期 `//app/base:splash_portraits` 将 `app/artwork/mascot-splash-still.png` 采样为 API 29–30 六档密度 PNG，API 31+ 播放原生 `AnimatedVectorDrawable`（1000 ms）；[App Lint 配置](../../app/base/lint.xml)对动画矢量豁免 `VectorPath`/`VectorRaster`，并对 Split `dist:title` 资源豁免 `UnusedResources`。

官方参考：[AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen) · [启动主题迁移](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)。
