# App 启动页

[文档目录](../README.md) · [构建](../development/building.md) · [安装](../guide/running.md#1-构建与安装)

打开 App 时，Android 显示角色图案，MainActivity 同时准备本机 Arcane 服务和 WebView。容器页挂载首批列表或空状态、绑定交互后通知 Android。WebView 确认这帧可绘制，启动界面才把画面、触控和焦点交给它。

## 启动契约

```mermaid
flowchart TD
    A["启动 MainActivity"] --> B["系统角色动画 → 同位静帧与启动面板"]
    A --> C["连接引擎 → 按需导入镜像 → 启动管理界面 → 登录"]
    A --> W["创建 WebView，附着在启动界面下面"]
    C --> D["打开 /containers"]
    W --> D
    D --> E["Svelte 挂载当前环境的列表或空状态"]
    E --> F["本机网页桥通知 → 应用安全区 → WebView 确认可绘制"]
    F --> G["揭开真实页面"]
    B --> G
```

依赖版本以 [版本目录](../../gradle/libs.versions.toml) 的 `coreSplashscreen` 为准。启动主题只设在 `MainActivity`，Application 与 Worker、Supervisor 继续使用原主题，运行框架不依赖启动图案。

| 项目 | 契约 |
|---|---|
| 图标 | `@drawable/mascot_splash`，无独立图标底板的 `Theme.SplashScreen` |
| Android 12+（API 31+） | 原生 AnimatedVectorDrawable（动画矢量），单次 1000 ms |
| API 26–30 | AndroidX 兼容启动窗口显示静态图标。系统按屏幕密度选择 PNG，画面取自 AVD 的眨眼比耶姿态 |
| 构图 | 288 × 288 dp 画布，系统安全圆直径 192 dp。人物圆在 1024 × 1024 视口内的圆心为 (512, 512)，半径为 338，实际直径约 190.1 dp |
| 浅色／深色 | 人物圆外的窗口背景统一为浅粉色 `#FAD2E8`。状态栏使用深色图标。API 27+ 导航栏同为浅粉色并使用深色按钮，API 26 为浅色按钮保留深色导航栏 |
| 系统图案交接 | AndroidX 的退出回调保留本次系统图标，清除退出层背景，让下方的准备面板可见。页面仍在准备时继续播放本次角色动作，结束时直接对系统图标与同源静帧做 100 ms 交叉淡变，完成后移除系统层。静帧对齐系统图标中心并使用完整 288 dp 画布 |
| 系统栏 | 内容绘制到透明系统栏后方。导航栏关闭系统对比度底色，图标明暗随角色底色、面板和真实网页切换。网页的浮动按钮保留手势与显示切口安全区 |

Redmi sunstone 的 Android 14 系统构建 `OS2.0.6.0.UMQCNXM` 在转交动画图层时发生过 SystemUI 空指针崩溃。该构建用 `setKeepOnScreenCondition` 在会话准备期间显示系统角色，最迟在启动面板需要出现时放行，由系统自行退出并接到同尺寸静帧。Android 只有在应用接管退出动画时才请求复制启动窗口。[Android 14 的启动窗口交接条件](https://github.com/aosp-mirror/platform_frameworks_base/blob/android-14.0.0_r1/services/core/java/com/android/server/wm/ActivityRecord.java#L2676-L2687)

初始化持续 900 ms 后，底部露出「容器」面板。金色钥匙在当前步骤旁轻摆，实际进度推进时沿竖线移到下一行。已经完成的步骤原位变为绿底勾选标记。只有本地缺少内置镜像时出现导入说明。失败时原位直接显示出错步骤、原始原因和重试按钮。引擎或登录失败重新准备服务。已取得会话后的网页错误只重开网页。返回仍在运行的界面保留页面和滚动位置。

容器页就绪由当前环境的真实查询结果驱动。登录提示可以单独接手，首屏路由错误、主文档错误或打开网页后 45 秒仍未得到可绘制首帧，都会结束等待。Android 通过已有的本机来源、主文档网页桥接收通知，先写入系统栏与折叠屏安全区，再读取网页标题位置并等待 `postVisualStateCallback`。引擎栏的 CPU 和内存采样独立更新。

竖屏紧凑布局以真实标题的位置为终点，面板和网页一起上移 190 ms，最后 90 ms 显出引擎栏。首页先就绪时直接用 140 ms 淡入。宽屏、分隔铰链、标题语言不同和登录提示也使用淡入。网页减少动效时用 80 ms 淡变，系统关闭动画时直接切换。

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
