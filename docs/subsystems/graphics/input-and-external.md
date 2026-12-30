# 输入设备、外接屏投屏与全面屏适配

[文档目录](../../README.md) · [显示与图形总体架构](architecture.md) · [桌面集成与代理](desktop-integration.md) · [App 与启动架构](../../architecture/app-ui.md) · [桌面实测](../../results/desktop.md)

> 对应代码：`runtime/graphics/kotlin/client/` · `runtime/graphics/rust/client/` · `runtime/graphics/rust/server/` · `app/graphics/` · `contracts/abi/rust/input/` · `runtime/sentry/go/pkg/sentry/extensions/vinput/`

**ASL 通过 7 个标准 Linux `evdev` 虚拟输入设备（`/dev/input/event0..6`），把手机触控、键盘、鼠标、压感手写笔、数位板与虚拟触控板直接接入容器里的 `libinput`，容器端无需修改。** 插入外接显示器时，前台客户端保持单输出虚拟 KMS，自动把手机屏幕转为纯黑 OLED 触控板或压感数位板伴侣；在手机本机屏使用时，则由 `DisplayEdgeTracker` 统一处理挖孔避让、系统手势防误触与旋转衔接。

---

## 1. 7 节点 `evdev` 输入栈与零 JNI 热路径

用户操作手机屏幕、手写笔或外接键鼠时，Android 前台截获的原始事件会跳过 Java/JNI 跨层开销，直接通过原生管道送到宿主 `InputHub`，再由 Sentry 写入对应的 Linux 虚拟输入节点。

整条输入链路围绕低延迟与防丢帧做了三项核心设计：
- **原生热路径（零 JNI / Binder 往返）**：前台 `DisplayActivity` 沿用 `GameActivity` 4.4.2 内置事件通道（`OnCapturedPointerListener`、`OnGenericMotionListener`、`OnTouchListener`），并补充 `mSurfaceView.setOnHoverListener` 以及按 `deviceId` 缓存的 `AXIS_DISTANCE`、`SOURCE_TOUCHPAD` `MotionRange`。所有触控、手写笔、悬停与捕获指针事件，都会经过用 Rust 实现的独立 `ALooper` FIFO，直接通过 `SOCK_SEQPACKET` 发往宿主 `InputHub`。
- **高刷防丢帧缓冲**：Sentry `vinput` 单包支持携带 255 条事件（6124 B，并检测 `MSG_TRUNC` 截断），每个设备维护 4096 槽环形缓冲；溢出时自动注入 `SYN_DROPPED`，避免 240 Hz 手写笔迹丢帧。
- **单调时钟对齐**：`translateEventTime` 将宿主单调时间戳平移到容器的 `CLOCK_MONOTONIC` / `CLOCK_REALTIME`（最大允许滞后 **100 ms**，且逐句柄严格单调递增），避免 `libinput` 报时钟漂移告警。

容器内看到的 7 个标准输入节点定义如下：

| 节点 | 设备名 | 类型与坐标契约 |
|---|---|---|
| `/dev/input/event0`（`13:64`） | `asl-touchscreen` | 10 点多点触控（坐标归一化至 `0..65535`，带 `INPUT_PROP_DIRECT`），物理毫米分辨率随屏幕动态同步 |
| `/dev/input/event1`（`13:65`） | `asl-keyboard` | 标准 Linux 全键盘（覆盖硬件键盘、软键盘按键与远控组合键） |
| `/dev/input/event2`（`13:66`） | `asl-mouse` | 相对位移鼠标与高精度滚轮，服务触控板、外设鼠标、捕获鼠标、捕获物理触控板按键（clickfinger 映射）以及 `MMB` 笔拖 |
| `/dev/input/event3`（`13:67`） | `asl-tablet` | 绝对坐标指针（`ABS_X`/`Y` 为 `0..65535`），服务本机触控指针模式 |
| `/dev/input/event4`（`13:68`） | `asl-stylus` | 本机直触压感手写笔（product **`0x0014`**，`INPUT_PROP_DIRECT` + `ID_INPUT_TABLET=1`）：支持 `BTN_TOOL_PEN/RUBBER/TOUCH/STYLUS/STYLUS2`、4096 级压感（`0..4095`）、`ABS_TILT_X/Y`（`-90..90, res=57`）与 `ABS_DISTANCE`（`0..255`）；启动时预填**非零 `resolution`** 以通过 `libinput` 校验 |
| `/dev/input/event5`（`13:69`） | `asl-graphics-tablet` | 外接伴侣数位板（product **`0x0015`**，`INPUT_PROP_POINTER` + `ID_INPUT_TABLET=1`）：具备与 `event4` 相同的完整压感、倾角与笔键，额外支持比例锁定、有效区缩放和左手 180° 翻转 |
| `/dev/input/event6`（`13:70`） | `asl-touchpad` | 虚拟触控板（product **`0x0016`**，仅标 `INPUT_PROP_POINTER` + `ID_INPUT_TOUCHPAD=1`，**不声明 `BTN_LEFT`/`INPUT_PROP_BUTTONPAD`** 以避免底部按钮死区）：10 槽 MT-B 固定各向同性 `[0, 40000]`（`400×400 mm`，`resolution = 100 units/mm`），居中映射到 `(200, 200)` 并钳位在 `[35, 365] mm` 以避开 32 mm 边缘掌托区；发送互斥的 `BTN_TOOL_FINGER..QUINTTAP(0x148)`，首指镜像上报 `ABS_X/Y`，且与 `event0/4/5` 不共用 `LIBINPUT_DEVICE_GROUP` |

