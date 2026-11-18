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
| API 26–30 | 同一交付版本动画最终姿态的渐变静态矢量 |
| 构图 | 288 × 288 dp 画布，居中直径 192 dp 安全圆；保留原透明边距与圆形裁切，不额外 inset |
| 浅色／深色 | 背景 `#FAD2E8`／`#241B2B`，浅色取自 Launcher 图标背景主色；状态栏图标随 night 资源切换；API 27+ 导航栏同背景，API 26 保留深色导航栏以适配浅色按钮 |
| 结束 | 首页可绘制后随首帧移除；不等待图标动画、容器或服务，静态图不额外停留 |

`windowSplashScreenAnimationDuration` 只描述图标动画自身的时长。App 不注册退出动画回调，也不计算剩余播放时间：首帧绘制完成即移除启动窗口，动画未播完时按实际绘制时间截断。返回前台且无需新建启动窗口时，不重播。

## 发布素材与 LFS

启动页的动画与静态图来自同一个 XML 矢量素材包，并共享渐变定义。

| 仓库资源 | 用途 | 大小（未编译） |
|---|---|---|
| `app/src/main/res/drawable/mascot_splash.xml` | API 26–30 静态矢量 | 约 5.82 MiB |
| `app/src/main/res/drawable-v31/mascot_splash_vector.xml` | API 31+ 动画矢量，7,382 条绘制路径 | 约 2.71 MiB |
| `app/src/main/res/drawable-v31/mascot_splash.xml`、`app/src/main/res/animator-v31/` | 动画入口，140 个目标共用 137 份 animator | 合计约 0.34 MiB |
| `app/src/main/res/color/mascot_splash_gradient_*.xml` | 256 份共享渐变定义 | 合计约 97.6 KiB |

动画保留脸部、双眼和嘴部的完整矢量图层。发髻、刘海和发梢沿原有支点摆动，固定色层沿用原色与渐变。素材按摆动范围裁去遮挡部分，并从复合路径中去掉对最终着色影响很小的细碎轮廓。头部轮廓使用比衣料更细的简化精度。

前臂衣料用渐变表现衣褶和轮廓。肘部与前臂交叠处只保留对可见接缝有贡献的形变色层，随色层一起移除对应的插值动画。保留的形变沿用原有的关键姿态、时长和插值曲线。

鼻部由原有的高光和阴影路径直接绘制。下颌轮廓归脸部绘制，脸部底稿收在下颌描线内。左侧整根活动发束绘制在固定后发上方，由发束本身覆盖重叠区域。右侧卷发、固定后发和脸旁发束保留完整原图层，接缝随摆动保持重叠。左眉经过刘海的部分由对齐的发束色层绘制，发束外沿由原裁切轮廓限定。

两份大型 vector 通过 [Git LFS 规则](../../.gitattributes)保存，动画入口、animator 和共享渐变使用普通 Git 文本。

Git LFS 的安装与拉取见[构建环境](building.md#环境)，CI checkout 同样拉取 LFS 内容。Android 构建会把完整资源编译进 APK。

[App 的 Lint 特许](../../app/lint.xml)仅覆盖上述两份 vector 的 `VectorPath` 长路径提示与 `VectorRaster` 普通图标尺寸建议，分别用于保留绘画轮廓和官方 288 dp 画布。

## 原生动画的绘制成本

| 设备与输入 | 独立测量方法 | 当前绝对成本 |
|---|---|---|
| HONOR YAL-AL10，Android 10，源码基点 `4cb1a3d`，动画底图 SHA-256 前缀 `2ac807370b71`，debug 对照包 | 系统原生 AVD 绘制到 864 × 864 像素的硬件表面。每轮取 61 个等时姿态，首帧单列，其余 4 轮共 240 个样本，计入时间定位、提交和读回 | 单帧 p50 为 207 ms，p95 为 212 ms |

让 Android 渲染线程自行播放完整时间线时，五轮在启动播放后的第一秒内均输出 5 帧，动作仍有明显跳帧。这台真机的产品启动主题使用静态图，Android 12+ 真机的系统冷启动耗时未测量。

## 官方接口

- [AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen)
- [迁移与启动主题](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)
