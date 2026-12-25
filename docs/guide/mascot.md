# Rosetta 看板娘与视觉设定

[文档目录](../README.md) · [应用界面与启动](../architecture/app-ui.md) · [仓库布局与模块职责](../architecture/modules.md) · [首页横幅](../assets/rosetta.webp)

**本页记录 Rosetta 旗舰 App 看板娘的官方角色设定、视觉符号、主题色板以及仓库内的原画与启动页素材归属。** 看板娘仅作为对外旗舰产品 **Rosetta** 的视觉形象（App 启动页、状态胶囊、仓库横幅与品牌资产），不向容器客体（`/mnt/asl/`）或内部 `ASL` 框架层暴露，遵守[内部与对外命名边界](../architecture/overview.md#内部与对外命名边界)。

---

## 形象展示

| 官方头像（眨眼比耶） | 官方肖像（异色瞳特写） |
| :---: | :---: |
| <img src="../assets/mascot/mascot-avatar.png" alt="Rosetta 看板娘官方头像" width="320" /> | <img src="../assets/mascot/mascot-portrait.png" alt="Rosetta 看板娘官方肖像" width="320" /> |

### 角色设定总图（三视图、表情、配件与色板）

[![Rosetta 看板娘角色设定三视图与配件细节](../assets/mascot/mascot-character-sheet.png)](../assets/mascot/mascot-character-sheet.png)

---

## 外观与标志性元素

| 维度 | 官方设定 |
| :--- | :--- |
| **身高与比例** | 身高 **162 cm**，头身比 **≈ 7.8**（头部 1.0 / 上身 2.1 / 下身 4.7） |
| **发型与发色** | 樱桃粉 / 蔷薇粉长发，双侧蓬松编发团子发髻配深梅紫蝴蝶结发带，头顶佩戴白蕾丝发箍与同色粉色猫耳（白绒耳毛） |
| **核心异色瞳** | 右眼（视角左）为**粉紫水晶瞳**；左眼（视角右）为**琥珀金色钥匙瞳**（瞳孔中央内嵌发光金色钥匙纹样） |
| **标志配饰** | 额前右侧（视角左）别有一枚**金色钥匙发卡**，呼应 Rosetta 破译与打通跨架构边界的“钥匙”意象 |
| **服饰细节** | 深梅紫色长袖荷叶边女仆连衣裙、白蕾丝围裙与白圆领、粉色领结配中央金色菱形宝石扣；下装搭配白蕾丝过膝袜（深梅紫蝴蝶结袜带）与深梅紫玛丽珍皮鞋 |
| **六组官方表情** | 开心·眯眼笑 · 惊讶 · 眨眼 · 平静·微笑 · 思考 · 困惑 |

---

## 视觉色板与界面应用

看板娘的配色体系同步延伸至 Rosetta 旗舰 App 的启动窗口、Compose 界面主题与仓库文档视觉资产：

| 角色 / 用途 | 色彩说明 | 工程应用 |
| :--- | :--- | :--- |
| **深梅紫** | 暗色基底与裙装主色 | 仓库首页横幅 [rosetta.webp](../assets/rosetta.webp)、架构图暗色核心容器与展示卡片底色 |
| **玫红 / 樱花粉** | 发色与领结主强调色 | 重点交互按钮、展示卡片强调条与主题高亮 |
| **浅粉底色（`#FAD2E8`）** | 柔粉背景主色 | App 启动窗口 `mascot_splash_background`（明暗模式统一浅粉底色配深色系统栏图标）及 `RosettaTheme` 玻璃边框微光 |
| **琥珀金** | 钥匙瞳、钥匙发卡与宝石扣点缀色 | 关键性能高亮、状态点缀与矢量架构图通道标识 |
| **熏衣草紫** | 右眼水晶瞳点缀色 | 架构图与功能卡片次级强调色 |

---

## 素材归档与构建边界

为严格遵守仓库“**`docs/` 仅存放文档与非构建资产、禁止被构建目标引用**”的布局门禁，看板娘素材按是否参与 Android 构建分置于两处：

| 文件路径 | 归属与用途 | 是否参与构建 |
| :--- | :--- | :--- |
| [`app/artwork/mascot-splash-still.png`](../../app/artwork/mascot-splash-still.png) | 唯一构建期静态原图（2048×2048 透明 PNG），导出自启动动画 570 ms 眨眼比耶姿态，由 `//app/base:splash_portraits` 生成 API 29–30 六档密度 PNG（`ldpi`～`xxxhdpi`），同时复用于 `DashboardLaunchScreen` 与 `DashboardStatusCapsule` | **是**（`//app/base`） |
| [`app/base/src/main/res/drawable-anydpi-v31/mascot_splash.xml`](../../app/base/src/main/res/drawable-anydpi-v31/mascot_splash.xml) | API 31+ 原生 AndroidX SplashScreen 动画矢量（AVD，搭配 `drawable-v31/mascot_splash_vector.xml` 与 `animator/mascot_*.xml`） | **是**（`//app/base`） |
| [`docs/assets/mascot/mascot-character-sheet.png`](../assets/mascot/mascot-character-sheet.png) | 角色三视图、六组表情、细节配件与色板设定总图 | 否（文档归档） |
| [`docs/assets/mascot/mascot-portrait.png`](../assets/mascot/mascot-portrait.png) | 高清肖像立绘原图（异色瞳微笑特写） | 否（文档归档） |
| [`docs/assets/mascot/mascot-avatar.png`](../assets/mascot/mascot-avatar.png) | 眨眼比耶官方头像原图（761×761） | 否（文档归档） |
| [`docs/assets/rosetta.webp`](../assets/rosetta.webp) | 仓库首页透明圆角横幅（1920×960 Retina WebP） | 否（README 门面） |

关于 API 29–30 静帧采样管线与 API 31+ 动画启动页的完整运行时衔接逻辑，见[App 与启动架构 — 启动页素材管线](../architecture/app-ui.md#启动页素材管线)。