此外，输入栈对触点取消、本机交互模式与软键盘输入做了专门处理：
- **防误点击的触点取消**：当系统取消某个触点时，客户端会先标记 `MT_TOOL_PALM` 再抬起（API 33+ 可识别逐指 `FLAG_CANCELED = 0x20`），让 `libinput` 发出 `wl_touch.cancel`，而不是误判为点击。
- **本机交互模式与逐设备尺寸隔离**：手机本机屏支持直触（默认）、触控板与触控指针三种模式，并支持 1.0×–4.0× 视口缩放平移。`InputHub` 按设备分别缓存 `GeometryPacket`（`vinput` 的 `UpdateDeviceGeometry` 会明确忽略 `event6`），确保外接投屏时不会污染手机屏的物理尺寸。
- **`GameTextInput` 中文 / Emoji 输入**：软键盘文本变化会即时唤醒 `ALooper`，按文本 `diff` 换算为预编辑、替换、提交、退格或回车，通过 `AgentBridge` 送达容器；同时区分硬/软 sentinel 重置，防止重复上屏。

---

## 2. 外接屏投屏、OLED 伴侣与输入捕获

### 单输出 `Presentation` 投屏与分辨率预设

插上外接显示器后，ASL 不会开启复杂的多屏扩展，而是把容器的唯一画面直接切到外接屏上显示。选屏规则由 `ExternalDisplayPolicy` 按「真硬件屏 > 模拟 `Overlay` > 横屏 > 高刷新率 > 高分辨率」排序，同时自动排除 `scrcpy*` 虚拟屏以及折叠屏内置副屏（`DISPLAY_CATEGORY_BUILT_IN_DISPLAYS`）。

- **默认不抢屏**：默认设置 `ext_display_auto_project = false`。插线且存在活跃图形容器时，界面只在顶部弹出引导条（`DisplayExternalBanner`），提供一键投屏、设置和关闭按钮；用户手动开启自动投屏后，后台状态记为 `PENDING_AUTO`，App 回到前台时自动切入投屏。
- **桌面协作策略**：默认 `AUTO` 模式无需反射，直接检查 4 项桌面模式信号（`UI_MODE_TYPE_DESK`、`FEATURE_PC`、非默认屏、多窗口），检测到系统处于桌面模式时自动让位给系统桌面；也可按需切换为 `FORCE_PRESENTATION` 或 `NATIVE_DESKTOP`。
- **6 档分辨率预设**：提供 `AUTO（>1080p → 1080p Fit）`、`1080p Fit`、`1440p Fit`、`720p Fit`、`原生 1×` 与 `原生 2× HiDPI`。其中 Fit 档位会优先匹配 `≥ 59 Hz` 的物理刷新模式，避开部分扩展坞默认落入 `4K@30Hz` 的陷阱；运行期切换预设直接调用 `configureDisplay` 热生效，无需拆毁 `Presentation`。

### 纯黑 OLED 虚拟触控板与压感数位板伴侣

画面投到外接屏后，手机端会自动切换为一块纯黑（`#000000`）且不拦截触控的伴侣画布，用来充当笔记本触控板或压感数位板。进入伴侣模式时，界面会自动隐藏悬浮球、虚拟鼠标与缩放胶囊，清零容器侧的 `safeArea`，同时关闭软键盘视口抬升。

- **直通 `libinput` 的虚拟触控板（`asl-touchpad`）**：
  - `TouchpadEmitter` 按手机屏幕真实 `(xdpi, ydpi)`，将手指位置居中映射到 `event6` 固定的 `400×400 mm` 虚拟表面（`[35, 365] mm` 有效区）。容器内原生就能获得 Wayland 捏合缩放、惯性滚动、三指中键以及三/四指工作区手势，指针速度与自然滚动直接由 Linux 桌面设置控制。
  - 手机伴侣与被捕获的物理触控板共用 10 槽 **`MtSlotTracker`**，按 `(TouchpadSource, pointer_id)` 隔离触点；进入伴侣模式或切换输入源时，会自动清空状态并解除 `one_shot_right_click` 与 `virtual_drag_locked`。
