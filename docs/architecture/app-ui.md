# 应用界面、显示控制与启动管线

[文档目录](../README.md) · [总体架构](overview.md) · [模块职责](modules.md) · [构建指南](../development/building.md) · [运行指南](../guide/running.md)

**`app/` 是建立在通用框架之上的原生 Android 客户端，基于 Jetpack Compose + Hilt + DataStore，集成内嵌 Arcane 管理界面（`rosetta/ui` OCI 镜像）、全屏 Wayland 容器显示界面（`DisplayScreen`）以及基于 `StartupEngine` 的并发冷启动 DAG 与 Baseline/Startup Profile 预热体系。**

---

## 界面结构与设计一致性

`MainActivity` 是唯一的应用 Activity，负责安装启动画面、设置窗口和分发系统输入。它通过 `collectAsStateWithLifecycle` 观察 `MainViewModel` 的页面状态。显示目标的容器 ID、名称和主题存进 `SavedStateHandle`，重建界面时按目标重新连接。窗口、Surface、Binder 连接和 WebView 各自由对应的界面或进程组件持有。

```mermaid
flowchart LR
    VM["MainViewModel<br/>显示目标"] -->|无目标| D["DashboardScreen"]
    D -->|openDisplay| VM
    VM -->|有目标且启动完成| S["DisplayScreen"]
    S -->|退出显示| VM
    D --> H["DashboardHost<br/>进程级 WebView"]
    S --> C["DisplayController<br/>输入、剪贴板和显示会话"]
```

| Kotlin 包 | 职责 |
|---|---|
| `app`、`app.di` | 进程与 Activity 入口、页面状态、依赖注入 |
| `app.arcane` | 容器引导、登录凭据和 Docker API 通信 |
| `app.dashboard`、`app.dashboard.launch` | 仪表盘、网页桥、启动任务、启动与恢复覆盖层 |
| `app.display`、`app.display.controls` | 显示会话、输入、远控面板和浮动控件 |
| `app.preferences`、`app.ui.theme` | DataStore 偏好与共享 Compose 主题 |

切换到显示页时，仪表盘解除 WebView 与视图树的关联，浏览历史保留在进程内。退出显示页会解除 Surface 和服务绑定、停止剪贴板同步、释放按键、取消页面协程，恢复屏幕方向和系统栏。返回键优先关闭面板、键盘，再按连接状态退出显示，回到仪表盘后交给网页历史处理。

- **原生与 WebUI 统一视觉**：`RosettaTheme`（Compose）与 `3rdparty/arcane` 前端保持 1:1 对应的暖色 Light / Dark / OLED 表面色、同心圆角阶梯（`6/8/10/12/16/20/26/32 px`）与三键导航栏底部浮动净距（`max(24 dp, insets.bottom + 10 dp)`）。
- **主界面（`DashboardScreen`）**：托管 `DashboardBrowser`（进程级系统 WebView，经 Compose `AndroidView(FrameLayout)` 轻量附着），自动登录本地 `rosetta-ui`（`http://127.0.0.1:3552`）并经 `assets/bridge.js` 向本机同源提供 `window.rosettaBridge`（管理 `daemon.json`、镜像源探活、容器显示/音频开关与实时窗口计数，并支持切换到 `DisplayScreen`）。
- **全屏显示界面（`DisplayScreen`）**：通过 `IDisplay` 绑定目标容器的 `DisplayRole`，以 `SurfaceView` 将宿主 `ANativeWindow` 交给 `ASurfaceControl`（Tier 1）呈现，提供：
  - 1.0×–4.0× 视口缩放与双指平移（直接下发 `VsyncPresenter.set_viewport` 零拷贝硬件裁剪/缩放）；
  - 触控板模式 / 直触模式切换、软键盘与双向 `zwp_text_input_v3` IME（支持中文/Emoji 预编辑与光标定位）、硬件外设鼠标捕获（`requestPointerCapture` → `zwp_relative_pointer_v1`）、Android ↔ Wayland 系统剪贴板双向同步，以及由 `zwp_idle_inhibit_v1` 驱动的防休眠（`KEEP_SCREEN_ON`）。
