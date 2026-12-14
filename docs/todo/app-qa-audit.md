# Rosetta App 全界面与跨机型实机验收缺陷清单（待 Review）

> 本文件属于 `docs/todo/`，以终端用户视角对 Rosetta Android App（Display 独占虚拟 KMS 桌面 + 原生 Compose HUD + Arcane WebUI 全部可达路由与弹层）进行全量界面遍历与跨机型尺寸/字号/横屏/导航模式适配验收，供 review 后按优先级分批修复；全部修复验收完成后按仓库约定删除。

## 验收环境与覆盖矩阵

- **真机基准**：Redmi Note 12 5G（`951bc1ce0622`，`1080×2400 @ 440 dpi` = `392×872 dp`，120 Hz，Android 14 / MIUI / HyperOS，全面屏手势导航）
- **被测产物**：`rosetta-release.apk`（主仓 `7162e807`，`3rdparty/arcane` `dc2528aae`），运行 `rosetta-ui`（`rosetta/ui:cecfa822fecd`）与 `rosetta-desktop`（`rosetta-phosh:trixie`）
- **多机型/多形态压测**：
  - 小屏 + 大字体：`wm density 520`（`332×738 dp`，模拟小屏手机/折叠屏外屏）+ `font_scale = 1.3`
  - 横屏 + 挖孔屏 + 桌面壳触发：`user_rotation = 1`（`872×392 dp`，触发 `>= 600 dp` 侧边栏桌面壳 + 左侧挖孔安全区）
  - 三大金刚键（`inset-bottom = 48 dp`）、深色/OLED、折叠屏铰链与启动/恢复态：结合实机像素边界与全量源码静态审查确认

| 模块 | 已实机打开核查的界面（全量可达界面） | 结论 |
| --- | --- | --- |
| Display 桌面与手势 | 进出场转场、Phosh 桌面、Console、Nautilus、Overview、全部应用、顶栏/底栏手势、侧滑返回拦截、**横屏进入 Display** | **不通过**：底/顶栏与系统全面屏手势冲突（QA-01/04）、横屏进场双影花屏与双标题栏（QA-05）、进场顶底条短暂重叠（QA-03） |
| Display Compose HUD | 悬浮球、快捷条、控制中心、快捷键 3 页签、设置全屏滚动、虚拟鼠标、软键盘 + ExtraKeysBar、深色模式、**窄屏+1.3× 字号**、**横屏** | **不通过**：窄屏/大字号「更多」按钮溢出不可达（QA-06）、底部忽略手势安全区（QA-02）、圆角高光直线溢出（QA-07）、横屏面板 `widthIn` 失效拉满整屏（QA-08） |
| 容器（列表/详情/创建/编辑） | `/containers`（工具栏/筛选/排序/查看/卡片 `...`/更新失败浮层/深色/窄屏/横屏）、`/containers/new`、`/containers/[id]`（全部 9 页签：概览/指标/流程/日志实时流/Shell/配置/标签/网络/Inspect + 横屏滚动悬浮头）、`/containers/[id]/edit` | **不通过**：流程页签恒 400（QA-11）、卡片 `...` 空闲失灵与 500 关联链路（QA-12）、`rosetta-ui` 缺自保护（QA-13）、本地镜像误检（QA-14）、窄屏/改密度整页裁切+状态栏白字（QA-16） |
| 镜像 / 数据卷 / 网络 / 项目 / GitOps | `/images`、`拉取镜像` 抽屉、`/images/[id]`（概览/历史/证明/安全漏洞）、`/images/builds`、`/images/registries`、`/volumes`、`创建数据卷` 抽屉、`/volumes/[name]`（概览/工作区/备份）、`/networks`、`创建网络` 抽屉、`/networks/[id]`、`/networks/ports`、`/networks/topology`、`/projects`、`/projects/new`、`/projects/templates`、`/projects/variables`、`/gitops`、`/gitops/repositories` | **不通过**：镜像历史宽表手机端崩溃式折行裁切（QA-23）、拓扑控件被底栏遮挡（QA-22）、数据卷概览拆字+备份分裂按钮错位与 Arcane 露出（QA-24/25）、新建项目头部错位（QA-26） |
| 仪表盘 / 设置（全 9 子页）/ 系统（全 12 子页）/ 账户 | `/dashboard`、`/updates`、`/security`、`/events`（含筛选）、活动中心（竖屏抽屉 + 横屏浮层）、移动端导航面板、`/settings` 及全部 9 子页（`security`/`timeouts`/`storage`/`tunnel`/`builds`/`activity`/`automations`/`docker`/`rosetta`）、`/system` 及全部 12 子页（`users`/`groups`/`roles`/`api-keys`/`authentication`/`notifications`/`webhooks`/`backups`/`backups/s3`/`branding`/`connectivity`/`diagnostics`）、`/account`（账户 + 首选项） | **不通过**：滚屏隐藏底栏后跳转不恢复（QA-18）、返回键不关弹层（QA-19）、三键导航机型全部底抽屉与 FAB 被遮挡（QA-17）、横屏侧边栏/活动中心/悬浮头多处越界（QA-20）、多处品牌露出与严重错译（QA-31/32） |
| 底层引擎与宿主工具 | `dockerd` / `runsc-sandbox` 进程状态与 `logcat`、`devtools` CLI | **不通过**：`dockerd` 与 `runsc-sandbox` 持续 `BinderProxy` 泄漏（QA-15）；`devtools docker --help` 误报异常（QA-33） |

---

## 缺陷总览（共 33 项：P0 × 6、P1 × 15、P2 × 12）

