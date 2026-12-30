# 输入设备、外接屏投屏与全面屏适配

[文档目录](../../README.md) · [显示与图形总体架构](architecture.md) · [桌面集成与代理](desktop-integration.md) · [App 与启动架构](../../architecture/app-ui.md) · [桌面实测](../../results/desktop.md)

> 对应代码：`runtime/graphics/kotlin/client/` · `runtime/graphics/rust/client/` · `runtime/graphics/rust/server/` · `app/graphics/` · `contracts/abi/rust/input/` · `runtime/sentry/go/pkg/sentry/extensions/vinput/`

**ASL 通过 7 个标准 Linux `evdev` 虚拟输入设备（`/dev/input/event0..6`）将手机触控、键盘、鼠标、压感手写笔、数位板与虚拟触控板零修改接入容器内的 `libinput`。** 插入外接显示器时，前台客户端保持单输出虚拟 KMS 并自动将手机转为纯黑 OLED 触控板或压感数位板伴侣；本机屏则由 `DisplayEdgeTracker` 统一管理挖孔避让、系统手势防误触与旋转衔接。

---

## 1. 7 节点 `evdev` 输入栈与零 JNI 热路径

前台客户端 `DisplayActivity` 保留 `GameActivity` 4.4.2 内置事件通道（`OnCapturedPointerListener`/`OnGenericMotionListener`/`OnTouchListener`，追加 `mSurfaceView.setOnHoverListener` 与按 `deviceId` 缓存的 `AXIS_DISTANCE`/`SOURCE_TOUCHPAD` `MotionRange`），所有触控、手写笔、悬停与捕获指针均经独立 Rust `ALooper` FIFO 直接通过 `SOCK_SEQPACKET` 投递至宿主 `InputHub`，热路径零 JNI/Binder 往返。Sentry `vinput` 支持每包 255 事件（6124 B + `MSG_TRUNC` 检测）、每设备 4096 事件环（溢出注 `SYN_DROPPED` 防 240 Hz 笔迹丢帧）；`translateEventTime` 将宿主单调时间戳平移至客体 `CLOCK_MONOTONIC`/`CLOCK_REALTIME`（最大滞后 **100 ms** 且逐句柄保单调），消除 `libinput` 时钟漂移告警：

| 节点 | 设备名 | 类型与坐标契约 |
|---|---|---|
| `/dev/input/event0`（`13:64`） | `asl-touchscreen` | 10 点多点触控（`0..65535` 归一化，`INPUT_PROP_DIRECT`），物理毫米分辨率动态同步 |
| `/dev/input/event1`（`13:65`） | `asl-keyboard` | 标准 Linux 全键盘（硬件键盘、软键盘按键与远控组合键） |
| `/dev/input/event2`（`13:66`） | `asl-mouse` | 相对位移鼠标与高精度滚轮，服务触控板/外设鼠标/捕获鼠标、捕获物理触控板按键（clickfinger 映射）与 `MMB` 笔拖 |
| `/dev/input/event3`（`13:67`） | `asl-tablet` | 绝对坐标指针（`ABS_X`/`Y` `0..65535`），服务本机触控指针模式 |
| `/dev/input/event4`（`13:68`） | `asl-stylus` | 本机直触压感手写笔（product **`0x0014`**，`INPUT_PROP_DIRECT` + `ID_INPUT_TABLET=1`）：`BTN_TOOL_PEN/RUBBER/TOUCH/STYLUS/STYLUS2`、4096 级压感（`0..4095`）、`ABS_TILT_X/Y`（`-90..90, res=57`）、`ABS_DISTANCE`（`0..255`），启动预填**非零 `resolution`** 满足 `libinput` 校验 |
| `/dev/input/event5`（`13:69`） | `asl-graphics-tablet` | 外接伴侣数位板（product **`0x0015`**，`INPUT_PROP_POINTER` + `ID_INPUT_TABLET=1`）：同上完整压感、倾角与笔键，支持比例锁定、有效区缩放与左手 180° 翻转 |
| `/dev/input/event6`（`13:70`） | `asl-touchpad` | 虚拟触控板（product **`0x0016`**，仅 `INPUT_PROP_POINTER` + `ID_INPUT_TOUCHPAD=1`，**无 `BTN_LEFT`/`INPUT_PROP_BUTTONPAD` 底部按钮死区**）：10 槽 MT-B 固定各向同性 `[0, 40000]`（`400×400 mm`，`resolution = 100 units/mm`），居中映射至 `(200, 200)` 并钳位 `[35, 365] mm` 避开 32 mm 边缘掌托区，互斥 `BTN_TOOL_FINGER..QUINTTAP(0x148)`，首指镜像 `ABS_X/Y`，与 `event0/4/5` 不共用 `LIBINPUT_DEVICE_GROUP` |