- **窗口与权限**：`DashboardViewport` 把系统栏、安全区和折叠铰链统一传给原生覆盖层与网页。通知权限提示只在仪表盘可交互且处于前台时计时，由 Compose 的 Activity Result 接口请求。
- **配置持久化**：全部界面与显示偏好经 Jetpack DataStore（`AppPreferences`、`DisplayPreferences`）持久化于 `<dataDir>/files/datastore/`。

---

## 并发冷启动 DAG（`StartupEngine`）与加载交接

`RosettaApplication` 通过 `framework/startup` 提供的 `StartupEngine` 按进程精确路由启动任务（`@Trigger(processes = ...)`）：仅主界面进程执行 `DashboardStartupTasks`，`:supervisor` 进程只执行 `SupervisorStartupTasks`（并行打开 `supervisor.db` 与清理 `<cacheDir>/asset-fd/`），`:worker*` 与测试进程零启动任务。

```mermaid
flowchart TB
    A["RosettaApplication<br/>StartupEngine 按进程路由"] --> B["MainActivity 启动页<br/>角色动画 → 静帧 → 状态胶囊与骨架"]
    A --> C["IO 并行任务链<br/>preferences / arcane_config / supervisor_engine<br/>→ arcane_container → arcane_sign_in"]
    A --> W["Main 预热节点<br/>dashboard_browser（WebView + CookieManager）"]
    W --> C
    C --> D["dashboard_load<br/>复用已预热 WebView 打开 /containers"]
    W --> D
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

- 仪表盘离开前台时由 `DashboardSnapshot`（`onTopResumedActivityChanged(false)` / `onPause`）经 `PixelCopy.request` 截取页面并在后台用 OpenGL ES 3.0（`BitmapBlur`）高斯模糊；
- 回到前台先铺模糊截图，同时新建 WebView 并 `restoreState`；300 ms 内完成 `postVisualStateCallback` 则 120 ms 无缝淡出，超过 300 ms 显示“正在恢复页面”状态胶囊，失败才退回错误卡。

---

## 启动页素材与 Bazel 构建管线

静态肖像取自 AVD 在 570 ms 的画面（手臂回弹结束、左眼闭合、右眼金色钥匙瞳高光）。角色原图归档在 `docs/design/`（经 Git LFS 托管，规则见 [`.gitattributes`](../../.gitattributes)），供 Bazel 规则直接引用：

| 仓库资源 | 用途 | 大小（未编译） |
|---|---|---|
| `docs/design/mascot-splash-still.png` | 2048 × 2048 像素透明静帧，由 `//app:splash_portraits` 采样 | 约 1.25 MiB |
| `docs/design/mascot-{character-sheet,avatar,portrait}.png` | 三视图设定表、头像与肖像归档 | — |
| `app/src/main/res/drawable-v31/mascot_splash_vector.xml` | API 31+ 动画矢量（6,008 条绘制路径，1,311 种平涂色） | 约 1.21 MiB |
| `app/src/main/res/{drawable-anydpi-v31,animator-v31,interpolator-v31}/` | 动画入口、109 目标、106 份 animator 与回弹曲线 | 合计约 96.5 KiB |
| `app/src/main/res/color/mascot_splash_gradient_*.xml` | 164 份动画渐变定义 | 合计约 62.2 KiB |

Bazel（`//app:splash_portraits`，定义于 `app/BUILD.bazel`）在构建期按完整 288 dp 画布以预乘透明度逐级缩小 `docs/design/mascot-splash-still.png`，生成 ldpi 至 xxxhdpi 六种标准密度的 `mascot_splash_still.png`（API 29–30 系统启动图标与全版本同位接续静帧共用）。[App Lint 配置](../../app/lint.xml)仅对动画矢量底图豁免 `VectorPath` 与 `VectorRaster` 提示。

### 原生 AVD 绘制实测参考

- **HONOR YAL-AL10（Android 10，debug，基点 `5dacf7c`）**：864 × 864 硬件表面 240 帧采样单帧 p50 69.9 ms、p95 73.0 ms；新进程加载就绪中位数 309 ms；产品构建在 API 29–30 显示静态肖像。
- **Pixel 9a 模拟器（Android 15 / API 35）**：冷启动窗口 Perfetto 实测首秒有效呈现中位数 32 帧（范围 27–33 帧）。

官方参考：[AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen) · [迁移与启动主题](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)。