- **压感手写笔与伴侣数位板**：
  - `StylusEngine` 负责换算球坐标倾角，并以严格两帧的时序完成笔尖与橡皮切换，全程绕过 `EdgeGuard`。
  - 支持 Android 14+ 标准尾键 `AKEYCODE_STYLUS_BUTTON_TAIL` (311)，以及 ColorOS/OxygenOS 笔身双击广播（`DOUBLE_CLICK` 权限声明于 `runtime/graphics/kotlin/client/src/main/AndroidManifest.xml`，接收广播时会校验页面处于 `RESUMED` 状态以防后台误切）。
  - `StylusPalmGuard` 提供 60 ms 的 `proximity-out` 去抖与 300 ms 提笔防误触冷却，但**双指落下时会立即退出冷却（breakout）**，不影响双指缩放或平移。
- **ExpressKeys 与 OLED 防烧屏**：竖屏时工具栏停靠顶部，宽横屏（`≥ 640 dp`）则切为 `56 dp` 且支持左右镜像的侧边栏（`systemGestureExclusion ≤ 200 dp`），提供 `MMB` 笔拖、鼠标锁定、OLED 调暗、键盘、设置和退出投屏快捷操作。`OledDimWakeBox` 调暗护屏时只拦截边缘条用于唤醒，中央触控与绘图区始终不拦截事件。App 侧 Compose 控件详见[App 与启动架构 — 外接屏投屏引导与 OLED 伴侣界面](../../architecture/app-ui.md#外接屏投屏引导与-oled-伴侣界面appgraphics)。

### Pointer Capture 与 API 36.1 键盘捕获

外接实体鼠标、物理触控板或键盘时，ASL 通过 Android 输入捕获能力把原始操作完整交给容器，防止被系统提前截获：

- **外设鼠标与物理触控板**：
  - `DisplayActivity.requestPointerCapture` 设有 **300 ms 超时回退**。
  - 捕获外设鼠标时，会排空 `0..historySize` 内的全部历史采样点，保住 500–1000 Hz 高回报率。
  - 捕获物理触控板（`SOURCE_TOUCHPAD && !SOURCE_MOUSE_RELATIVE`）时，依据缓存的 `MotionRange`（兼容缺失 `resolution` 与负 `min` 的回退逻辑），通过 `TouchpadEmitter` 映射到 `event6`，完整保留多指手势；物理 clickpad 的按压键则通过 `event2` 完成 1/2/3 指 clickfinger 映射，并透传独立的中键和右键。
- **系统快捷键直通**：在 Android API 36.1+（`BAKLAVA_1`）设备上，外接投屏活跃期间会自动开启 `Window.setKeyboardCaptureEnabled(true)`，把 `Alt+Tab` 与 `Meta` 等系统快捷键直接交给 Linux 桌面。暂停、退出或拔掉外接屏时，会自动恢复屏幕亮度并释放全部捕获状态。

---

## 3. 全面屏：挖孔、系统手势与旋转

**在手机本机屏使用时，ASL 默认用纯黑边距避开前置摄像头挖孔，既防止 Linux 桌面顶栏被挖孔挡住，也避免 Android 系统边缘返回手势误传进容器**（进入外接伴侣模式时会自动释放挖孔区供触控和绘图）。屏幕几何边界由前台 `DisplayEdgeTracker` 统一计算并分发到三处：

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
| **边缘手势防误触** | 对活跃的系统手势边取 `clamp(systemGestures, 28 dp, 32 dp)`，扣除边距后下发给 `EdgeGuard`。首指落在边缘带时先暂存：若沿法向向内滑动超过 8 dp 或收到 `ACTION_CANCEL`，整段手势直接丢弃；手写笔完全绕过此限制 | 容器不会误收到 Android 返回或边缘手势事件；边缘带之外的触控和手写笔零延迟直通，边缘轻点或长按超过 300 ms 会原样补发。28–32 dp 夹逼既能覆盖宽手势区，又不会误吞隐藏三键导航栏约 **47 dp** 的区域 |
| **挖孔区域适配** | `CutoutMode.AVOID`（默认）在 `SurfaceView` 外侧留出纯黑挖孔边距；`EXTEND` 允许画面铺满整屏，并通过 `SafeArea` 把物理挖孔位置传给容器 | `AVOID` 模式下容器看到完整的无挖孔矩形；`EXTEND` 模式下 `asl-guest-agent` 会在 `overlay` 层建立透明独占区，让桌面面板自动避开挖孔 |
| **横竖屏与导航切换** | `DisplayClient` 自动跳过过渡期不匹配的中间尺寸，`DisplayEdgeTracker` 在主线程将 insets 与 `surfaceChanged` 合帧配对，窗口开启 `CROSSFADE` | 旋转屏幕时一次切模到位，用淡入淡出替代画面拉伸变形；IME 独占区仅扣减超出底边安全区的部分 |
