# App 启动页

[文档目录](../README.md) · [构建](../development/building.md) · [安装](../guide/running.md#1-构建与安装)

打开 App 时，Android 显示角色图案，`RosettaApplication` 通过内部并发启动框架 `StartupEngine` 在主界面进程按编译期声明的 `DashboardStartupTasks` DAG 并行预热本机 Arcane 服务与进程级系统 WebView（`DashboardBrowser`，基于 `androidx.webkit` 按运行时能力自适应至 API 26）；`MainActivity` 仅通过 Compose `AndroidView` 轻量附着容器。准备超过 900 ms，角色收进底部的状态胶囊，下面露出容器页的骨架。容器页挂载首批列表或空状态、绑定交互后通知 Android，等 `WebView.postVisualStateCallback` 确认已绘制后启动界面在原位淡出，把画面、触控和焦点交给真实页面。进程存活期间 `MainActivity` 销毁重建或退出重进时直接复用已有 WebView 与服务连接；若后台期间 WebView 渲染进程被系统回收，回到前台时由恢复遮罩接续离开前的模糊截图，见[渲染进程恢复](#渲染进程恢复)。

## 启动契约

```mermaid
flowchart TD
    A["RosettaApplication（StartupEngine 按进程路由）"] --> B["MainActivity：系统角色动画 → 同位静帧 → 收进状态胶囊、骨架升起"]
    A --> C["IO 并行根节点：preferences / arcane_config / supervisor_engine → loopback_default_ip + arcane_container → arcane_sign_in"]
    A --> W["Main 根节点：dashboard_browser（预热系统 WebView 与 CookieManager）"]
    C --> D["dashboard_load：打开 /containers（复用已预热 WebView）"]
    W --> C
    W --> D
    D --> E["Svelte 挂载当前环境的列表或空状态"]
    E --> F["网页桥通知 → 测量标题与底部导航 → postVisualStateCallback"]
    F --> G["启动界面原位淡出，露出真实页面"]
    B --> G
```

登录在容器就绪与 WebView 预热之后进行，经 `HttpURLConnection` 请求 Arcane 的认证接口，将签发的 `Set-Cookie` 写入 `CookieManager` 并立即 `flush()`，让 WebView 直接带有效会话打开页面。`StartupEngine` 按 `@Trigger(processes = ...)` 精确隔离各进程：仅主界面进程执行 `DashboardStartupTasks`，`:supervisor` 进程只执行 `SupervisorStartupTasks`（并行打开 `supervisor.db` 与清理资产暂存目录），`:worker*` 与测试进程不会拉起 WebView 或 Arcane。首屏交接完成时 `MainActivity` 调用 `reportFullyDrawn()` 向系统与 Macrobenchmark 报告 TTFD；`:app` 显式接入 `androidx.profileinstaller`（1.4.1，修复多进程 Profile 采集/安装）并随 release APK 打包由 `//app/benchmark` 采集的 Baseline Profile 与 Startup Profile（覆盖主进程、`:supervisor` 与 Worker 启动热点）。网页桥、Cookie 与页面托管的结构见[模块](../architecture/modules.md)。

依赖版本以 [MODULE.bazel](../../MODULE.bazel) 为准。启动主题只设在 `MainActivity`，Application 与 Worker、Supervisor 继续使用原主题，运行框架不依赖启动图案。

| 项目 | 契约 |
|---|---|
| 图标 | `@drawable/mascot_splash`，无独立图标底板的 `Theme.SplashScreen` |
| Android 12+（API 31+） | 原生 AnimatedVectorDrawable（动画矢量），单次 1000 ms |
| API 26–30 | AndroidX 兼容启动窗口显示静态图标。系统按屏幕密度选择 PNG，画面取自 AVD 的眨眼比耶姿态 |
| 构图 | 288 × 288 dp 画布，系统安全圆直径 192 dp。人物圆在 1024 × 1024 视口内的圆心为 (512, 512)，半径为 338，实际直径约 190.1 dp |
| 浅色／深色 | 人物圆外的窗口背景统一为浅粉色 `#FAD2E8`。状态栏使用深色图标。API 27+ 导航栏同为浅粉色并使用深色按钮，API 26 为浅色按钮保留深色导航栏 |
| 系统图案交接 | AndroidX 的退出回调保留本次系统图标，清除退出层背景，让下方的准备面板可见。页面仍在准备时继续播放本次角色动作，结束时直接对系统图标与同源静帧做 100 ms 交叉淡变，完成后移除系统层。静帧对齐系统图标中心并使用完整 288 dp 画布 |
| 系统栏 | 内容绘制到透明系统栏后方。导航栏关闭系统对比度底色，图标明暗随角色底色、骨架和真实网页切换。网页的浮动按钮保留手势与显示切口安全区 |

## 加载界面

骨架照着网页的布局画出容器页，交接时只需淡出覆盖层，网页本身不平移也不缩放，避免在交接帧对硬件加速的 WebView 做几何变换。

| 元素 | 来源与行为 |
|---|---|
| 骨架 | 由 Compose 的 `DashboardSkeleton` 绘制，尺寸取自网页的紧凑布局：网页 1 CSS px 等于 1 dp，h1 在状态栏下方 44 dp（外壳的 1.75rem 加分区的 1rem），左右边距 12 dp，下面依次是页头按钮、副标题、计数、工具栏和 3 张容器卡片占位。宽度 600 dp 起换成宽屏外壳：侧栏（840 dp 以下为 64 dp 图标栏，840 dp 起为 288 dp 完整侧栏）、圆角主面板里的 8 行表格、32 dp 底部引擎状态栏。标题是真实文字「容器」，其余是占位块 |
| 占位块 | 页面前景色 7%（深色 9%）的圆角块，卡片与面板用网页的卡片色和描边。准备期间一道斜向高光每 1.6 s 扫过卡片与主面板内部，页面背景保持纯色，分隔铰链处的骨架断开 |
| 状态胶囊 | 占底部导航的位置和尺寸：宽为窗口的 98%、最多 448 dp，底边距离屏幕底部不少于 24 dp。宽屏时宽 360 dp，浮在主面板上、引擎状态栏上方。左端是角色头像，右侧是当前阶段，底边一条细进度线：一般阶段来回移动，导入镜像时按已写入的字节显示真实百分比，并在下面提示镜像保存在本机 |
| 错误卡 | 失败时胶囊在 240 ms 内向上展开：出错的步骤、可选中的原始错误（等宽字体，最多 8 行，可滚动）、复制详情与重试。占位块同时在 200 ms 内压暗到 40%，高光停止 |

| 阶段 | 画面 |
|---|---|
| 0–900 ms | 系统 splash 结束后，同位静帧留在粉色底上 |
| 900 ms 内就绪 | 不出骨架，启动界面 260 ms 穿透淡出，角色放大 6% |
| 收拢（480 ms） | 粉色底在 320 ms 内淡去，骨架各行每隔 24 ms 依次上移 4 dp 淡入。角色沿弧线缩到胶囊头像的位置，360 ms 落位并让钥匙瞳闪一下；胶囊的圆形先在角色下方淡入，再向右展开，阶段文字随之出现。160 ms 时系统栏图标换成与页面底色相配的明暗 |
| 准备中 | 高光扫过骨架；阶段文字切换时 120 ms 交叉淡变；导入镜像阶段与常规加载阶段切换时，状态胶囊在 240 ms 内沿固定底边平滑升降，提示行和百分比随之淡入淡出 |
| 对位交接（320 ms） | 竖屏紧凑布局、无分隔铰链、网页 h1 与骨架标题同为「容器」时：前 120 ms 骨架标题对齐到实测的 h1，胶囊变形到实测的底部导航，头像与文字在 100 ms 内淡出；60–260 ms 整个启动界面淡出 |
| 其他交接 | 宽屏、分隔铰链、标题语言不同和登录提示用 260 ms 穿透淡出；网页减少动效时 80 ms 淡变，系统关闭动画时直接切换 |

收拢途中就绪或失败，都等收拢做完再交接或展开错误卡。

## 就绪与失败

容器页就绪由当前环境的真实查询结果驱动。登录提示可以单独接手。网页桥脚本 `assets/bridge.js`（纯 ES5）按系统 WebView 能力分三级接入并只向本机 Arcane 来源（`http://127.0.0.1:3552`）暴露 `window.rosettaBridge`：WebView ≥ 106 使用 `WEB_MESSAGE_LISTENER` + `DOCUMENT_START_SCRIPT`；WebView 82–105 使用 `WEB_MESSAGE_LISTENER` 搭配 `shouldInterceptRequest` 在同源主文档 `<head>` 注入脚本；API 26 原装 WebView（Chromium 58–81）降级为在主线程校验同源的 `@JavascriptInterface` + `evaluateJavascript` 搭配 `<head>` 注入。Android 收到首屏通知后让脚本测量标题和底部导航的位置，经 `WebView.postVisualStateCallback` 确认页面已提交绘制后再开始交接。Activity 停止（熄屏、锁屏或切到后台）时首屏等待停止计时；回到前台后重新计满 45 秒。安全区与折叠屏铰链在连接时写入网页，之后变化时更新。

| 失败 | 界面 | 重试 |
|---|---|---|
| 引擎、镜像、容器、健康检查或登录 | 错误卡 | 重新准备服务 |
| 首屏路由错误、主文档加载错误、在前台连续 45 秒没有首屏、渲染进程崩溃（`didCrash = true`）或页面首次绘制前退出 | 错误卡；交接之后发生时启动界面以失败状态回到页面上方 | 只换一个新的 WebView 重开网页 |
| 页面已经显示后渲染进程被系统回收（`didCrash = false`） | 不报错，[恢复遮罩](#渲染进程恢复)盖住页面，直到新 WebView 首次绘制 | 新 WebView 通过 `restoreState` 恢复原来的历史和地址；没有记录到状态、或恢复后首次绘制前又退出才按上一行处理 |

页面是否“已经显示”按 `onPageCommitVisible` 后的 `postVisualStateCallback` 完成判断。恢复后的页面不套容器页骨架，它不一定是容器页。

引擎就绪前预热的空白 WebView 如果失去渲染进程，打开网页时直接换新 WebView，不算失败。返回仍在运行的界面时 WebView 视图直接保留页面和滚动位置，无需遮罩。引擎栏的 CPU 和内存采样独立更新。

## 渲染进程恢复

正常退到后台再返回时，只要系统没有回收 WebView 渲染进程，页面立刻可见，不显示恢复遮罩。后台期间渲染进程若被系统回收（`onRenderProcessGone(didCrash = false)`），原 WebView 不能复用，回到前台后需要用新 WebView 通过 `restoreState` 重建页面并等待首次提交绘制。这段时间由恢复遮罩盖住页面：先用离开时的模糊页面截图接续系统的任务快照，等得久了再给出状态胶囊。

| 时机 | 行为 |
|---|---|
| 离开前台 | 页面已交接且没有遮罩时，在 API 29+ 失去顶层活动位置（`onTopResumedActivityChanged(false)`）或 API 26–28 失去窗口焦点（`onWindowFocusChanged(false)`）时即通过 API 26 `PixelCopy.request` 截取 WebView 区域并在后台线程经 OpenGL ES 3.0（`BitmapBlur`）高斯模糊，`onPause` 兜底；未发生渲染进程恢复时在取消离开或 `onResume` 时丢弃并回收未消费的截图 |
| 回到前台（渲染进程存活） | 直接显示原 WebView，不触发恢复遮罩，丢弃未消费的截图 |
| 回到前台（渲染进程已被回收） | `DashboardBrowser.onStart` 触发恢复，先消费已准备好的模糊截图铺在页面上方（无截图或尺寸不符时改用页面底色），同时新建 WebView 并 `restoreState`；遮罩期间触摸不交给页面，返回键不在页面内后退 |
| 300 ms 内重新绘制 | 遮罩 120 ms 淡出，与系统快照衔接时看不出切换 |
| 300 ms 后仍未绘制 | 200 ms 内蒙上 12% 的页面底色，表示页面暂不可操作。状态胶囊在底部导航的位置淡入，240 ms 内落到启动时的位置，头像、「正在恢复页面」和进度线随之出现。宽屏或窗口尺寸与首屏测量时不同，胶囊从头像处向右展开；减少动效时只淡入 |
| 重新绘制 | 竖屏紧凑布局时胶囊 120 ms 收回底部导航，整层在 60–260 ms 淡出；其他情况 260 ms 淡出。减少动效 80 ms 淡变，系统关闭动画时直接移除 |
| 恢复失败 | 启动界面以失败状态出现在遮罩下方，遮罩 260 ms 淡出 |

“重新绘制”以 `onPageCommitVisible` 后挂载的 `WebView.postVisualStateCallback` 完成为准。

## 发布素材与 LFS

静态肖像取自 AVD 在 570 ms 的画面。此时手臂回弹已结束，左眼闭合，右眼的金色钥匙瞳带有高光。静帧保留动画的构图、轮廓和渐变，并沿同一个圆裁切。人物外的透明区域透出启动主题的浅粉色。

角色素材归档在 `docs/design/`：`mascot-character-sheet.png` 是含正、侧、背三视图与表情、配色的设定表，`mascot-avatar.png` 与 `mascot-portrait.png` 是头像和肖像，文中所述的静态肖像对应 `mascot-splash-still.png`。

| 仓库资源 | 用途 | 大小（未编译） |
|---|---|---|
| `docs/design/mascot-splash-still.png` | 2048 × 2048 像素的透明静帧，用于构建期采样 | 约 1.25 MiB |
| `app/src/main/res/drawable-v31/mascot_splash_vector.xml` | API 31+ 动画矢量，6,008 条绘制路径 | 约 1.21 MiB |
| `app/src/main/res/drawable-anydpi-v31/mascot_splash.xml`、`app/src/main/res/animator-v31/`、`app/src/main/res/interpolator-v31/` | 动画入口、109 个目标、106 份 animator 和袖口共用的回弹曲线 | 合计约 96.5 KiB |
| `app/src/main/res/color/mascot_splash_gradient_*.xml` | 164 份动画渐变定义 | 合计约 62.2 KiB |

Gradle 按完整画布用预乘透明度逐级缩小静帧，生成 ldpi 至 xxxhdpi 六种标准密度的 `mascot_splash_still` PNG。缩放保留 288 dp 画布的透明边距。系统图标在 API 26–30 引用这组静帧，API 31+ 优先选用 `anydpi-v31` 动画，App 内同位接续始终使用这组静帧。

### 动画图层

紫色与金色双眼、钥匙瞳和嘴部表情沿用原有关键帧。发髻、刘海和发梢沿原有支点摆动。固定的发束和衣料裁切在制图时直接写入相应的填色轮廓。动画保留五处局部裁切，其中眼眶开合、睫毛和肘部的边界随姿态变化。

人物绘制完成后，最后一条路径使用启动窗口共用的 `@color/mascot_splash_background` 覆盖圆外笔画。覆盖范围包住整段动作可能画到的位置，圆周只需绘制一次。这张 AVD 专用于浅粉色启动窗口，圆外覆盖区带有背景色。

发丝和衣料的固定轮廓按整段动作中的遮挡与颜色对比保留细节。露出的细线和高光保留较密的控制点，邻近颜色或被覆盖的轮廓使用较少的直线、二次或三次贝塞尔曲线。制图时逐层累计这些替换在浅粉背景上造成的像素差，避免多笔各自很小的改动叠成明显色差。形变轮廓在各个关键姿态使用相同的指令序列，控制点逐一对应。眨眼时，26 层闭眼睫毛的轮廓、填充与描线透明度共用 280 至 460 ms 的推进曲线。

平涂复用相近的色值，五官区域单独控制精度。最后一步合并色值时，五官每个 RGB 通道的差值最多为 2，其余区域最多为 4。完全落在渐变端点外侧的色块直接使用端点颜色。底图共使用 1,311 种不透明平涂色。

同一色层中，相距较远、互不相交的小片各自绘制，沿用同一组变换、填色和渐变。这样每条路径的包围矩形更紧凑。含孔洞或相互覆盖的轮廓一起保留，以维持填充结果。

前臂衣料用渐变表现衣褶和轮廓。在前臂遮挡下，31 层衣料使用固定的局部轮廓，随手臂父图层移动。可见接缝和裁切边缘继续形变，共用一条 520 ms 的回弹曲线，300 ms 到位，380 ms 达到最大幅度，520 ms 回落。

鼻部由原有的高光和阴影着色。下颌轮廓归脸部绘制，脸部底稿收在下颌描线内。左侧活动发束绘制在固定后发上方。右侧卷发、固定后发和脸旁发束在可见接缝处随摆动保持重叠。左眉穿过刘海时，两层发束沿眉线衔接，发束外沿由原裁切轮廓限定。

金色钥匙发夹下方的亮面和阴影沿发束延伸到左眼上方，随左侧刘海一起摆动。头顶与刘海相接的高光用同一粉色衔接，深色底层收在高光内侧。

`docs/design/` 下的设定图、头像、肖像和静帧，以及动画矢量底图，通过 Git LFS 保存，动画入口、animator 和渐变使用普通 Git 文本。[Git LFS 规则](../../.gitattributes)

Git LFS 的安装与拉取见[构建环境](../development/building.md#环境)，CI checkout 同样拉取 LFS 内容。

[App 的 Lint 特许](../../app/lint.xml)仅覆盖动画矢量底图的 `VectorPath` 长路径提示与 `VectorRaster` 普通图标尺寸建议，分别用于保留绘画轮廓和官方 288 dp 画布。

## 原生动画的绘制成本

| 设备与输入 | 独立测量方法 | 对应版本的实测成本 |
|---|---|---|
| HONOR YAL-AL10，Android 10，源码基点 `5dacf7c`，动画底图 SHA-256 前缀 `156762a2ef74`，debug 对照包 | 系统原生 AVD 绘制到 864 × 864 像素的硬件表面。每轮取 61 个等时姿态，首帧单列，4 轮其余 240 个样本计入时间定位、提交和读回 | 单帧 p50 为 69.9 ms，p95 为 73.0 ms |

同一设备每轮新建进程，从打开 AVD 资源到矢量和动画轨道就绪，4 轮中位数为 309 ms。让 Android 渲染线程独立播放，5 轮首秒取得 17 至 18 个不同画面。这台真机的产品启动主题显示静态肖像。

Android 15（API 35）Pixel 9a 模拟器上，同一动画在独立硬件表面自然播放，5 轮首秒取得 45 至 49 个不同画面。在系统创建的冷启动窗口中，测试 Activity 延后首页首帧以观察完整动画。用 Perfetto 对应图标图层和实际显示帧，排除丢弃帧与窗口转场，从图标首帧呈现起计一秒。6 轮分别呈现 33、27、33、32、31、32 帧，中位数为 32，最长的两帧间隔为 229 ms。

## 官方接口

- [AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen)
- [迁移与启动主题](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)