- **取消与多模式**：被系统取消的触点先标 `MT_TOOL_PALM` 再抬起（API 33+ 识别逐指 `FLAG_CANCELED = 0x20`），使 `libinput` 发出 `wl_touch.cancel` 而非误点击。本机支持直触（默认）、触控板与触控指针三模式，以及 1.0×–4.0× 缩放平移；`InputHub` 逐设备缓存 `GeometryPacket`（`vinput` 的 `UpdateDeviceGeometry` 显式忽略 `event6`），外接投屏不污染手机屏尺寸。
- **`GameTextInput` 中文/Emoji IME**：软键盘文本变化即时唤醒 `ALooper`，按文本 `diff` 转为预编辑、替换、提交、退格或回车经 `AgentBridge` 送达客体，并区分硬/软 sentinel 重置避免重复。

---

## 2. 外接屏投屏、OLED 伴侣与输入捕获

### 单输出 `Presentation` 投屏与分辨率预设

`ExternalDisplayPolicy` 按「真硬件 > 模拟 `Overlay` > 横屏 > 高刷 > 大分辨率」选屏，排除 `scrcpy*` 与折叠屏内置副屏（`DISPLAY_CATEGORY_BUILT_IN_DISPLAYS`）。

- **默认不抢屏**：默认 `ext_display_auto_project = false`，插线且有活跃图形容器时仅在顶部弹出引导条（`DisplayExternalBanner`，支持一键投屏、设置与关闭）；启用自动投屏后后台记 `PENDING_AUTO`，回前台自动切入。
- **桌面协作策略**：默认 `AUTO` 零反射检测 4 项桌面模式信号（`UI_MODE_TYPE_DESK`、`FEATURE_PC`、非默认屏、多窗口）自动退让系统桌面，可切换 `FORCE_PRESENTATION` 或 `NATIVE_DESKTOP`。
- **6 档分辨率预设**：`AUTO（>1080p → 1080p Fit）`、`1080p Fit`、`1440p Fit`、`720p Fit`、`原生 1×`、`原生 2× HiDPI`。Fit 模式优先匹配 `≥ 59 Hz` 物理模式规避扩展坞 `4K@30Hz` 陷阱，运行期经 `configureDisplay` 热切换，不拆毁 `Presentation`。

### 纯黑 OLED 虚拟触控板与压感数位板伴侣

投屏期间手机端自动切入纯黑 `#000000` 零拦截伴侣画布（互斥隐藏悬浮球/虚拟鼠标/缩放胶囊，清零客体 `safeArea` 并抑制软键盘视口抬升）：

