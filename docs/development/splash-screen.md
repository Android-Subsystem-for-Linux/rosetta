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

App 使用修订版 F 的 XML 矢量资源。动画与静态图来自同一个交付包，并共享渐变定义。

| 仓库资源 | 用途 | 大小（未编译） |
|---|---|---|
| `app/src/main/res/drawable/mascot_splash.xml` | API 26–30 静态矢量 | 约 5.82 MiB |
| `app/src/main/res/drawable-v31/mascot_splash_vector.xml` | API 31+ 动画矢量，10,614 条绘制路径 | 约 4.53 MiB |
| `app/src/main/res/drawable-v31/mascot_splash.xml`、`app/src/main/res/animator-v31/` | 动画入口与 251 个 animator | 合计约 0.68 MiB |
| `app/src/main/res/color/mascot_ultimate_fill_*.xml` | 256 份共享渐变定义 | 合计约 97.6 KiB |

动画素材在各关键姿态之间同步简化曲线，减少需要插值的路径形变坐标。前臂衣料用渐变重建着色，保留衣褶和轮廓。素材移除了整段动画都被裁切的绘制路径，保留脸、眼部和发束接缝的细节。

鼻部由原有的高光和阴影路径直接绘制。下颌轮廓归脸部绘制，脸部底稿收在下颌描线内。左侧整根活动发束绘制在固定后发上方，由发束本身覆盖重叠区域。右后发的固定与摆动片段沿接缝局部重叠，在摆动时保持连贯。左眉经过刘海的部分由对齐的发束色层绘制，发束外沿由原裁切轮廓限定。

两份大型 vector 通过 [Git LFS 规则](../../.gitattributes)保存，动画入口、animator 和共享渐变使用普通 Git 文本。动画采用分文件形式，254 个 target 引用全部 251 个 animator。

Git LFS 的安装与拉取见[构建环境](building.md#环境)，CI checkout 同样拉取 LFS 内容。LFS 避免把巨型 XML 历史写入普通 Git 对象库，但**不会降低 APK 大小或运行时解析、绘制成本**。素材包含大量 path 与动画；编译通过或离线预览不能证明设备启动耗时与帧率。

[App 的 Lint 特许](../../app/lint.xml)仅覆盖上述两份 vector 的 `VectorPath` 长路径提示与 `VectorRaster` 普通图标尺寸建议，分别保留交付绘画和官方 288 dp 画布。其他资源和检查不受影响，也不据此宣称已消除素材的运行成本。

## 官方接口

- [AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen)
- [迁移与启动主题](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)