| 编号 | 级别 | 类别 | 问题摘要 | 跨机型风险 |
| --- | --- | --- | --- | --- |
| [QA-01](#qa-01) | **P0** | Display 手势 | Phosh 底栏与 Android 全面屏上滑手势冲突，上滑必进系统多任务；浅色应用底部露黑边 | 所有全面屏手势机型 |
| [QA-05](#qa-05) | **P0** | Display 渲染 | 横屏进入 Display 首帧出现 4:1 压扁双影花屏，modeset 后仍残留双层 Nautilus 标题栏 | 横屏 / 平板 / 折叠屏 |
| [QA-06](#qa-06) | **P0** | Display HUD | 小屏或大字号下 `DisplayQuickBar` 最右「更多」按钮被裁出屏外，无法打开控制中心与设置 | ≤360 dp 小屏 / ≥1.2× 字号 |
| [QA-11](#qa-11) | **P0** | WebUI 主链路 | 容器详情「流程（Processes）」页签恒定 HTTP 400（`dockerd` 仅支持 `ps -ef`） | 全机型 |
| [QA-12](#qa-12) | **P0** | WebUI 主链路 | `rosetta-desktop` 卡片 `...` 空闲点击失灵 + 28 dp 过小热区误触 + 偶发 500 链路定位 | 全机型 |
| [QA-16](#qa-16) | **P0** | 跨机型适配 | 密度/字号/折叠变化后 WebView 沿用旧 DPI 整页右裁切 + 重建/退出 Display 后状态栏变白字几乎不可见 | 折叠屏 / 调显示大小 / 横竖屏 |
| [QA-02](#qa-02) | **P1** | Display HUD | 快捷条、控制中心、设置/快捷键面板及虚拟鼠标忽略系统底部手势/导航栏安全区 | 所有手势与三键机型 |
| [QA-03](#qa-03) | **P1** | Display 转场 | 进入 Display 过渡期 Android 系统状态栏与 Phosh 顶栏重叠闪烁 | 全机型 |
| [QA-04](#qa-04) | **P1** | Display 手势 | Phosh 顶栏下拉与 Android 通知栏冲突，点击顶栏无快速设置响应 | 全机型 |
| [QA-07](#qa-07) | **P1** | Display HUD | `elevatedSurface` 顶部高光直线超出大圆角范围，在遮罩上露出白色水平毛刺 | 全机型 |
| [QA-08](#qa-08) | **P1** | Display HUD | 三个 Display 面板 `.fillMaxWidth().widthIn(max=...)` 顺序写反，横屏/平板上拉满全屏宽度 | 横屏 / 平板 / 折叠屏 |
| [QA-13](#qa-13) | **P1** | WebUI 安全 | `rosetta-ui` 自身防误停/防重部署保护失效（gVisor 缺 `/proc/1/cgroup`），允许停/删自己 | 全机型 |
| [QA-14](#qa-14) | **P1** | WebUI 镜像 | 本地镜像 `rosetta-phosh:trixie` 误判为 Docker Hub 镜像，每小时超时 500 并污染告警中心 | 全机型 |
| [QA-15](#qa-15) | **P1** | 底层稳定性 | `dockerd`（30,000）与 `runsc-sandbox`（各 15,000）持续泄漏 `BinderProxy`，长跑有崩进程风险 | 全机型 |
| [QA-17](#qa-17) | **P1** | 跨机型适配 | `Drawer.Footer`、`MobileFloatingFormActions` 折叠态及 `Sheet.Content` 忽略系统安全区，三键导航/大挖孔机型按钮被盖死 | 三键导航 / 大刘海 / 挖孔机型 |
| [QA-18](#qa-18) | **P1** | WebUI 导航 | 下滑隐藏移动端浮动底栏后跳转新页不会恢复底栏，导致用户失去全局导航入口 | 全机型 |
| [QA-19](#qa-19) | **P1** | WebUI 导航 | Android 返回手势不关闭 WebUI 抽屉/面板/弹窗，反而直接回退底层页面 | 全机型 |
| [QA-20](#qa-20) | **P1** | 跨机型适配 | 横屏/矮屏误入完整桌面壳致列表不足 1 行、底状态栏左缺口、活动中心盖底栏、悬浮顶栏盖状态栏与侧边栏 | 所有横屏手机 / 矮屏设备 |
| [QA-21](#qa-21) | **P1** | WebUI 浮层 | 「检查更新失败」Popover 左侧溢出屏外；`/containers`「查看」长下拉菜单向下压在底栏与手势条上 | 所有手机（窄屏更重） |
| [QA-22](#qa-22) | **P1** | WebUI 布局 | 「网络拓扑」画布左下全屏按钮与右下小地图被底部浮动导航栏遮挡 | 所有手机 |
| [QA-23](#qa-23) | **P1** | WebUI 布局 | 镜像详情「历史」页签手机端仍渲染 4 列桌面表，ID 折成 12 行且命令列右侧裁断 | 所有手机 |
| [QA-09](#qa-09) | **P2** | Display HUD | 悬浮球空闲贴边缩进 44% 撞击右侧返回手势热区；DPI `3.0×`/ExtraKeys `Win` 裁切；快捷键页签高度跳动 | 所有全面屏手势手机 |
| [QA-10](#qa-10) | **P2** | Display 客体 | Phosh 容器默认 UTC 时区（慢 8 小时），顶栏电池持续显示 `?` | 全机型 |
| [QA-24](#qa-24) | **P2** | WebUI 布局 | 数据卷详情「挂载点」竖排拆成三行、顶部 3 枚徽章纵向堆叠；备份页分裂按钮错位且工作区持续转圈 | 所有手机 |
| [QA-25](#qa-25) | **P2** | WebUI 布局 | 容器详情顶栏 `loc... / rosetta-de...` 过度截断；设置子页普遍存在冗余单主机环境选择器 | 所有手机 |
| [QA-26](#qa-26) | **P2** | WebUI 布局 | 新建项目（`/projects/new`）头部错位并多出孤立 `(+)` 按钮，编辑器状态栏显示 `模式: unavailable  Ln 1, 列 1` | 所有手机 |
| [QA-27](#qa-27) | **P2** | WebUI 交互 | 事件页开启筛选后搜索框压扁成 1 字宽；点选 4 项短筛选列表自动弹起全屏软键盘 | 所有手机（小屏更重） |
| [QA-28](#qa-28) | **P2** | WebUI 布局 | 全部 10+ 设置表单页悬浮保存 FAB 未改时仍常驻遮挡正文；诊断页统计行末尾残留孤立 `|` 分隔线 | 所有手机 |
| [QA-29](#qa-29) | **P2** | WebUI 指标 | 容器「指标」页系统 CPU 显示 ~173 天，用户/内核 CPU、缓存、RSS、网络 I/O 全为 0 | 全机型 |
| [QA-30](#qa-30) | **P2** | 跨机型适配 | 启动骨架屏存在 302 dp 固定宽行（320 dp/折叠外屏溢出）；启动失败胶囊在横屏矮屏缺最大高度约束；账户首选项主题描述被挤成 6 字窄竖条 | ≤360 dp 小屏 / 折叠屏 / 横屏 |
| [QA-31](#qa-31) | **P2** | 品牌边界 | 多处残留 Arcane 品牌与底层字串：Favicon 仍为紫色 Arcane 货轮、Display 暴露 `"Android Emulator OpenGL ES Translator"`、卷备份/Docker 设置/推送通知仍写 `Arcane` | 全机型 |
| [QA-32](#qa-32) | **P2** | 本地化 | Rosetta 自研界面硬编码英文；Arcane 中文语言包大面积错译/漏译（「环境」→「代理」、「进程」→「流程」、「镜像」→「图片」、「Manager/Agent」→「经理/客服」、原始 `_conditions_` 等） | 中文用户 |
| [QA-33](#qa-33) | **P2** | 宿主 CLI | `devtools docker --help` 末尾误报 `devtools: 内部解析异常`（退出码 2） | 宿主开发机 |

---

## 一、Display 全屏、横屏渲染与原生 Compose HUD

### <a id="qa-01"></a>[P0] QA-01：Phosh 底部导航条与 Android 全面屏手势冲突，上滑必进系统多任务；浅色应用底部露黑边

- **现象与复现**：
  1. 在 `rosetta-desktop` 打开 Console 或 Nautilus，Phosh 底部白条位于 `y = 2370..2400`，与系统全面屏上滑手势完全重合。
  2. 第一次底边上滑唤出 Android 透明系统栏（`BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE`），Phosh 完全收不到事件；第二次上滑直接退出 Rosetta 进入系统桌面/多任务（`com.miui.home`）。
  3. 浅色应用（如 Nautilus）下，`phosh-home` 虽被 CSS 设为透明，但仍保留约 `15 px` 独占底区透出 `phoc` 黑色背景，在白色界面最底形成黑边。
- **根因定位**：
  - `guest/graphics/assets/bin/asl-desktop-session:196-203` 仅将 `phosh-home` 背景改透明，未移除/避让底部独占区。
  - `app/src/main/java/com/github/rosetta/app/display/DisplayScreen.kt:113-136` 仅采集 `displayCutout`，未将底部 `mandatorySystemGestures`/`navigationBars` 传给客体或 HUD；Android 系统禁止应用排除底边手势热区。
- **建议修复方向**：
  - 将系统底部安全区纳入客体布局避让（或在 Phosh 下取消无效底部独占白条，避免黑边与诱导用户从最底边上滑），把 Overview 入口收敛至可控区域 / 双指手势 / HUD 一键「概览」。

### <a id="qa-02"></a>[P1] QA-02：Display 原生 HUD（快捷条、底部面板、虚拟鼠标）忽略系统底部手势与 3 键导航栏安全区

- **现象与复现**：
  - 竖屏与横屏下，`DisplayQuickBar`、`DisplayControlHub`、`DisplaySettingsSheet`、`DisplayShortcutsSheet` 与 `DisplayVirtualMousePod` 底部均只留 `14 dp` 距屏底，紧贴全面屏手势横条；在 **3 键虚拟导航栏机型（`inset-bottom = 48 dp`）** 上底部一行操作按钮将被系统导航栏遮挡。
- **根因定位**：
  - `app/src/main/java/com/github/rosetta/app/display/DisplayScreen.kt:130-136`：`safeInsets.bottom` 只取 `maxOf(cutoutInsets.bottom, imeBottomPx)`，遗漏 `WindowInsets.navigationBars` 与 `WindowInsets.mandatorySystemGestures`。
- **建议修复方向**：
  - 为 HUD 单独计算 `hudSafeInsets`，底部取 `maxOf(cutoutInsets.bottom, navOrGestureBottomPx, imeBottomPx)`，同时保持底层 KMS 全屏画布不变。

### <a id="qa-03"></a>[P1] QA-03：进入 Display 过渡期 Android 系统状态栏与 Phosh 顶栏重叠闪烁

- **现象与复现**：
  - 从浅色 Dashboard 点 `Open Display` 进入深色 Phosh 桌面时，Android 状态栏文字/图标与底部导航条会短暂叠在 Phosh 顶栏上，动画结束后才消失。
- **根因定位**：
  - `app/src/main/java/com/github/rosetta/app/MainActivity.kt:226-227` 在 `revealDisplay` 动画中段（`ENTER_MID_BARS_MS = 100 ms`）才调 `remote?.applyImmersiveBars()`。
- **建议修复方向**：
  - 在遮罩盖住 Dashboard 后的首帧即切入沉浸态（或先将系统栏隐去再淡出遮罩），消除系统条与客体顶栏同框重叠。

### <a id="qa-04"></a>[P1] QA-04：Phosh 顶栏下拉与 Android 通知栏冲突，点击顶栏无快速设置响应

- **现象与复现**：
  - 从屏幕顶边下拉必触发 Android 通知栏/控制中心；轻点 Phosh 顶栏中央（`(540, 35)`）无法展开 Phosh 快速设置。
- **根因定位**：
  - 屏幕最顶缘为 Android 沉浸态系统栏唤出热区；`asl-desktop-session:175-184` 启用 `PHOSH_DEBUG=fake-builtin` + `GMOBILE_DT_COMPATIBLES=xiaomi,joyeuse` 后顶栏热区紧贴顶边。
- **建议修复方向**：
  - 检查 Phosh 顶栏在挖孔避让下的有效触控高度与点击行为，避免依赖贴屏边缘下拉。

### <a id="qa-05"></a>[P0] QA-05：横屏进入 Display 时 KMS 首帧出现 4:1 压扁双影花屏，modeset 后残留双层标题栏

- **现象与复现**：
  1. 将手机横屏（`2400×1080`），在容器详情页点击 `Open Display`。
  2. 进入后的首帧画面（`B4_land_display.png`）严重畸变：Nautilus 被横向拉扁成 4:1，下方 25% 还叠加出现第二份缩小的 Nautilus 画面。
  3. 即使 `phoc` 完成 `1200×540 @ 2.0×` modeset，在后续画面（`B6`/`B7`）中 Phosh 顶栏下方仍残留**两层堆叠的 Nautilus 标题栏**（`🔍 Files ≡ < > Home` 重复出现两遍）。
- **根因定位**：
  - 客体先前处于竖屏 `1080×2400` 缓冲，横屏刚附着 `Surface` 时（`MainActivity` / `DisplayController` / `DisplayServer`）在 guest 完成横屏 KMS modeset 前即呈现了旧竖屏尺寸帧或 stride/视口错配；随后热切 `1080×2400 → 2400×1080` 触发 `phoc`/DRM 平面状态残影或重复绘制。
- **建议修复方向**：
  - 在宿主与 `DisplayServer` 侧校验呈帧缓冲尺寸与当前 `Surface` 方向/尺寸匹配后再解除进场遮罩（丢弃旧方向过时帧），并排查热切横竖屏时 `phoc`/DRM plane framebuffer 残留。

### <a id="qa-06"></a>[P0] QA-06：小屏或大字体下 `DisplayQuickBar` 最右侧「更多」按钮被裁出屏外，无法打开控制中心与设置

- **现象与复现**：
  - 在 `332 dp` 宽度 + `font_scale = 1.3` 实测中（`A4_narrow_display_quickbar.png`），`DisplayQuickBar` 仅显示前 5 枚按钮（`概览 / Esc / 键盘 / 右键 / 退出显示`），第 6 枚 **`更多`**（进入控制中心、设置、触控模式、快捷键的唯一入口）完全溢出右边缘，且右侧无任何滚动提示。
- **根因定位**：
  - `app/src/main/java/com/github/rosetta/app/display/controls/DisplayQuickBar.kt:48-169`：`QuickButton` 使用 `widthIn(min = 50.dp)` + `padding(horizontal = 8.dp)` + `10.5.sp`（随系统 `font_scale` 放大），6 枚按钮总宽超过 `332 dp` 时把最后的 `更多` 推出横向滚动视口外。
- **建议修复方向**：
  - 将「更多」固定在快捷条最右侧不随滚动移出（或 6 枚按钮按等宽 `weight(1f)` 紧凑自适应、并约束按钮内文字 `fontScale` 上限），保证任何手机与字号下「更多」与「退出显示」永远可见可点。

### <a id="qa-07"></a>[P1] QA-07：`elevatedSurface` 顶部高光描边超出圆角轮廓，露出白色直线毛刺

- **现象与复现**：
  - Control Hub、Shortcuts Sheet、Settings Sheet（竖屏/横屏、浅色/深色均复现）顶部左右圆角正上方各露出一截凸出轮廓外的白色 1 dp 横线；`DisplayQuickBar`、`DisplayVirtualMousePod`、`DisplayConnectionOverlay`、`DashboardNotificationDialog` 同样受影响。
- **根因定位**：
  - `app/src/main/java/com/github/rosetta/app/ui/theme/RosettaTheme.kt:317-326` 在未裁剪的 `drawWithContent` 中写死 `inset = 16.dp` 画顶部直线，但上述组件使用 `Shapes.xxl`（`20.dp`）或 `Shapes.xxxl`（`26.dp`），`16.dp < 圆角半径` 导致线条刺穿圆角外缘。
- **建议修复方向**：
  - 按 `shape` 裁剪高光绘制路径，或根据实际顶角半径动态计算 `inset`。

### <a id="qa-08"></a>[P1] QA-08：横屏/平板下三个 Display 底部面板 `.fillMaxWidth().widthIn(max = ...)` 顺序错误，拉满全屏宽度

- **现象与复现**：
  - 横屏（`872×392 dp`）下打开控制中心与设置面板（`B6`/`B7`），面板横向铺满约 `840 dp`（整屏宽），4 列功能磁贴与分段按钮被极度拉长失调。
- **根因定位**：
  - `DisplayControlHub.kt:79-80`、`:86-87`（`DisplaySettingsSheet.kt`）、`:144-145`（`DisplayShortcutsSheet.kt`）均写成 `.fillMaxWidth().widthIn(max = 440/520/460.dp)`。在 Compose 约束传递中，上游 `fillMaxWidth()` 已将 `minWidth` 钉死为父宽，后续 `widthIn(max=...)` 被完全忽略。
- **建议修复方向**：
  - 将三处修饰符顺序统一改为 `.widthIn(max = ...).fillMaxWidth()`。

### <a id="qa-09"></a>[P2] QA-09：悬浮球贴边冲突与 Display HUD 细节裁切/跳动

- **现象与复现**：
  1. **悬浮球贴边**：空闲 2.5 s 后滑出屏外 44%（`DisplayFloatingHandle.kt:56,126`），未加 `Modifier.systemGestureExclusion()`，点击/拖拽易误触发右侧返回手势。
  2. **设置 DPI 缩放行**：竖屏 `392 dp` 下 `3.0×` 右端被裁成 `3` 且无滚动渐隐（`DisplaySettingsSheet.kt:195-205`）。
  3. **ExtraKeysBar**：`Win` 键在 `Fn` 分隔线处硬截断为 `Wir`（`DisplayExtraKeysBar.kt:145-152`）。
  4. **快捷键面板**：切换 3 个页签时面板高度剧烈跳动；导航页 `↵` 符号字号偏小（`DisplayShortcutsSheet.kt`）。
- **建议修复方向**：
  - 为悬浮球添加 `systemGestureExclusion()` 并减小半隐藏幅度（如 25%）；DPI 预设改为自适应网格或加渐隐；ExtraKeysBar 增加右端渐隐；快捷键面板统一各页签最小高度并放大符号字号。

### <a id="qa-10"></a>[P2] QA-10：Phosh 容器默认 UTC 时区且顶栏电池持续显示 `?`

- **现象与复现**：
  - 宿主北京时间 `17:02`，客体 Phosh 顶栏显示 `09:02`；顶栏电池图标始终带问号。
- **根因定位**：
  - `tests/desktop/phosh/Dockerfile` 与容器默认启动未同步宿主 `TZ` 时区；容器无电池设备。
- **建议修复方向**：
  - 评估在容器运行时透传宿主时区环境变量 `TZ`；无电池设备状态在 Phosh 样式或文档中明确处理。

---

## 二、WebUI 主链路、服务端与引擎稳定性

### <a id="qa-11"></a>[P0] QA-11：容器详情「流程（Processes）」页签恒定失败（HTTP 400）

- **现象与复现**：
  - 进入任意运行中容器的「流程」页签，恒定报错 HTTP 400：`ps arguments "-o pid,user,etime,args" are not supported on android, only -ef`。
- **根因定位**：
  - `3rdparty/moby/daemon/top_android.go:22-25` 仅接受 `-ef`；`3rdparty/arcane/backend/internal/container/service.go:171-174, 1667-1672` 仅尝试两套 `-eo`/`-o` 参数，从未回退到 `-ef`。
- **建议修复方向**：
  - 在 `containerProcessesPsArgs` 回退列表末尾追加 `[]string{"-ef"}` 并核对前端列映射（或在 `moby/daemon/top_android.go` 扩展支持）。

### <a id="qa-12"></a>[P0] QA-12：`rosetta-desktop` 卡片 `...` 菜单空闲点击失灵、热区过小及偶发 500 排查结论

- **现象与根因（三层实证）**：
  1. **实机复现 —— 空闲驻留态点击 `...` 菜单不弹出**：验收初始停留在 `/containers` 时，连续 3 次精准点击卡片 `...`（`rosetta-desktop` ×2、`rosetta-ui` ×1），均只出现粉红 `:focus-visible` 圆框、菜单完全不弹出，且当时 `uiautomator` 仅见顶层 `WebView` 无子节点；切页往返后恢复。高度指向 `bits-ui` `DropdownMenu` 在触摸/焦点恢复竞态下打开瞬间即触发外部失焦关闭并将焦点归还 trigger。
  2. **实机复现 —— `...` 触发热区过小且紧贴整卡 `stretched-link`**：`row-actions-menu.svelte:12,25` 仅给 `size-7`（实机 `28×27 dp`，未加 `touch-hit`），周围紧贴整卡 `<a class="stretched-link" href="/containers/{id}?env=0">`（`universal-mobile-card.svelte:155,235` + 全局 `data-sveltekit-preload-data="hover"`），手指极易误触卡片链接。
  3. **偶发 WebUI 500 链路定位**：本次连续实测中 `rosetta-ui` 访问日志未出现 `status=500`（仅 `processes` 400），但日志与源码定位到三条真实 500 产生链路：
     - **`dockerd` 每小时稳定 500**：`rosetta-phosh:trixie` 每小时 3 次 × 30 s 超时请求 `/v1.57/distribution/docker.io/library/rosetta-phosh:trixie/json`，`dockerd` 日志稳定返回 `status=500`（QA-14）。
     - **误触卡片进入详情页遇瞬时错误渲染 500 页**：`RowActionsMenu` 打开本身不发 HTTP 请求，但误触周围 `stretched-link` 或点「查看」进入 `/containers/[id]` 时，`+page.ts:15-20` 对任何无 HTTP status 的中止/超时/断连异常均按 `fallbackStatus = 500`（`lib/utils/api.ts:85-108`）渲染 500 错误页。
     - **后台重复刷新风暴 + 调度租约丢失**：`routes/+layout.ts:81-91` 每次 30 s 后导航都会后台 `invalidate('app:root')` 并发重放 8～10 个接口，叠加 `rosetta-ui` 频繁日志 `Lease was lost for alarm` 与慢 SQL（>200 ms）及 `image-check` 阻塞时，`container/handler.go:165,176,349-350` 在 Docker 调用失败/超时时会直接返回 500。
- **建议修复方向**：
  - 为 `RowActionsMenu` 增加 `touch-hit`（≥44×44 dp）并阻止事件向 `stretched-link` 冒泡；修复 WebView 空闲/切页恢复后 `bits-ui` DropdownMenu 的焦点关闭竞态；消除 `+layout.ts` 重复并发请求风暴并先落地 QA-14 止住每小时 `dockerd` 500 阻塞。

### <a id="qa-13"></a>[P1] QA-13：`rosetta-ui` 自身防误停/防重部署保护失效

- **现象与复现**：
  - `rosetta-ui` 卡片 `...` 菜单中「停止」「重启」「编辑」「重新部署」「移除」全部可点，误触会直接杀死 Dashboard 自身。
- **根因定位**：
  - `3rdparty/arcane/backend/internal/container/service.go:1614,1649-1654` 依赖 `cgroup.CurrentContainerID()` 读 `/proc/1/cgroup`，但 gVisor 下无此文件（`dockerd` 亦有对应报错）。
- **建议修复方向**：
  - `ArcaneBootstrap` 启动 `rosetta-ui` 时注入明确环境变量/标签，在后端 `CurrentContainerID()` 增加环境变量回退识别，对自身容器禁用停止/编辑/重部署/移除。

### <a id="qa-14"></a>[P1] QA-14：本地构建镜像 `rosetta-phosh:trixie` 被误判为 Docker Hub 远程镜像

- **现象与复现**：
  - `rosetta-phosh:trixie` 在容器卡片与镜像详情持续报红「⚠️ 检查更新失败」，Dashboard「需要关注」累积 31+ 条告警，每小时触发 3 次 × 30 s `registry-1.docker.io` 超时与 `dockerd` 500。
- **根因定位**：
  - `3rdparty/arcane/backend/pkg/imageref/local.go:21-31` 中 `rosetta/ui:cecfa822fecd` 因带 `Descriptor.annotations["io.containerd.image.name"]` 命中本地判断；而 `rosetta-phosh:trixie` 无该 annotation 但 containerd 填充了 `RepoDigests: ["rosetta-phosh@sha256:abbce..."]`，落入远端分支被补全为 `docker.io/library/rosetta-phosh:trixie`。
- **建议修复方向**：
  - 修正 `imageref.IsLocalImage` 对无远端域名且无 `Identity.Pull` 的本地导入/构建镜像的判定，或在构建文档/Dockerfile 中默认使用 `localhost/` 前缀。

### <a id="qa-15"></a>[P1] QA-15：`dockerd` 与 `runsc-sandbox` 持续泄漏 `BinderProxy`

- **现象与复现**：
  - 真机连续运行 4 小时，`logcat` 持续上报警：`dockerd`（PID 18942）达 `30000` 个 live BinderProxy（~7,500/小时），两容器 `runsc-sandbox`（PID 19006、19253）各达 `15000` 个（~3,750/小时）。长跑存在触及 Android BinderProxy 上限被强杀风险。
- **根因定位**：
  - 高频跨进程 AIDL/Binder 路径存在未解绑/未释放的 BinderProxy 或 JNI 引用泄漏（需排查 `framework/worker/` 与 `runtime/core/` 周期性跨进程调用）。
- **建议修复方向**：
  - 采样统计增长最快的 Binder 接口类型，修复未释放的代理/回调引用并在长稳测试中加 Proxy 数回归校验。

---

## 三、跨机型尺寸 / 字号 / 横竖屏 / 导航模式适配缺陷

> 本节问题在默认 `392×872 dp` 竖屏 + 全面屏手势 + `font_scale=1.0` 机型上容易漏检，但在小屏手机、折叠屏、大字号、横屏或 3 键导航机型上会直接破坏可用性。

### <a id="qa-16"></a>[P0] QA-16：密度/字号/折叠变化后 WebView 沿用旧 DPI 整页右裁切 + 状态栏变浅粉底白字几乎不可见

- **现象与复现**：
  1. 模拟 `wm density 520`（`332 dp` 宽）+ `font_scale 1.3`（对应折叠屏外屏、调整系统显示/字体大小）：`/containers`（`A1`）与 `/containers/[id]`（`A3`）整个 WebView 保持旧 DPI 比例向右溢出裁切，卡片右侧 `...` 菜单、顶栏 `...`、`查看`、`Shell` 页签全部被切出屏幕外，底部浮动导航栏完全不可见。
  2. 密度变更重建 `MainActivity`（`A3`）或退出 Display / 旋转横屏（`B1`/`B2`/`B3`）后，浅色 Dashboard 下的 Android 状态栏文字与图标变为**白色叠在浅粉底上**，几乎完全看不清。
- **根因定位**：
  - `app/src/main/AndroidManifest.xml:20` 的 `configChanges` 缺少 `density|fontScale`，变更会重建 `MainActivity`。
  - `app/src/main/java/com/github/rosetta/app/dashboard/DashboardBrowser.kt:151-159` 在 `attachActivity` 复用进程级 `WebView` 时，**仅当 `nightMode != lastUiNightMode` 才调用 `current.dispatchConfigurationChanged(config)`**，完全忽略 `densityDpi`、`fontScale`、`orientation` 等变更。
  - `app/src/main/java/com/github/rosetta/app/MainActivity.kt:74-75` 写死 `SystemBarStyle.dark(Color.TRANSPARENT)`，重建或切换焦点的时机覆盖了 `DashboardScreen.updateBars(host.pageDark)` 的浅色状态栏设置。
- **建议修复方向**：
  - 比较并转发完整 `Configuration` 差异（`densityDpi`/`fontScale`/`uiMode`/`orientation`/`screenWidthDp`）到复用的 `WebView`（必要时触发 viewport 重算或重建视图）；在 `MainActivity.onCreate` 按当前主题初始化 `SystemBarStyle` 并在 `onWindowFocusChanged`/`onConfigurationChanged` 与退出 Display 完成后重新同步 `updateBars(host.pageDark)`。

### <a id="qa-17"></a>[P1] QA-17：底部抽屉、折叠态 FAB 与侧边 Sheet 忽略系统安全区（3 键导航与大挖孔机型按钮被遮挡）

- **现象与复现（实机边界 + 代码确认）**：
  1. **全部 `ResponsiveDialog` 底部抽屉**（`拉取镜像`、`创建数据卷`、`创建网络` 等）：实测 `取消`/`拉取`/`创建` 按钮底边距物理屏底仅 `41 px`（`15 dp`），在 **3 键虚拟导航栏机型（`inset-bottom = 48 dp`）** 上会被系统导航栏完全压住无法点击。
  2. **全部设置页悬浮保存 FAB**：滚动收起底部导航栏后，FAB 落到 `bottom: 1rem`（`33_sys_connectivity.png`），在 3 键机型上同样钻进系统导航栏下方。
  3. **侧边 `Sheet.Content`**：在平板/横屏（`>= 600 dp`）下紧贴屏幕四边，右上角关闭按钮位于 `top: 16px; right: 16px`，直接被状态栏与挖孔/圆角遮挡。
- **根因定位**：
  - `3rdparty/arcane/frontend/src/lib/components/ui/drawer/drawer-footer.svelte:14` 写死 `p-4`，漏掉 `--rosetta-sheet-bottom`（而 `mobile-nav-sheet.svelte:135` 使用了 `pb-(--rosetta-sheet-bottom)`）。
  - `3rdparty/arcane/frontend/src/lib/components/form/mobile-floating-form-actions.svelte:23`：`navigation.visible == false` 时写死 `1rem` 未加 `--rosetta-inset-bottom`。
  - `3rdparty/arcane/frontend/src/lib/components/ui/sheet/sheet-content.svelte:12-14, 52-57` 未叠加 `--rosetta-inset-{top,bottom,left,right}`；同时 `responsive-dialog.svelte:142` 与 `mobile-nav-sheet.svelte:88` 使用 `85vh` 而非 `85dvh`，键盘弹起时易超视口。
- **建议修复方向**：
  - 统一在 `drawer-footer.svelte` 应用 `pb-(--rosetta-sheet-bottom)`、在 `mobile-floating-form-actions.svelte` 应用 `calc(var(--rosetta-inset-bottom, 0px) + 1rem)`、在 `sheet-content.svelte` 为顶/底/侧边距与关闭按钮接入 `--rosetta-inset-*`，并将抽屉最大高度统一改为 `dvh` 减去 `--rosetta-inset-top`。

### <a id="qa-18"></a>[P1] QA-18：移动端向下滚动隐藏浮动底栏后，路由跳转不会恢复底栏

- **现象与复现**：
  - 在 `/system` 向下滚动（触发底栏自动隐藏），再点击底部卡片进入 `S3 存储位置`、`连接` 或 `诊断`（`31`/`33`/`34`），进入新页面后底部浮动导航栏**仍保持隐藏**，页面底端文字直撞系统手势横条，用户找不到导航入口（必须手动向上滑一下页面才会重现）。
- **根因定位**：
  - `3rdparty/arcane/frontend/src/lib/components/mobile-nav/mobile-nav.svelte:60-83` 仅在打开菜单或卸载时置 `navigation.visible = true`，未在 SvelteKit `afterNavigate` 时恢复底栏可见并重置 `gestures`。
- **建议修复方向**：
  - 在 `(app)/+layout.svelte` 或 `mobile-nav.svelte` 的 `afterNavigate` 中强制重置 `navigation.visible = true` 并重置滚动隐藏状态。

### <a id="qa-19"></a>[P1] QA-19：Android 返回手势不会关闭 WebUI 抽屉/面板/弹窗，反而直接回退底层页面

- **现象与复现**：
  - 打开活动中心抽屉、移动端导航面板或任意对话框后，触发 Android 返回手势，弹层不关闭而底层路由退回上一页，弹层继续悬空覆盖在新页面上。
- **根因定位**：
  - `app/src/main/java/com/github/rosetta/app/dashboard/DashboardScreen.kt:85` 无条件将 `BackHandler` 绑定至 `host::goBack`（`WebView.goBack()`）。
- **建议修复方向**：
  - 通过 `DashboardBridge` 实现 `handleBack` 协作：先尝试在 WebUI 关闭最顶层打开的弹出层（发送 `Escape` 或检测打开态），未消费时再调用 `WebView.goBack()`。

### <a id="qa-20"></a>[P1] QA-20：横屏/矮屏下桌面壳严重挤占且 4 处区域视觉错位/越界

- **现象与复现（实机横屏 `872×392 dp` 全部实拍确认）**：
  1. **内容区被压成不到 1 行**：`B1_land_containers.png` 中侧边栏（288 px）+ 顶标题 + 两行搜索/筛选栏 + 底部状态栏占去 83% 高度，容器表格可视区仅剩 ~65 dp（连第 2 行 `rosetta-desktop` 都看不见）；`B2_land_detail.png` 中 `Open Display` 按钮被挤出首屏。
  2. **底部 `EngineStatusBar` 左侧断裂缺口**：`B1`/`B2`/`B3` 左下角状态栏背景在左侧挖孔安全区处戛然而止，露出一条突兀空白，且左侧文字双重缩进。
  3. **活动中心浮层上下双越界**：`B1c_land_activity_tray.png` 中弹出面板上顶状态栏、下压 `EngineStatusBar` 与系统手势条，最后一条记录被手势黑条拦腰盖住。
  4. **详情页滚动悬浮头压住侧边栏与状态栏**：`B3_land_detail_scrolled.png` 中悬浮气泡骑跨在左边框线、侧边栏上方以及顶部状态栏位置。
  5. **侧边栏顶部 `Rosetta` Logo 浅色模式发白近乎不可见**（`B1`），且表格最右侧 `...` 浮起成超大白色胶囊遮挡滚动条（`B1b`）。
- **根因定位**：
  - `is-mobile.svelte.ts:5` 仅判断 `max-width: 599px`，未考虑 `max-height`（手机横屏宽 872 dp 但高仅 392 dp）；且宽侧边栏在 840+ dp 默认展开。
  - `(app)/+layout.svelte:150` 已在外层容器加 `pl-(--rosetta-inset-left)`，而 `engine-status-bar.svelte:62` 再次加 `padding-left: var(--rosetta-inset-left)`，导致双重缩进并截断底栏背景。
  - `activity-center.svelte:80` 使用 `100vh - 2rem` 未扣除状态栏、底状态栏与 `--rosetta-inset-bottom`；`tabbed-page-layout.svelte:88` 悬浮头写死 `fixed top-4` 忽略 `--rosetta-inset-top` 与侧边栏左偏移。
- **建议修复方向**：
  - 对矮屏横屏（如 `height < 500px`）默认折叠侧边栏为窄图标栏或紧凑顶栏，缩短表头垂直占用；去掉外层对 `EngineStatusBar` 的左裁剪使其背景通栏、仅内部内容避让挖孔；修正活动中心与 `tabbed-page-layout` 悬浮头的安全区与视口边界。

### <a id="qa-21"></a>[P1] QA-21：「检查更新失败」Popover 左溢出屏外；`/containers`「查看」菜单向下压住底栏与手势条

- **现象与复现**：
  - 点击 `rosetta-desktop` 的「检查更新失败」，浮层左半边溢出屏幕左外侧（`61_update_failed_tap.png`）。
  - 点击 `/containers` 的「查看」，长下拉菜单一路覆盖底栏与系统手势条（`39_containers_view.png`）。
- **根因定位**：
  - `update-status-popover.svelte:25,44-52` + `popover-content.svelte:45` 使用 `side="right"` + `w-72`/`max-w-80`，缺移动端视口宽度上限与 `collisionPadding`。
  - `dropdown-menu-content.svelte:25` 仅用 `max-h-(--bits-dropdown-menu-content-available-height)`，未为底栏与 `--rosetta-inset-bottom` 设置底部避让。
- **建议修复方向**：
  - Popover 在移动端改用 `side="bottom"`（或 `.mobile-centered-popover`）并加 `max-w-[calc(100vw-1rem)]` + `collisionPadding`；DropdownMenu 限制最大高度并预留底部浮动导航栏 + `--rosetta-inset-bottom` 空间。

### <a id="qa-22"></a>[P1] QA-22：「网络拓扑」画布左下全屏按钮与右下小地图被底部浮动导航栏遮挡

- **现象与复现**：
  - `/networks/topology`（`51_topology.png`）底部画布控制栏与 Minimap 落入浮动导航栏正下方，无法点击。
- **根因定位**：
  - `3rdparty/arcane/frontend/src/routes/(app)/networks/topology/+page.svelte` 画布未扣除移动端 `--mobile-floating-nav-offset` 高度。
- **建议修复方向**：
  - 移动端为拓扑画布底部预留底栏高度或抬高画布控件与 Minimap 的 `bottom` 偏移。

---

## 四、WebUI 各子页布局、渲染与交互缺陷

### <a id="qa-23"></a>[P1] QA-23：镜像详情「历史（History）」页签手机端渲染 4 列桌面表，严重折行并右侧截断

- **现象与复现**：
  - 打开 `rosetta-phosh:trixie` 镜像详情 →「历史」（`02_image_history.png`），整页塞进 4 列桌面表格（`ID | 已创建 | 大小 | 命令`），`ID` 折成 12 行每行 6 字符，右侧 `命令` 列 `sleep infinity` 被裁成 `sleep :\nnity`，完全不可阅读。
- **根因定位**：
  - 镜像历史表格组件在移动端未切换到卡片列表或可横向滚动容器，且未缩短显示 digest 前 12 位。
- **建议修复方向**：
  - 移动端将镜像分层历史改为堆叠卡片（显示短 ID、大小、时间与可换行/横滑命令块），桌面端也默认折叠长 digest 并提供一键复制。

### <a id="qa-24"></a>[P2] QA-24：数据卷详情排版错乱、分裂按钮错位及工作区持续加载

- **现象与复现**：
  1. 概览页（`74_volume_detail.png`）：「挂载点」标签被长路径挤成竖排 3 行（`挂\n载\n点`）；顶栏 `loc... / rosetta-u...` 截断严重，3 枚徽章（`使用中`/`local`/`local`）垂直排成一列拉长顶栏。
  2. 备份页（`07_volume_backups.png`）：`+ 创建备份 | ▼` 分裂按钮左右高度与底边框错位；空列表分页显示 `1-0`，空状态被底栏半截遮挡。
  3. 工作区页（`06_volume_workspace.png`）：打开卷文件浏览持续转圈（需核查离线/无 `tools` 辅助镜像时的报错回显而非无限 loading）。
- **建议修复方向**：
  - 修复挂载点标签 `shrink-0 whitespace-nowrap` 与徽章行 `flex-wrap`；对齐分裂按钮容器高度与边框；修正空表 `1-0` 文案并为工作区加载增加超时/错误反馈。

### <a id="qa-25"></a>[P2] QA-25：容器详情顶栏名称过度截断；设置子页冗余显示单主机环境选择器

- **现象与复现**：
  - 容器详情顶栏（`04` 等）把名称截成 `loc... / rosetta-de...`；全部 8 个设置子页（`15`–`22`）顶部都渲染 `应用设置 [localhost ▼]` 下拉框，在单主机 Rosetta 中完全多余。
- **根因定位**：
  - `containers/[containerId]/+page.svelte:607-615` 固定渲染 `EnvironmentDestinationSelect` 且 `<h1>` 限宽 `max-w-40`；设置页未对单环境隐藏环境切换器。
- **建议修复方向**：
  - 单宿主本地环境下隐藏冗余的 `localhost /` 前缀与 `应用设置` 环境选择器，释放移动端顶栏空间。

### <a id="qa-26"></a>[P2] QA-26：新建项目（`/projects/new`）移动端头部排版错位且编辑器状态栏异常

- **现象与复现**：
  - 打开 `/projects/new`（`10_projects_new.png`）：`loc... /` 孤立在左上，`我的新项目` 居中偏右，下方多出一枚孤立未对齐的 `(+)` 图标；底部 CodeMirror 状态栏显示 `模式: unavailable  Ln 1, 列 1`，且长 YAML 行紧贴右边界。
- **建议修复方向**：
  - 单宿主下隐藏 `loc... /`，将项目名与添加按钮收入同一对齐行；本地化 `Ln` 并在无 schema 校验时隐藏/弱化 `模式: unavailable`。

### <a id="qa-27"></a>[P2] QA-27：事件页筛选激活后搜索框压扁成 1 字宽；短筛选菜单自动弹起全屏软键盘

- **现象与复现**：
  - `/events` 点开仅 4 项的「严重程度」筛选自动弹起全屏软键盘遮挡选项（`66b`）；选中筛选出现「重置」按钮后，左侧搜索框被压成 `Q 搜` 仅 1 汉字宽（`66c`）。
- **建议修复方向**：
  - 移动端或枚举项 ≤ 8 时禁止筛选弹窗搜索框自动聚焦；工具栏在窄屏允许筛选/重置换行，保留搜索框最小宽度。

### <a id="qa-28"></a>[P2] QA-28：全部设置表单页悬浮保存 FAB 常驻遮挡正文；诊断页统计行残留孤立分隔线

- **现象与复现**：
  - `/settings/*` 全部 9 个子页及 `/system/authentication`、`/system/connectivity` 未做任何修改时，灰态悬浮保存圆按钮仍始终挡住右下角正文/输入框（`15`–`22`, `27`, `33`, `45`）。
  - `/system/diagnostics`（`34`）顶部统计行在第 1 行末尾留下孤立竖线 `|` 后换行显示 `5h 14m 运行时间`。
- **建议修复方向**：
  - `MobileFloatingFormActions` 仅在 `hasChanges === true` 时显示；清理诊断页换行后的孤立分隔符。

### <a id="qa-29"></a>[P2] QA-29：容器「指标（Metrics）」页系统 CPU 时间异常且多项细分为 0

- **现象与复现**：
  - `rosetta-desktop` 指标页显示 `系统: 14972982.93s`（~173 天），用户/内核 CPU、缓存、RSS、网络 I/O 均为 `0`。
- **根因定位**：
  - 实测 `/v1.57/containers/rosetta-desktop/stats?stream=false` 返回宿主全核累计纳秒 `system_cpu_usage = 14986387719789160`，且 `usage_in_usermode`/`usage_in_kernelmode`/`memory_stats.stats.*` 均上报为 `0`。
- **建议修复方向**：
  - 核查引擎 `docker stats` 采集口径，对 Android/gVisor 不支持的细分项在前端隐藏或标记不可用。

### <a id="qa-30"></a>[P2] QA-30：启动骨架屏/失败胶囊与账户首选项在窄屏/横屏下存在挤压与溢出风险

- **现象与复现（实机 + 静态代码审计）**：
  1. `app/src/main/java/com/github/rosetta/app/dashboard/launch/DashboardSkeleton.kt:269, 306-313, 376-378`：头部按钮行固定 215 dp、工具栏固定 245 dp、卡片行固定 302 dp，在 `320 dp` 小屏或折叠屏外屏下会横向溢出或裁切标题。
  2. `app/src/main/java/com/github/rosetta/app/dashboard/launch/DashboardStatusCapsule.kt:628`：失败态展开高度未以窗口可用高度封顶，横屏矮屏（`392 dp`）下可能顶出屏幕上方。
  3. `/account` 首选项页（`36`/`37`）：顶部「主题」描述文字与右侧 `浅色 | 深色 | 系统` 并排，描述被挤成 6 字窄竖条；「背景图片」仅桌面侧边栏模式生效，移动端选择无反馈却未提示。
- **建议修复方向**：
  - 骨架屏内部固定宽度改用权重/相对比例；失败胶囊增加基于可用窗口高度的动态 `heightIn(max=...)`；账户首选项在移动端将主题分段控件改为换行全宽布局，并明确标注背景图仅宽屏生效或同步适配移动端。

---

## 五、品牌边界、本地化与宿主工具

### <a id="qa-31"></a>[P2] QA-31：多处残留 Arcane 品牌与底层字串

- **实机复现清单**：
  1. **系统 → 品牌外观（`32_sys_branding.png`）**：网站图标（`/api/app/images/favicon`）仍是紫色 **Arcane 字母 A + 货轮 Logo**。
  2. **容器详情 Display 卡片（`04`, `75`）**：直接展示 `Android Emulator OpenGL ES Translator (Adreno (TM) 619)`（来自 `3rdparty/gfxstream/host/gl/glestranslator/common/gles_context.cpp:2083` 经 `DashboardBridge.kt:356` 透传），在真实手机上暴露 “Android Emulator”。
  3. **数据卷 → 备份（`07_volume_backups.png`）**：警告框写着 `"No volume is mounted at /backups in the Arcane container..."`。
  4. **设置 → Docker 设置（`22_set_docker.png`）**：写着 `"用于拉取 Arcane 工具辅助镜像的 Registry"`（`ghcr.io/getarcaneapp/tools:latest`）及 `"检查 Arcane 镜像是否有更新版本"`。
  5. **系统 → 通知（`28_sys_notifications.png`）**：写着 `"让用户在 Arcane 移动应用中接收原生推送通知... apns.getarcane.app 和苹果的服务器"`（在 Rosetta Android 端无意义且暴露 Arcane/iOS 通道）。
- **建议修复方向**：
  - 替换内置 favicon 为 Rosetta 图标；提取并只展示物理 GPU 型号（如 `Adreno (TM) 619`）；清理或隐藏单机 Android 端不适用的 Arcane 移动推送/工具镜像/备份容器提示文案。

### <a id="qa-32"></a>[P2] QA-32：Rosetta 自研界面硬编码英文 + Arcane 中文语言包大面积错译/漏译

- **实机复现清单**：
  1. **Rosetta 自研扩展硬编码英文**：容器详情 Display 卡片（`Display` / `Active` / `Ready · Idle` / `Starting` / `Open Display` / `Hardware-accelerated display worker ready`）、卡片/详情 `...` 菜单的 `Display`、创建/编辑容器页（`Rosetta Runtime` / `Graphical Display (Wayland)` / `Audio Output (PulseAudio)` 等）。
  2. **Arcane 中文严重错译（`3rdparty/arcane/frontend/messages/zh-CN.json`）**：
     - `Environment` / `Env` 全局错译为 **「代理 / 代理人」**（容器详情「配置」页签写成「代理」、筛选/排序/表格列头写成「代理」、设置页多处写成「此代理」）。
     - `Processes` 错译为 **「流程」**（应为「进程」）。
     - `Image(s)` 在安全页与通知页错译为 **「图片」**（`尚未扫描任何图片`、`为每张图片的发布说明添加链接`）。
     - `Manager / Agent` 在系统连接页（`33`）错译为 **「经理总是最后进行升级，在所有客服完成升级之后」**。
     - `Signal` 错译为 **「信号」**；`Backdrop & Effects` 错译为 **「背景与影响」**；`Registry` 同页混用「注册机构 / Registry / 容器注册表」。
  3. **漏译英文与格式瑕疵**：`Groups` / `创建 Group`、`Webhooks`、`Schedules`、`Show Swarm Task Hostnames`、`Container default`、`error_generic: "Unable to complete this request"`、超时页整段英文描述与标签芯片及原始 Markdown **`取决于_conditions_`**、`创建 容器` / `创建 数据卷` / `创建 网络` 多余空格。
- **建议修复方向**：
  - Rosetta 自定义文案全部接入 Paraglide i18n（`en`/`zh-CN`/`zh-TW`）；集中校对修复 `zh-CN.json`（及 `zh-TW.json`）上述高频术语与漏译条目。

### <a id="qa-33"></a>[P2] QA-33：`devtools docker --help` 末尾误报内部解析异常

- **现象与复现**：
  - 执行 `./bazel-bin/devtools/cli/devtools docker --help` 正常打印帮助后，末尾输出 `devtools: 内部解析异常` 并返回退出码 `2`。
- **建议修复方向**：
  - 检查 `devtools/cli/` 顶层异常捕获逻辑，放行 `--help` 正常退出（退出码 `0`）。
