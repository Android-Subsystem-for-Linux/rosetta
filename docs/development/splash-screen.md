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
| 构图 | 288 × 288 dp 画布，系统安全圆直径 192 dp。素材在 1024 × 1024 视口内以 (512, 512) 为圆心、338 为半径裁切，实际直径约 190.1 dp |
| 浅色／深色 | 人物圆外的窗口背景统一为浅粉色 `#FAD2E8`。状态栏使用深色图标。API 27+ 导航栏同为浅粉色并使用深色按钮，API 26 为浅色按钮保留深色导航栏 |
| 结束 | 首页可绘制后随首帧移除；不等待图标动画、容器或服务，静态图不额外停留 |

`windowSplashScreenAnimationDuration` 只描述图标动画自身的时长。App 不注册退出动画回调，也不计算剩余播放时间：首帧绘制完成即移除启动窗口，动画未播完时按实际绘制时间截断。返回前台且无需新建启动窗口时，不重播。

## 发布素材与 LFS

静态肖像以角色设定中的[肖像](../角色设定/肖像.png)和[三视图](../角色设定/三视图.png)为参考单独绘制。画面中左侧眼睛闭合，右侧保留金色钥匙瞳，V 字手势位于左颊旁。透明背景透出启动主题的浅粉色。

| 仓库资源 | 用途 | 大小（未编译） |
|---|---|---|
| `app/src/main/artwork/mascot_splash_still.png` | 静态肖像原画，用于构建期采样 | 约 2.27 MiB |
| `app/src/main/res/drawable-v31/mascot_splash_vector.xml` | API 31+ 动画矢量，10,246 条绘制路径 | 约 2.22 MiB |
| `app/src/main/res/drawable-anydpi-v31/mascot_splash.xml`、`app/src/main/res/animator-v31/` | 动画入口，140 个目标共用 137 份 animator | 合计约 0.26 MiB |
| `app/src/main/res/color/mascot_splash_gradient_*.xml` | 211 份动画渐变定义 | 合计约 79.9 KiB |

Gradle 将静态原画居中排入安全圆，为头饰和双发髻留白，再用预乘透明度逐级缩小，生成 ldpi 至 xxxhdpi 六种标准密度的 PNG。288 dp 的完整画布保留透明边距，六个密度资源在通用 debug APK 中合计约 1.91 MiB。API 31+ 通过同名的 `anydpi-v31` 资源优先选择动画。

### 动画图层

脸部、双眼和嘴部沿用原有配色与表情关键帧。发髻、刘海和发梢沿原有支点摆动。素材在各图层的局部坐标中保留整段运动里可能进入圆内的部分，再按眼眶、发束和衣料的局部裁切与前后遮挡精简轮廓。裁切边缘留有抗锯齿余量。

同一色层中，相距较远、互不相交的小片各自绘制，沿用同一组变换、填色和渐变。这样每条路径的包围矩形更紧凑。含孔洞或相互覆盖的轮廓一起保留，以维持填充结果。

前臂衣料用渐变表现衣褶和轮廓。肘部与前臂交叠处只保留对可见接缝有贡献的形变色层。始终藏在裁切区外或前臂下方的一串控制点，在每个关键姿态采用相同的方式裁短，使 Android 能在对应坐标之间连续插值。

鼻部由原有的高光和阴影着色。下颌轮廓归脸部绘制，脸部底稿收在下颌描线内。左侧活动发束绘制在固定后发上方。右侧卷发、固定后发和脸旁发束在可见接缝处随摆动保持重叠。左眉经过刘海的部分由对齐的发束色层绘制，发束外沿由原裁切轮廓限定。

静态原画和动画矢量底图通过 [Git LFS 规则](../../.gitattributes)保存，动画入口、animator 和渐变使用普通 Git 文本。

Git LFS 的安装与拉取见[构建环境](building.md#环境)，CI checkout 同样拉取 LFS 内容。

[App 的 Lint 特许](../../app/lint.xml)仅覆盖动画矢量底图的 `VectorPath` 长路径提示与 `VectorRaster` 普通图标尺寸建议，分别用于保留绘画轮廓和官方 288 dp 画布。

## 低版本静态窗口的成本

| 设备与输入 | 独立测量方法 | 当前绝对成本 |
|---|---|---|
| HONOR YAL-AL10，Android 10，源码基点 `7f5062f`，静态原画 SHA-256 前缀 `f4cdceabd618`，debug APK | 每轮新建进程，从实际启动主题读取 AndroidX 的 `windowBackground`，在已预热的 1080 × 2340 硬件表面绘制首帧并读回，取 4 轮中位数 | 加载窗口背景 16.6 ms，从加载开始到首帧读回 60.2 ms |

## 原生动画的绘制成本

| 设备与输入 | 独立测量方法 | 当前绝对成本 |
|---|---|---|
| HONOR YAL-AL10，Android 10，源码基点 `7f5062f`，动画底图 SHA-256 前缀 `2cd46a684ab7`，debug 对照包 | 系统原生 AVD 绘制到 864 × 864 像素的硬件表面。每轮取 61 个等时姿态，首帧单列，4 轮其余 240 个样本计入时间定位、提交和读回 | 单帧 p50 为 157.7 ms，p95 为 162.4 ms |

同一设备在全新测量进程中，从打开 AVD 资源到矢量和动画轨道就绪，4 轮中位数为 792 ms。让 Android 渲染线程自行播放完整时间线时，5 轮在启动播放后的第一秒内均输出 7 帧，动作仍有明显跳帧。这台真机的产品启动主题使用静态图，Android 12+ 真机的系统冷启动耗时未测量。

在相同的硬件表面上对活动姿态分段计时，时间定位中位数为 4.4 ms，绘制记录为 3.4 ms，提交并等待硬件帧呈现为 147.6 ms，随后读回为 1.9 ms。连续处理 18 个姿态时，渲染线程累计消耗约 2.6 秒 CPU 时间。进一步降低动画成本的重点是姿态变化后的重绘。

## 官方接口

- [AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen)
- [迁移与启动主题](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)
