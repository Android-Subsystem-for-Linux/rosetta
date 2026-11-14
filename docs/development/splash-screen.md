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

仅保存 App 实际消费的第 13 版运行包（v13-hairfix，基于第 12 版）XML，不引入预览视频、制作 SVG、验证截图或另一套动画运行库。

| 仓库资源 | 交付入口 | 大小（未编译） |
|---|---|---|
| `app/src/main/res/drawable/mascot_splash.xml` | `android-res/drawable-v24/mascot_splash.xml` | 约 7.31 MiB |
| `app/src/main/res/drawable-v31/mascot_splash_vector.xml` | 同名运行资源 | 约 7.63 MiB |
| `app/src/main/res/drawable-v31/mascot_splash.xml`、`app/src/main/res/animator-v31/` | 动画入口与 251 个 animator | 合计约 2.10 MiB |

运行资源原样导入。两份大型 vector 通过 [Git LFS 规则](../../.gitattributes)保存，动画入口与 animator 使用普通 Git 文本。项目最低 API 为 26，因此静态渐变版本直接作为默认资源，不打包 API 23 的平色版本。动画采用运行包提供的分文件形式，254 个 target 引用全部 251 个 animator。替换素材时使用同一交付版本的静态与动画资源，不手改巨型 XML。

Git LFS 的安装与拉取见[构建环境](building.md#环境)，CI checkout 同样拉取 LFS 内容。LFS 避免把巨型 XML 历史写入普通 Git 对象库，但**不会降低 APK 大小或运行时解析、绘制成本**。素材包含大量 path 与动画；编译通过或离线预览不能证明设备启动耗时与帧率。

[App 的 Lint 特许](../../app/lint.xml)仅覆盖上述两份 vector 的 `VectorPath` 长路径提示与 `VectorRaster` 普通图标尺寸建议，分别保留交付绘画和官方 288 dp 画布。其他资源和检查不受影响，也不据此宣称已消除素材的运行成本。

## 官方接口

- [AndroidX SplashScreen](https://developer.android.com/reference/kotlin/androidx/core/splashscreen/SplashScreen)
- [迁移与启动主题](https://developer.android.com/develop/ui/views/launch/splash-screen/migrate)
