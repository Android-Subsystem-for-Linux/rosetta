# App 启动页

[文档目录](../README.md) · [构建](building.md) · [安装](../guide/running.md#1-构建与安装)

App 使用 AndroidX SplashScreen，在系统启动窗口中显示角色图案；首页可绘制即进入 Compose 控制台，不等待图标动画播完，也不增加独立启动 Activity 或 Supervisor 就绪条件。

## 启动契约

```mermaid
flowchart LR
    Launcher["Launcher / 冷启动与温启动"] --> Starting["MainActivity<br/>Theme.Rosetta.Starting"]
    Starting --> Install["installSplashScreen()<br/>super.onCreate() 之前"]
    Install --> Exit["首页已可绘制<br/>首帧后移除启动窗口"]
    Exit --> Console["Theme.Rosetta 控制台"]
```

依赖版本以 [版本目录](../../gradle/libs.versions.toml) 的 `coreSplashscreen` 为准。启动主题只设在 `MainActivity`，Application 与 Worker、Supervisor 继续使用原主题，运行框架不依赖启动图案。

| 项目 | 契约 |
|---|---|
| 图标 | `@drawable/mascot_splash`，无独立图标底板的 `Theme.SplashScreen` |
| Android 12+（API 31+） | 原生 AnimatedVectorDrawable（动画矢量），单次 1000 ms |
| API 26–30 | AndroidX 兼容启动窗口显示静态图标。系统按屏幕密度选择眨眼比耶的 PNG 肖像 |
| 构图 | 288 × 288 dp 画布，系统安全圆直径 192 dp。人物圆在 1024 × 1024 视口内的圆心为 (512, 512)，半径为 338，实际直径约 190.1 dp |
| 浅色／深色 | 人物圆外的窗口背景统一为浅粉色 `#FAD2E8`。状态栏使用深色图标。API 27+ 导航栏同为浅粉色并使用深色按钮，API 26 为浅色按钮保留深色导航栏 |
| 结束 | 首页可绘制后随首帧移除；不等待图标动画、容器或服务，静态图不额外停留 |

`windowSplashScreenAnimationDuration` 只描述图标动画自身的时长。App 不注册退出动画回调，也不计算剩余播放时间：首帧绘制完成即移除启动窗口，动画未播完时按实际绘制时间截断。返回前台且无需新建启动窗口时，不重播。

## 发布素材与 LFS

静态肖像以角色设定中的[肖像](../角色设定/肖像.png)和[三视图](../角色设定/三视图.png)为参考单独绘制。画面中左侧眼睛闭合，右侧保留金色钥匙瞳，V 字手势位于左颊旁。透明背景透出启动主题的浅粉色。

| 仓库资源 | 用途 | 大小（未编译） |
|---|---|---|
| `app/src/main/artwork/mascot_splash_still.png` | 静态肖像原画，用于构建期采样 | 约 2.27 MiB |
| `app/src/main/res/drawable-v31/mascot_splash_vector.xml` | API 31+ 动画矢量，6,008 条绘制路径 | 约 1.21 MiB |
| `app/src/main/res/drawable-anydpi-v31/mascot_splash.xml`、`app/src/main/res/animator-v31/`、`app/src/main/res/interpolator-v31/` | 动画入口、109 个目标、106 份 animator 和袖口共用的回弹曲线 | 合计约 96.5 KiB |
| `app/src/main/res/color/mascot_splash_gradient_*.xml` | 164 份动画渐变定义 | 合计约 62.2 KiB |

Gradle 将静态原画居中排入安全圆，为头饰和双发髻留白，再用预乘透明度逐级缩小，生成 ldpi 至 xxxhdpi 六种标准密度的 PNG。288 dp 的完整画布保留透明边距，六个密度资源在通用 debug APK 中合计约 1.91 MiB。API 31+ 通过同名的 `anydpi-v31` 资源优先选择动画。

### 动画图层

紫色与金色双眼、钥匙瞳和嘴部表情沿用原有关键帧。发髻、刘海和发梢沿原有支点摆动。固定的发束和衣料裁切在制图时直接写入相应的填色轮廓。动画保留五处局部裁切，其中眼眶开合、睫毛和肘部的边界随姿态变化。

人物绘制完成后，最后一条路径使用启动窗口共用的 `@color/mascot_splash_background` 覆盖圆外笔画。覆盖范围包住整段动作可能画到的位置，圆周只需绘制一次。这张 AVD 专用于浅粉色启动窗口，圆外覆盖区带有背景色。

发丝和衣料的固定轮廓按整段动作中的遮挡与颜色对比保留细节。露出的细线和高光保留较密的控制点，邻近颜色或被覆盖的轮廓使用较少的直线、二次或三次贝塞尔曲线。制图时逐层累计这些替换在浅粉背景上造成的像素差，避免多笔各自很小的改动叠成明显色差。形变轮廓在各个关键姿态使用相同的指令序列，控制点逐一对应。眨眼时，26 层闭眼睫毛的轮廓、填充与描线透明度共用 280 至 460 ms 的推进曲线。

平涂复用相近的色值，五官区域单独控制精度。最后一步合并色值时，五官每个 RGB 通道的差值最多为 2，其余区域最多为 4。完全落在渐变端点外侧的色块直接使用端点颜色。底图共使用 1,311 种不透明平涂色。

同一色层中，相距较远、互不相交的小片各自绘制，沿用同一组变换、填色和渐变。这样每条路径的包围矩形更紧凑。含孔洞或相互覆盖的轮廓一起保留，以维持填充结果。

前臂衣料用渐变表现衣褶和轮廓。在前臂遮挡下，31 层衣料使用固定的局部轮廓，随手臂父图层移动。可见接缝和裁切边缘继续形变，共用一条 520 ms 的回弹曲线，300 ms 到位，380 ms 达到最大幅度，520 ms 回落。

鼻部由原有的高光和阴影着色。下颌轮廓归脸部绘制，脸部底稿收在下颌描线内。左侧活动发束绘制在固定后发上方。右侧卷发、固定后发和脸旁发束在可见接缝处随摆动保持重叠。左眉穿过刘海时，两层发束沿眉线衔接，发束外沿由原裁切轮廓限定。

金色钥匙发夹下方的亮面和阴影沿发束延伸到左眼上方，随左侧刘海一起摆动。头顶与刘海相接的高光用同一粉色衔接，深色底层收在高光内侧。

静态原画和动画矢量底图通过 [Git LFS 规则](../../.gitattributes)保存，动画入口、animator 和渐变使用普通 Git 文本。

Git LFS 的安装与拉取见[构建环境](building.md#环境)，CI checkout 同样拉取 LFS 内容。

[App 的 Lint 特许](../../app/lint.xml)仅覆盖动画矢量底图的 `VectorPath` 长路径提示与 `VectorRaster` 普通图标尺寸建议，分别用于保留绘画轮廓和官方 288 dp 画布。

## 低版本静态窗口的成本

| 设备与输入 | 独立测量方法 | 当前绝对成本 |
|---|---|---|
| HONOR YAL-AL10，Android 10，源码基点 `7f5062f`，静态原画 SHA-256 前缀 `f4cdceabd618`，debug APK | 每轮新建进程，从实际启动主题读取 AndroidX 的 `windowBackground`，在已预热的 1080 × 2340 硬件表面绘制首帧并读回，取 4 轮中位数 | 加载窗口背景 16.6 ms，从加载开始到首帧读回 60.2 ms |

## 原生动画的绘制成本

| 设备与输入 | 独立测量方法 | 对应版本的实测成本 |
|---|---|---|
| HONOR YAL-AL10，Android 10，源码基点 `5dacf7c`，动画底图 SHA-256 前缀 `156762a2ef74`，debug 对照包 | 系统原生 AVD 绘制到 864 × 864 像素的硬件表面。每轮取 61 个等时姿态，首帧单列，4 轮其余 240 个样本计入时间定位、提交和读回 | 单帧 p50 为 69.9 ms，p95 为 73.0 ms |

同一设备每轮新建进程，从打开 AVD 资源到矢量和动画轨道就绪，4 轮中位数为 309 ms。让 Android 渲染线程独立播放，5 轮首秒取得 17 至 18 个不同画面。这台真机的产品启动主题显示静态肖像。

Android 15（API 35）Pixel 9a 模拟器上，同一动画在独立硬件表面自然播放，5 轮首秒取得 45 至 49 个不同画面。在系统创建的冷启动窗口中，测试 Activity 延后首页首帧以观察完整动画。用 Perfetto 对应图标图层和实际显示帧，排除丢弃帧与窗口转场，从图标首帧呈现起计一秒。6 轮分别呈现 33、27、33、32、31、32 帧，中位数为 32，最长的两帧间隔为 229 ms。正式 App 在首页就绪时立即结束启动窗口。

## 官方接口

- [AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen)
- [迁移与启动主题](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)
