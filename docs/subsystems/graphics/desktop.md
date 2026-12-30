# 原生桌面、输入法与剪贴板接入

[文档目录](../../README.md) · [显示与图形总体架构](architecture.md) · [客体渲染栈](rendering.md) · [App 与启动架构](../../architecture/app-ui.md) · [真机性能](../../results/graphics-and-desktop.md)

> 对应代码：`runtime/graphics/` · `app/graphics/` · `guest/graphics/agent/` · `guest/graphics/assets/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/vinput/`

**容器内的未修改原生 Linux 桌面合成器通过标准 Linux 内核设备接口独占整块屏幕运行，无需对桌面源码打补丁。** 宿主 `GraphicsService` 经 `KmsServer`、`InputHub` 与 `AgentBridge` 提供虚拟硬件热插拔、7 节点 `evdev` 输入（含直触手写笔、外接数位板与直通客体 `libinput` 的虚拟触控板）、单输出外接屏投屏与纯黑 OLED 触控板/手写板伴侣模式、Pointer Capture、API 36.1 硬件键盘捕获、全面屏安全区、软键盘避让及 Android 原生输入法与剪贴板桥接；容器接入表、分层呈现与显式同步契约见[显示与图形总体架构](architecture.md#容器接入与接口契约)。

## 整体架构

```mermaid
flowchart TB
    subgraph Compositors["容器内未修改原生桌面（asl-desktop-session 启动）"]
        P["Phosh · phoc / wlroots（IM v2 · data_control · OSK0）"]
        K["Plasma Mobile · KWin 6（IM v1 · data_control）"]
        G["GNOME Shell · Mutter（IBus · asl-bridge@asl.local）"]
        X["原生 Xwayland（glamor 硬件加速 · XIM @im=asl）"]
    end
    subgraph Devices["Sentry 虚拟内核设备与 udev"]
        DRM["/dev/dri/card0（4 平面 Atomic KMS · EDID 1.4 1500 MHz · 热插拔）"]
        INP["/dev/input/event0..6（触控 · 键盘 · 鼠标 · 绝对指针 · 手写笔 · 数位板 · 触控板）"]
        SYS["/sys/class/drm · /sys/class/input · /run/udev · uevent"]
    end
    subgraph Agent["asl-guest-agent（Rust · 0% 空闲 CPU）"]
        L1["--session-broker（最小 org.freedesktop.login1 + TakeDevice）"]
        BR["--desktop / --kwin-im / --ibus（IME · 光标 · 剪贴板 · 输出 · XIM）"]
    end
    Compositors --> DRM & INP & SYS
    Compositors <--> L1 & BR
    BR <-->|"P2P D-Bus dev.asl.GraphicsAgent1"| HostAB["宿主 AgentBridge → Android IME / ClipboardManager"]
```

- **内核设备层（Sentry `virtgpu` + `vinput`）**：暴露标准 Atomic KMS、EDID 1.4（最高 1500 MHz 像素时钟）、双组 `NETLINK_KOBJECT_UEVENT` 与 7 节点 `evdev`（单包 255 事件 / 4096 事件环 + `SYN_DROPPED`），并在 `spec.Mounts` 后挂载只读 `/run/udev` 供未修改 `libudev` / `libinput` 发现。
- **客体会话代理（`asl-guest-agent`）**：单一纯 Rust 二进制 `/mnt/asl/opt/graphics/bin/asl-guest-agent`，经 P2P D-Bus `dev.asl.GraphicsAgent1` 直连 `/mnt/asl/run/graphics/agent`（传输规范见[P2P D-Bus 控制面契约](../ipc/native-bindings.md)）。
- **前台显示客户端（`runtime/graphics/{kotlin,rust}/client`）**：通过 `DisplayEdgeTracker` 统一管理挖孔边距、边缘手势守卫与安全区，编排单 Surface 手机/外接 `Presentation` 切换、直通客体 `libinput` 的虚拟触控板（`asl-touchpad`）、压感手写笔/数位板、Pointer Capture 与 `GameTextInput` 中文/Emoji IME。

## 核心机制与不变量

### 虚拟 DRM/KMS 热插拔与 7 节点 `evdev` 输入

Sentry `virtgpu` 与宿主 `KmsServer` 共同实现 `virtio_gpu` 平台 Atomic KMS 驱动：

| 能力面 | 实现细节 |
| --- | --- |
| **设备主控与拓扑** | `/dev/dri/card0` 与 `/dev/dri/renderD128` 挂于 `/sys/devices/platform/virtio_gpu/drm/`，支持 `SET_MASTER`/`DROP_MASTER`、`GETMAGIC`/`AUTH_MAGIC` 与 `Epollable` 异步事件；暴露 1× `Connector`（`DSI-1`，128 B EDID 1.4 含横竖屏双模式，像素时钟上限放宽至 `1500 MHz` 覆盖 4K@60/120Hz 与 2K/带鱼屏 144Hz）、1× `Encoder`、1× `CRTC` 与 4× `Plane`（`Primary` + 2×`Overlay` + `Cursor`） |
| **初始模式与 2D Dumb** | `GraphicsService` 启动即按 Android 默认显示物理像素、刷新率（mHz）、毫米尺寸与缩放比生成初始 `KmsDisplayConfig`，保证合成器在打开显示前即完成原生 HiDPI 首帧模式设置；`CREATE_DUMB` 经 `Native2dStore` 惰性 4 槽环 AHB（稳态 2 槽）按脏区上传并响应 `DIRTYFB` |
| **wlroots 原地切模** | 绑定 `zwlr_output_manager_v1` 的合成器（Phosh、`sway`、`labwc`）由 `asl-guest-agent` 在 `DSI-1` 上原地切换横竖屏、外接分辨率预设与 1/120 量化缩放，Sentry 保持 `link-status = Good (0)` 不拆毁活跃输出 |
| **KWin / Mutter 热插拔** | 未启用 `zwlr_output_manager_v1` 时，Sentry 更新 EDID 与 sysfs 模式、置位 `link-status = Bad (1)`（下次 `ALLOW_MODESET` 提交清零回 `Good`），并向 `NETLINK_KOBJECT_UEVENT` 组 1（内核 ASCII）与组 2（`libudev` 40 B 二进制头，含 `0xfeedcafe`、MurmurHash2 与 Tag Bloom）广播 `HOTPLUG=1` |

`Connector` 完整提供 `DPMS`/`link-status`/`panel orientation`，`CRTC` 提供 `ACTIVE`/`MODE_ID`/`OUT_FENCE_PTR` 与 `FLIP_COMPLETE`/`VBLANK`/`CRTC_SEQUENCE` 事件，4 个 `Plane` 提供 `IN_FENCE_FD`/`FB_DAMAGE_CLIPS`/`ALPHA`/`pixel blend mode`/`HOTSPOT_X/Y` 与硬件探测的 `IN_FORMATS` 表。

Sentry `vinput` 与宿主 `InputHub` 暴露 7 个标准 `libinput` 设备。`vinput` 接收缓冲支持完整 `255` 事件/包（`6124 B` + `MSG_TRUNC` 检测），每设备事件环容量 `4096`（溢出按标准 `evdev` 协议注入 `SYN_DROPPED` 防止 240 Hz 笔迹丢帧）；`InputHub` 逐设备缓存并重放 `GeometryPacket`（`target_dev_idx`），外接投屏时不覆盖手机触控/手写笔物理尺寸，`vinput` 的 `UpdateDeviceGeometry` 显式忽略 `event6`（`DevTouchpad`）以维持固定各向同性坐标空间；`translateEventTime` 将宿主单调时间戳平移至客体 `CLOCK_MONOTONIC`/`CLOCK_REALTIME`（最大滞后 100 ms 且逐句柄保单调），消除 `libinput` 时钟漂移告警：

| 节点 | 设备名 | 类型与坐标契约 |
| --- | --- | --- |
| `/dev/input/event0`（`13:64`） | `asl-touchscreen` | 10 点多点触控（`ABS_MT_SLOT` / `TOOL_TYPE` / `TRACKING_ID` / `POSITION_X` / `Y`，`0..65535` 归一化，`INPUT_PROP_DIRECT`），分辨率按宿主真实屏幕毫米动态同步 |
| `/dev/input/event1`（`13:65`） | `asl-keyboard` | 标准 Linux 键码全键盘，覆盖硬件键盘与远控组合键/修饰键 |
| `/dev/input/event2`（`13:66`） | `asl-mouse` | 相对位移鼠标与高精度滚轮（`REL_X`/`Y`/`WHEEL`/`HWHEEL`/`WHEEL_HI_RES`/`HWHEEL_HI_RES`），服务本机触控板模式、外设鼠标、捕获鼠标、捕获物理触控板按键（clickfinger 映射）与 `MMB` 笔拖 |
| `/dev/input/event3`（`13:67`） | `asl-tablet` | 绝对坐标指针（`ABS_X`/`Y` `0..65535`），服务触控指针模式 |
| `/dev/input/event4`（`13:68`） | `asl-stylus` | 本机直触压感手写笔（product `0x0014`，`INPUT_PROP_DIRECT` + `ID_INPUT_TABLET=1`）：`BTN_TOOL_PEN/RUBBER/TOUCH/STYLUS/STYLUS2`、`ABS_X/Y (0..65535)`、`ABS_PRESSURE (0..4095)`、`ABS_TILT_X/Y (-90..90, res=57)`、`ABS_DISTANCE (0..255)`，启动预填非零 resolution 满足 `libinput` 校验 |
| `/dev/input/event5`（`13:69`） | `asl-graphics-tablet` | 外接伴侣数位板（product `0x0015`，`INPUT_PROP_POINTER` + `ID_INPUT_TABLET=1`）：同上完整压感、球坐标倾角、悬停距离与笔键，支持比例锁定、有效区缩放与左手 180° 翻转 |
| `/dev/input/event6`（`13:70`） | `asl-touchpad` | 外接伴侣与捕获物理触控板虚拟触控板（product `0x0016`，仅声明 `INPUT_PROP_POINTER`、无 `BTN_LEFT`/`INPUT_PROP_BUTTONPAD` 底部按钮死区 + `ID_INPUT_TOUCHPAD=1`）：10 槽 MT-B 固定各向同性 `[0, 40000]`（`400×400 mm`，`resolution = 100 units/mm`），源物理坐标居中映射至 `(200, 200)` 并钳位于 `[35, 365] mm` 避开 32 mm 边缘掌托区，互斥 `BTN_TOOL_FINGER..QUINTTAP(0x148)`，首指镜像 `ABS_X/Y`、取消标 `MT_TOOL_PALM`；与 `event0/4/5` 保持独立（不共用 `LIBINPUT_DEVICE_GROUP`） |

- **取消语义与单 FIFO 零 JNI 热路径**：被 Android 取消的触点先改标 `MT_TOOL_PALM` 再抬起（API 33+ 同步识别逐指 `FLAG_CANCELED = 0x20`），使 `libinput` 上报 `wl_touch.cancel` 而非误点击。`DisplayActivity` 完整保留 `GameActivity` 4.4.2 内置的 `OnCapturedPointerListener`/`OnGenericMotionListener`/`OnTouchListener`，仅追加 `mSurfaceView.setOnHoverListener` 与按 `deviceId` 懒缓存的 `AXIS_DISTANCE`/`SOURCE_TOUCHPAD` `MotionRange`，所有触控、手写笔、悬停与捕获指针走同一条零 JNI `ALooper` FIFO 直投 `InputHub`。
- **交互模式与 `GameTextInput` IME**：本机模式支持多点直触（默认）、触控板与触控指针三种模式，以及 1.0×–4.0× 双指缩放平移和多指手势（1.0× 软键盘避让平移自动反向映射坐标）。软键盘中文/Emoji 由 `GameTextInput` 回调即时唤醒 `ALooper`，按文本 `diff` 转为原子预编辑、原位替换、提交、退格或回车事件经 `AgentBridge` 送达客体，并区分硬/软 sentinel 重置杜绝竞态重复。

### 外接屏投屏、OLED 触控板伴侣、数位板与输入捕获

| 能力模块 | 核心机制与默认行为 |
| --- | --- |
| **单输出 `Presentation` 外接投屏** | `ExternalDisplayPolicy` 按「真硬件 > 模拟 `Overlay #N` > 横屏 > 高刷 > 大分辨率」筛选外接屏，排除 `scrcpy*`，并通过 `DisplayManagerCompat.DISPLAY_CATEGORY_BUILT_IN_DISPLAYS` 在 API 29–37 统一过滤折叠屏等内置副屏。默认**不自动抢占**（`ext_display_auto_project = false`），插线且存在活跃图形容器时在 Dashboard 与显示页顶部展示外接屏引导条（支持一键投屏、设置与关闭）；可在设置中切换自动投屏（后台记为 `PENDING_AUTO`，回前台自动切入）。桌面协作默认 `AUTO` 零反射检查 4 信号（`UI_MODE_TYPE_DESK`、`FEATURE_PC`、非默认屏、多窗口）自动退让系统桌面，支持切换 `FORCE_PRESENTATION` 或 `NATIVE_DESKTOP` |
| **分辨率预设与刷新率选模** | 提供 `AUTO（>1080p → 1080p Fit）`、`1080p Fit`、`1440p Fit`、`720p Fit`、`原生 1×`、`原生 2× HiDPI` 6 档预设；Fit 模式优先匹配 `≥ 59 Hz` 物理模式规避扩展坞 `4K@30Hz` 陷阱，运行期通过 `configureDisplay` 热切换，无需拆毁 `Presentation` |
| **OLED 虚拟触控板伴侣（`asl-touchpad`）** | 投屏期间手机端自动切换为纯黑 `#000000` 零拦截伴侣画布（`DisplayTouchpadCompanionOverlay`），互斥隐藏悬浮球/虚拟鼠标/缩放胶囊并放开自由旋屏；`avoidDisplayCutout = false`、客体 `safeArea` 清零且抑制 `ImeViewportSync`。Rust `TouchpadEmitter` 按消毒后的真实 `(xdpi, ydpi)` 将手机/平板伴侣触点居中映射到 `event6`（`asl-touchpad`）固定 `400×400 mm` 各向同性表面（`[35, 365] mm` 有效区）直通客体 `libinput`，原生支持 Wayland 捏合缩放（`zwp_pointer_gestures_v1`）、平滑惯性滚动（`AXIS_SOURCE_FINGER`）、三指轻点中键与三/四指工作区手势；指针速度与自然滚动统一在 Linux 桌面系统设置中调节，无需在 Android 侧维护双份开关。共享 10 槽 `MtSlotTracker` 按 `(TouchpadSource, pointer_id)` 隔离手机伴侣与捕获物理触控板，进入伴侣模式时自动解除 `one_shot_right_click` 与 `virtual_drag_locked` |
| **压感手写笔与伴侣数位板** | `StylusEngine` 将球坐标 `(tilt, orientation)` 换算为 `-90..90` 度 `(tilt_x, tilt_y)`，以严格两帧序列完成笔↔橡皮切换（同时支持 Android 14+ 标准尾键 `AKEYCODE_STYLUS_BUTTON_TAIL` (311) 与 ColorOS/OxygenOS 笔身双击广播 `OplusPencilReceiver`，其 `DOUBLE_CLICK` 权限下沉至 `runtime/graphics/kotlin/client/src/main/AndroidManifest.xml`，并在后台态校验 `RESUMED` 避免误切），完全绕过 `EdgeGuard`。伴侣数位板支持 `Hybrid`/`PenOnly`/`Off`、锁定画面比例、`100%/75%/50%` 有效区与左手 180° 翻转，`DisplayTabletOverlay` 将 `stylusIndicator` 留在绘制期 `Canvas` 读取以消除 120–240 Hz 重组，并按竖屏顶栏与横屏侧边栏双向钳位角标；`StylusPalmGuard` 提供 60 ms `proximity-out` 去抖与 300 ms 提笔防误触冷却（双指落下立即 breakout）。ExpressKeys 在竖屏为顶栏、宽横屏（`≥ 640 dp`）为 `56 dp` 可左右镜像侧边栏（`systemGestureExclusion ≤ 200 dp`），提供 `MMB` 笔尖中键拖动、鼠标锁定、OLED 调暗、键盘、设置与退出投屏快捷项；`OledDimWakeBox` 仅在调暗时按条件挂载边缘拦截与无障碍语义，降至最低亮度并隐藏数位板文字防烧屏，中央触控/绘图区始终零拦截 |
| **Pointer Capture 与 API 36.1 键盘捕获** | `DisplayActivity.requestPointerCapture`（含 300 ms 超时回退）将捕获态外设鼠标全量排空 `0..historySize` 历史采样以保住 500–1000 Hz 高回报率位移，并通过 `TouchpadEmitter` 将捕获态物理触控板（`SOURCE_TOUCHPAD && !SOURCE_MOUSE_RELATIVE`）按缓存 `MotionRange`（保留缺失 `resolution` 与负 `min` 回退）映射至 `event6`（`asl-touchpad`）直通客体 `libinput` 完整多指手势，物理 clickpad 按键经 `event2`（`asl-mouse`）按当前指数量做 1/2/3 指 clickfinger 对称映射并透传独立中/右键。API 36.1+（`BAKLAVA_1`）外接投屏活跃期自动启用 `Window.setKeyboardCaptureEnabled(true)`，将 `Alt+Tab` / `Meta` 等系统级快捷键原生直通 Linux 桌面；暂停/退出/拔线自动恢复亮度并释放全部捕获状态 |

### 全面屏：挖孔、系统手势与旋转

**本机屏默认以纯黑挖孔边距避开前置摄像头，客体既不会把面板放在挖孔下，也不会把 Android 系统边缘手势误认为自身输入**，可在显示设置中切换为「铺满屏幕」（进入外接屏伴侣模式时自动释放挖孔区供触控/绘图使用并保留边缘手势守卫）。几何由前台客户端 `DisplayEdgeTracker` 唯一生成：将 `DisplayActivity.windowEdges`（`displayCutout`、`systemGestures`、`mandatorySystemGestures`）与当前 Surface 尺寸配对后分发至三个消费方：

```mermaid
flowchart LR
    Insets["DisplayActivity.windowEdges + displaySurface"] --> Tracker["DisplayEdgeTracker（主线程合帧配对）"]
    Tracker -->|"Surface 边距（避开挖孔）"| SV["SurfaceView 布局（纯黑衬底）"]
    Tracker -->|"SurfaceEdges（挖孔 + 28–32 dp 手势带）"| Guard["libasl.graphics.client.so · EdgeGuard"]
    Tracker -->|"updateSafeArea（铺满时为物理挖孔）"| Bridge["GraphicsService → AgentBridge（SafeArea）"]
    Bridge --> Zones["asl-guest-agent · overlay layer-shell 独占区"]
```

| 场景 | 核心机制 | 实际效果 |
| --- | --- | --- |
| **边缘手势冲突** | 对有活跃手势的边取 `clamp(systemGestures, 28 dp, 32 dp)` 并扣除 Surface 边距下发至 `EdgeGuard`；首指按下先暂存，法向内滑超 8 dp 或收到 `ACTION_CANCEL` 则整段丢弃；手写笔完全绕过 `EdgeGuard` | 客体收不到系统边缘手势；区外触点与手写笔零延迟直通，边缘轻点、沿边拖动或静止超 300 ms 原样补发；28–32 dp 夹逼同时覆盖宽手势区并避免吞掉隐藏三键导航栏约 47 dp 区域 |
| **挖孔区域适配** | `DisplayClient.CutoutMode` 提供两档：`AVOID`（默认）在 `onApplyWindowInsets` 将 `SurfaceView` 边距设为 `cutout` 并铺纯黑衬底；`EXTEND` 整屏扫描并经 `SafeArea` 下发物理挖孔安全区 | `AVOID` 下横竖屏均给出无挖孔矩形；`EXTEND` 下画面铺满挖孔，`asl-guest-agent` 在 `overlay` 层建立透明零输入独占区供桌面面板避让 |
| **横竖屏与导航切换** | `DisplayClient` 跳过未匹配中间尺寸，`DisplayEdgeTracker` 主线程合并同帧 insets 与 `surfaceChanged`，窗口启用 `CROSSFADE` 旋转动画 | 旋转一次切模到位，淡入淡出替代拉伸；IME 独占区仅申请超出底边安全区的部分避免重复扣减 |

横屏控制中心双栏布局、悬浮球避让与导航模式切换时经 `ProcessContext.application` 恢复 `DisplayShellActivity` 的机制见[App 与启动架构](../../architecture/app-ui.md)。

### 软键盘输入框避让与 `asl-guest-agent` 桥接

Android 软键盘与底部辅助键栏（`DisplayExtraKeysBar`）展开时，本机屏显示栈按客体能力自动选择宿主 1.0× GPU 视口垂直抬升（首帧贴合、光标移动 120 ms 平滑过渡、自动反向对齐触控坐标）或客体原生 `exclusive_zone` 收缩（外接投屏伴侣模式下自动折叠顶/侧控制栏并抑制视口抬升，避免外接桌面画面产生多余偏移）：

| 客体环境 / 协议 | 光标定位与避让机制 | 宿主视口行为 |
| --- | --- | --- |
| **GNOME Shell（`mutter`）** | `--ibus` 接收 IBus `SetCursorLocation` 坐标，配合 `asl-bridge@asl.local` 上报的 `global.stage` 逻辑尺寸归一化 `ImeState.cursor_*` | 1.0× 垂直平移（`pan_y`）抬升，留 24 dp 底边距并保留顶部挖孔安全区 |
| **Plasma Mobile（`kwin_wayland` 6）** | `--kwin-im` 映射 1×1 透明 `zwp_input_panel_surface_v1`，由 KWin 6 脚本 `asl-cursor-tracker.js` 经 `org.asl.CursorTracker` 回传全局逻辑坐标与 `virtualScreenSize` | 宿主垂直视口抬升，横屏旋转按新高度重算 |
| **wlroots（Sway / Hyprland / labwc）** | `--desktop` 通过 `wp_viewporter` 映射全屏透明 `zwp_input_popup_surface_v2` 探测 `text_input_rectangle` 全局坐标 | 收到光标矩形后由宿主垂直视口抬升 |
| **Phosh（`phoc`）** | `asl-guest-agent` 按 `ImeOcclusion` 底部遮挡比例映射底部透明 `zwlr_layer_surface_v1` 独占区并上报 `ImeInsetsState(reserved=true)` | 竖屏宿主退让（`pan_y = 0`）杜绝双重抬升；紧凑横屏可用高度不足 260 逻辑像素时撤回独占区改由宿主抬升 |
| **Xwayland（`@im=asl`）** | 内嵌纯 Rust XIM 通过 `x11rb` `translate_coordinates` 将 `PreeditSpot` 换算为根窗口坐标并补齐基线下沿余量 | 宿主垂直视口抬升；Phosh 独占区生效时自动退让 |
| **无 IME / 终端 / 游戏回退** | 未上报光标矩形且未保留独占区时，取 5 s 内最近单指触控点作锚点 | 按锚点抬升且底边不越过键盘上沿，关闭键盘立即复位 |

`asl-guest-agent` 以单线程 Tokio（D-Bus / IBus / 宿主桥）+ 专用 `eventfd` + `poll()` 线程（Wayland / XIM）实现 **0% 空闲 CPU**，按四种模式组合运行：

| 子模式 | 协议与职责 | 适用场景 |
| --- | --- | --- |
| `--session-broker` | 在容器级 system D-Bus 注册最小 `org.freedesktop.login1`（`Manager`/`Seat`/`Session`、`TakeControl` 与白名单 `TakeDevice`），生成 `/run/systemd/{seats,sessions,users}` 与 journal stdout 转发，不创建 `/run/systemd/system` | 无 systemd 容器内的 `libseat`、`wlroots`、`KWin` 与 `Mutter` 会话引导 |
| `--desktop=phosh` / `generic` | 桥接 `zwp_input_method_manager_v2`、`zwp_input_popup_surface_v2` / `zwlr_layer_surface_v1`、`zwp_virtual_keyboard_manager_v1`、`zwlr_output_manager_v1`、`ext/zwlr_data_control_v1`、`sm.puri.OSK0` 与内嵌 XIM | Phosh（`phoc`）、Sway、Hyprland、labwc 等 wlroots 合成器 |
| `--desktop=plasma` + `--kwin-im` | 桌面代理负责剪贴板与 XIM；KWin 按 `asl-ime.desktop`（`X-KDE-Wayland-VirtualKeyboard=true`）经私有 `WAYLAND_SOCKET` 拉起 `--kwin-im`，桥接 `zwp_input_method_v1` 与光标追踪 | Plasma Mobile / `kwin_wayland` 6 |
| `--desktop=gnome` + `--ibus` | `ibus-daemon` 加载 `/mnt/asl/opt/graphics/share/ibus/component/asl-ime.xml` 驱动 `--ibus`；GNOME Shell 扩展 `asl-bridge@asl.local` 经 `org.asl.DisplayBridge` 同步舞台尺寸、双向剪贴板与软键盘开关并抑制 GNOME 内置软键盘 | GNOME Shell / `mutter` |

- `TakeDevice` 白名单严格限定 `/dev/dri/card0`（`226:0`）、`/dev/dri/renderD128`（`226:128`）与 `/dev/input/event0..31`（`13:64..95`）；`zwp_input_method_manager_v2` 采用单在途提交队列、纯提交合并与 `wl_display.sync` 屏障消除 `done` serial 竞态；宿客双向剪贴板发端（`GraphicsService`、`kms/agent.rs`、`DisplayClipboardSync`、`asl-guest-agent` 与 GNOME 扩展）统一强制 **128 KiB** 与 `text/*` 载荷上限。

### 桌面启动脚本

统一入口 `/mnt/asl/opt/graphics/bin/asl-desktop-session` 自动完成三步引导：

1. **会话总线与 `login1`**：拉起容器内独立 `dbus-daemon --system`（通过 `/run/asl/system-dbus.conf` 放行非 root 会话调用 `login1`）与 `asl-guest-agent --session-broker`，按 `ASL_SESSION_UID` 生成 `/run/systemd/{seats,sessions,users}` 并等待就绪。
2. **环境变量与宿主时区**：导出 `XDG_SESSION_TYPE=wayland`、`GTK_A11Y=none`、`WLR_DRM_DEVICES=/dev/dri/card0`、`KWIN_DRM_DEVICES=/dev/dri/card0`、`MUTTER_DEBUG_KMS_THREAD_TYPE=user`、`PULSE_SERVER` 与 `MG_DIR_PATH`；未设 `TZ` 时自动读取 `/mnt/asl/run/graphics/host.env` 中的 `ASL_HOST_TZ`。
3. **合成器配置、触控板默认值与降权启动**：写入 KWin `kwinrc`/`kscreenlockerrc` 或启用 GNOME 扩展与 IBus 输入源；同时按桌面一次性初始化 `asl-touchpad` 默认体验——对 `gnome`/`phosh` 由 `${XDG_CONFIG_HOME}/asl/touchpad-defaults-v1` 标记文件保护首次写入 `gsettings` `tap-to-click=true` 与 `natural-scroll=true`（不覆盖用户后续修改），对 `plasma` 防重写入 `kcminputrc` 的 `[Libinput][6900][22][asl-touchpad]`（`NaturalScroll=true`，无按钮触控板在 KWin 6 / Sway / Hyprland 下由 `libinput` 零配置默认启用轻点点击）；设置 `ASL_SESSION_USER`（如 `user`）时经 `setpriv --reuid --regid --init-groups` 降权，在 `dbus-run-session` 内并行拉起 `asl-guest-agent --desktop={kind}` 与合成器。声明 `--label dev.asl.allow-suid=true` 时允许非 root 会话免密使用 `sudo`。

## 能力边界与快速示例

- **无 systemd 边界**：`--session-broker` 仅提供 DRM/输入会话所需的最小 `login1` 子集，不模拟 systemd 服务管理。
- **参考桌面镜像**：仓库随附两套基于未修改 Debian Trixie ARM64 的非 root（UID 1000）桌面定义，均预声明 `dev.asl.graphics=true`、`dev.asl.audio=true` 与 `dev.asl.allow-suid=true` 并裁除无对应容器硬件的后台常驻服务：
  - **Phosh**：[`tests/desktop/phosh/Dockerfile`](../../../tests/desktop/phosh/Dockerfile)
  - **Plasma Mobile**：[`tests/desktop/plasma-mobile/Dockerfile`](../../../tests/desktop/plasma-mobile/Dockerfile)（自动协商 `ABGR8888`/`XBGR8888` 命中 Tier 1 `AslLayer-0` 与硬件光标 `AslLayer-3` 直扫）

```sh
# 在启用 dev.asl.graphics=true 的容器内启动原生桌面（自动探测或显式指定）
/mnt/asl/opt/graphics/bin/asl-desktop-session
/mnt/asl/opt/graphics/bin/asl-desktop-session phoc -C /usr/share/phosh/phoc.ini \
    -E 'sh -c "gsettings set org.gnome.desktop.screensaver lock-enabled false; exec /usr/libexec/phosh --unlocked"'
/mnt/asl/opt/graphics/bin/asl-desktop-session kwin_wayland --drm --xwayland --exit-with-session=qterminal
/mnt/asl/opt/graphics/bin/asl-desktop-session gnome-shell --wayland --display-server
```

主机 Docker CLI 构建与打开全屏显示器的步骤见[运行指南](../../guide/running.md)。