- **直通 `libinput` 虚拟触控板（`asl-touchpad`）**：`TouchpadEmitter` 按真实 `(xdpi, ydpi)` 将触点居中映射到 `event6` 固定 `400×400 mm` 表面（`[35, 365] mm` 有效区），原生获得 Wayland 捏合缩放、惯性滚动、三指中键与三/四指工作区手势；速度与自然滚动直接由 Linux 桌面设置控制。共享 10 槽 **`MtSlotTracker`** 按 `(TouchpadSource, pointer_id)` 隔离手机伴侣与捕获物理触控板，进入伴侣模式或切换源时自动清状态并解除 `one_shot_right_click` 与 `virtual_drag_locked`。
- **压感手写笔与伴侣数位板**：`StylusEngine` 换算球坐标倾角并以严格两帧切换笔/橡皮，支持 Android 14+ 标准尾键 `AKEYCODE_STYLUS_BUTTON_TAIL` (311) 与 ColorOS/OxygenOS 笔身双击广播（`DOUBLE_CLICK` 权限声明在 `runtime/graphics/kotlin/client/src/main/AndroidManifest.xml`，后台校验 `RESUMED` 防误切），全程绕过 `EdgeGuard`；`StylusPalmGuard` 提供 60 ms `proximity-out` 去抖与 300 ms 提笔防误触冷却（**双指落下立即 breakout**）。
- **ExpressKeys 与 OLED 防烧屏**：竖屏停靠顶栏、宽横屏（`≥ 640 dp`）切为 `56 dp` 可左右镜像侧边栏（`systemGestureExclusion ≤ 200 dp`），提供 `MMB` 笔拖、鼠标锁定、OLED 调暗、键盘、设置与退出投屏；`OledDimWakeBox` 调暗时仅拦截边缘条唤醒，中央触控/绘图区始终零拦截。App 侧 Compose 控件详见[App 与启动架构 — 外接屏投屏引导与 OLED 伴侣界面](../../architecture/app-ui.md#外接屏投屏引导与-oled-伴侣界面appgraphics)。

### Pointer Capture 与 API 36.1 键盘捕获

- **外设鼠标与物理触控板**：`DisplayActivity.requestPointerCapture` 设 **300 ms 超时回退**；捕获态外设鼠标排空 `0..historySize` 历史采样保住 500–1000 Hz 高回报率；捕获态物理触控板（`SOURCE_TOUCHPAD && !SOURCE_MOUSE_RELATIVE`）按缓存 `MotionRange`（保留缺失 `resolution` 与负 `min` 回退）经 `TouchpadEmitter` 映射至 `event6` 保留完整多指手势，物理 clickpad 按键经 `event2` 做 1/2/3 指 clickfinger 映射并透传独立中/右键。
- **系统快捷键直通**：Android API 36.1+（`BAKLAVA_1`）外接投屏活跃期自动开启 `Window.setKeyboardCaptureEnabled(true)`，将 `Alt+Tab` / `Meta` 原生直通 Linux 桌面；暂停、退出或拔线时自动恢复亮度并释放全部捕获状态。

---

## 3. 全面屏：挖孔、系统手势与旋转

**本机屏默认以纯黑挖孔边距避开前置摄像头，既避免桌面面板落入挖孔下，也防止 Android 系统边缘手势误传给客体**（外接伴侣模式自动释放挖孔区供触控/绘图）。几何由前台 `DisplayEdgeTracker` 唯一计算并分发：

```mermaid
flowchart LR
    Insets["DisplayActivity.windowEdges + displaySurface"] --> Tracker["DisplayEdgeTracker（主线程合帧配对）"]
    Tracker -->|"Surface 边距（避开挖孔）"| SV["SurfaceView 布局（纯黑衬底）"]
    Tracker -->|"SurfaceEdges（挖孔 + 28–32 dp 手势带）"| Guard["libasl.graphics.client.so · EdgeGuard"]
    Tracker -->|"updateSafeArea（铺满时为物理挖孔）"| Bridge["GraphicsService → AgentBridge（SafeArea）"]
    Bridge --> Zones["asl-guest-agent · overlay layer-shell 独占区"]
```

| 场景 | 核心机制 | 实际效果 |
|---|---|---|
| **边缘手势防误触** | 对活跃手势边取 `clamp(systemGestures, 28 dp, 32 dp)` 扣除边距下发 `EdgeGuard`；首指按下暂存，法向内滑超 8 dp 或收到 `ACTION_CANCEL` 则整段丢弃；手写笔完全绕过 | 客体不误收返回/手势事件；区外触点与笔零延迟直通，边缘轻点/长按超 300 ms 原样补发；28–32 dp 夹逼同时覆盖宽手势区并避免吞掉隐藏三键导航栏约 **47 dp** 区域 |
| **挖孔区域适配** | `CutoutMode.AVOID`（默认）在 `SurfaceView` 加纯黑挖孔边距；`EXTEND` 整屏扫描并经 `SafeArea` 下发物理挖孔区 | `AVOID` 给出无挖孔矩形；`EXTEND` 下 `asl-guest-agent` 在 `overlay` 层建立透明独占区供桌面面板避让 |
| **横竖屏与导航切换** | `DisplayClient` 跳过未匹配中间尺寸，`DisplayEdgeTracker` 合帧配对 insets 与 `surfaceChanged`，窗口启用 `CROSSFADE` | 旋转一次切模到位，淡入淡出替代拉伸；IME 独占区仅扣减超出底边安全区的部分 |
