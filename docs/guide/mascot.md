# Rosetta 看板娘与视觉设定

[文档目录](../README.md) · [应用界面与启动](../architecture/app-ui.md) · [模块职责](../architecture/modules.md) · [首页横幅](../assets/rosetta.webp)

**本页为 Rosetta 旗舰 App 看板娘官方角色设定、视觉色板及仓库内原画与启动页素材归属的唯一权威说明。** 看板娘仅用于对外旗舰产品 **Rosetta** 的视觉形象，不向容器客体（`/mnt/asl/`）或内部 `ASL` 框架层暴露，遵守[内部与对外命名边界](../architecture/overview.md#内部与对外命名边界)。

---

## 形象展示

| 官方头像（眨眼比耶） | 官方肖像（异色瞳特写） |
| :---: | :---: |
| <img src="../assets/mascot/mascot-avatar.png" alt="Rosetta 看板娘官方头像" width="320" /> | <img src="../assets/mascot/mascot-portrait.png" alt="Rosetta 看板娘官方肖像" width="320" /> |

### 角色设定总图（三视图、表情、配件与色板）

[![Rosetta 看板娘角色设定三视图与配件细节](../assets/mascot/mascot-character-sheet.png)](../assets/mascot/mascot-character-sheet.png)

---

## 外观与视觉色板

| 维度 | 官方设定 |
|---|---|
| **身高与比例** | 身高 **162 cm**，头身比 **≈ 7.8**（头部 1.0 / 上身 2.1 / 下身 4.7） |
| **发型与异色瞳** | 樱桃粉 / 蔷薇粉长发，双侧编发团子发髻配深梅紫蝴蝶结、白蕾丝发箍与同色猫耳；右眼（视角左）为**粉紫水晶瞳**，左眼（视角右）为**琥珀金色钥匙瞳** |
| **标志配饰与服饰** | 额前右侧（视角左）佩戴**金色钥匙发卡**；深梅紫长袖荷叶边女仆连衣裙、白蕾丝围裙与圆领、粉色领结配菱形宝石扣、白蕾丝过膝袜与深梅紫玛丽珍皮鞋 |
| **六组官方表情** | 开心·眯眼笑 · 惊讶 · 眨眼 · 平静·微笑 · 思考 · 困惑 |

| 色板角色 | 工程应用 |
|---|---|
| **深梅紫** | 首页横幅 [rosetta.webp](../assets/rosetta.webp)、架构图核心容器与暗色展示卡基底 |
| **玫红 / 樱花粉** | 主强调色、重点按钮与卡片强调条 |
| **浅粉底色（`#FAD2E8`）** | 启动窗口 `mascot_splash_background`（明暗统一浅粉配深色系统栏图标）与 `RosettaTheme` 玻璃边框微光 |
| **琥珀金 / 熏衣草紫** | 钥匙瞳/发卡与关键性能高亮 / 架构图次级强调色 |

---

## 素材归档与构建边界

遵守仓库“`docs/` 禁止被任何构建目标引用”的布局门禁，看板娘素材按是否参与构建分置两处：

| 文件路径 | 用途 | 参与构建 |
|---|---|---|
| [`app/artwork/mascot-splash-still.png`](../../app/artwork/mascot-splash-still.png) | 唯一构建期静态原图（2048×2048 透明 PNG），由 `//app/base:splash_portraits` 生成 API 29–30 六档密度 PNG 并复用于启动覆盖层与状态胶囊 | **是**（`//app/base`） |
| [`app/base/src/main/res/drawable-anydpi-v31/mascot_splash.xml`](../../app/base/src/main/res/drawable-anydpi-v31/mascot_splash.xml) | API 31+ AndroidX SplashScreen 原生动画矢量（AVD） | **是**（`//app/base`） |
| [`docs/assets/mascot/mascot-character-sheet.png`](../assets/mascot/mascot-character-sheet.png) | 角色三视图、表情、配件与色板设定总图 | 否 |
| [`docs/assets/mascot/mascot-portrait.png`](../assets/mascot/mascot-portrait.png) | 高清肖像立绘原图（异色瞳特写） | 否 |
| [`docs/assets/mascot/mascot-avatar.png`](../assets/mascot/mascot-avatar.png) | 官方头像原图（761×761） | 否 |
| [`docs/assets/rosetta.webp`](../assets/rosetta.webp) | 仓库首页透明圆角横幅（1920×960 WebP） | 否 |

运行时启动页与渲染衔接详见[App 与启动架构 — 启动页素材管线](../architecture/app-ui.md#启动页素材管线)。
