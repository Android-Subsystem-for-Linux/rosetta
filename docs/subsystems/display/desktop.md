# 原生桌面、输入法与剪贴板接入

[文档目录](../../README.md) · [显示与图形架构](architecture.md) · [渲染栈](rendering.md) · [真机性能与开销](../../results/graphics-and-desktop.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/display/` · `guest/graphics/agent/` · `guest/graphics/assets/` · `contracts/dbus/` · `runtime/core/go/sentry/pkg/sentry/extensions/vinput/`

**容器内的未修改原生 Linux 桌面合成器（Phosh / `phoc`、Plasma Mobile / `kwin_wayland`、GNOME Shell / `mutter`、`sway`、`labwc` 等）直接通过标准 Linux 内核设备接口（`/dev/dri/card0` Atomic KMS、`/dev/input/event0..3`、`sysfs`、`udev` 与 `org.freedesktop.login1`）独占整块屏幕运行。** 宿主 `DisplayTrade` 不运行 Wayland 合成器，而是通过 `KmsServer`、`InputHub` 与 `AgentBridge` 提供虚拟硬件与原生 Android 输入法/剪贴板/防休眠桥接；整体呈现与同步机制见[显示与图形架构](architecture.md)。

```mermaid
flowchart TB
    subgraph Compositors["容器内未修改原生桌面（通过 /mnt/asl/opt/graphics/bin/asl-desktop-session 启动）"]
        P["Phosh（phoc / wlroots）<br/>zwp_input_method_v2 · ext/wlr_data_control · OSK0"]
        K["Plasma Mobile（KWin 6）<br/>asl-ime.desktop（zwp_input_method_v1）· ext/wlr_data_control"]
        G["GNOME Shell（Mutter）<br/>IBus（asl-ime）· asl-bridge@asl.local"]
        X["原生 Xwayland<br/>glamor 硬件加速 · XIM（@im=asl）"]
    end
    subgraph Devices["Sentry 虚拟内核设备与 udev"]
        DRM["/dev/dri/card0（4 平面 Atomic KMS · EDID 1.4 · link-status 热插拔）"]
        INP["/dev/input/event0..3（触控 · 键盘 · 鼠标 · 绝对指点）"]
        SYS["/sys/class/{drm,input} · /run/udev/{control,data/*} · NETLINK_KOBJECT_UEVENT"]
    end
    subgraph Agent["asl-guest-agent（0% 空闲 CPU）"]
        L1["--session-broker<br/>最小 org.freedesktop.login1 + TakeDevice"]
        BR["--desktop / --kwin-im / --ibus<br/>IME · 光标/遮挡 · 双向剪贴板 · 输出管理 · XIM"]
    end
    Compositors --> DRM & INP & SYS
    Compositors <--> L1 & BR
    BR <-->|"P2P D-Bus dev.asl.DisplayAgent1（/mnt/asl/run/display/agent）"| HostAB["宿主 AgentBridge → Android IME / ClipboardManager"]
```

## 虚拟 DRM/KMS 与动态热插拔（`/dev/dri/card0`）

Sentry `virtgpu`（`runtime/core/go/sentry/pkg/sentry/extensions/virtgpu/`）与宿主 `KmsServer`（`runtime/display/rust/server/src/kms/`）共同实现标准 Linux Atomic KMS 驱动（`virtio_gpu` 平台设备）：

| 能力面 | 实现细节 |
| --- | --- |
| **设备与主控** | `/dev/dri/card0`（`226:0`，`DRM_IOCTL_SET_MASTER`/`DROP_MASTER`、`GETMAGIC`/`AUTH_MAGIC`、`Epollable` 异步事件队列）与 `/dev/dri/renderD128`（`226:128`）同挂于 `/sys/devices/platform/virtio_gpu/drm/`，共享 GEM/PRIME/syncobj 表 |
| **拓扑与平面** | 1× `Connector`（`DSI-1`，连接状态、双方向标准模式列表 `(w, h)` 首选 + `(h, w)` 次选、128 字节标准 EDID 1.4、`DPMS`、`link-status`、`panel orientation`）、1× `Encoder`、1× `CRTC`（`ACTIVE`、`MODE_ID`、`OUT_FENCE_PTR`、`DRM_EVENT_FLIP_COMPLETE`/`VBLANK`/`CRTC_SEQUENCE`）、4× `Plane`（1 `Primary` + 2 `Overlay` + 1 `Cursor`，含 `IN_FENCE_FD`、`FB_DAMAGE_CLIPS`、`ALPHA`、`pixel blend mode`、`HOTSPOT_X`/`Y` 与 `IN_FORMATS` 硬件探测格式表） |
| **初始模式** | `DisplayTrade` 启动即读取 Android 默认显示物理像素、刷新率（mHz）、毫米尺寸与缩放比作为初始 `KmsDisplayConfig`，保证合成器在打开显示界面前即按设备原生分辨率（如 `1080×2400 @ 120 Hz`）与 HiDPI 物理尺寸完成首帧模式设置 |
| **动态旋转（wlroots 原地切换）** | 屏幕尺寸、旋转或缩放变更时，`KmsServer` 同步经 `KMS_EVENT_DISPLAY_CHANGED`（含 `KMS_DISPLAY_FLAG_OUTPUT_MGR_ACTIVE`）与 `AgentBridge` `DisplayConfig` 通知客体：绑定 `zwlr_output_manager_v1` 的合成器（Phosh/`phoc`、`sway`、`labwc`）由 `asl-guest-agent` 在 `DSI-1` 上原地切换横竖屏模式与 1/120 量化缩放，Sentry 保持 `link-status = Good (0)` 避免拆毁活跃输出 |
| **动态旋转（KWin / Mutter 热插拔）** | 未启用 `zwlr_output_manager_v1` 的合成器由 Sentry 更新 EDID 与 `/sys/class/drm/card0-DSI-1/{modes,edid}`、在活跃 CRTC 置位标准 DRM `link-status = Bad (1)`（下次 `ALLOW_MODESET` 提交清零回 `Good`），并向 `NETLINK_KOBJECT_UEVENT` 组 1（kernel ASCII）与组 2（`libudev` 40 B 二进制头 + `0xfeedcafe` + MurmurHash2 + Tag Bloom 滤镜）广播 `HOTPLUG=1` |
| **缓冲零拷贝与 2D Dumb** | 3D 与外部视频/摄像头 GEM `ADDFB2` 经 gfxstream AHB 解析器与 `ImportedAhbStore` 零拷贝直接交由 HWC Overlay；`CREATE_DUMB` 经 `Native2dStore` 惰性 3 槽 AHB 上传并响应 `DIRTYFB` |

## 4 节点 `evdev` 输入与 `udev` 静态发现

Sentry `vinput`（`runtime/core/go/sentry/pkg/sentry/extensions/vinput/`）与宿主 `InputHub`（`runtime/display/rust/server/src/kms/input.rs`）暴露 4 个标准 `libinput` 设备，配合真实 `/sys/class/input/event0..3`、`SYSFS_MAGIC` 能力位掩码与只读 `/run/udev/{control,data/c13:64..67}`（后挂载于 `spec.Mounts` 之后，不被 `--tmpfs /run` 遮蔽）；`vinput` 在 `translateEventTime` 中将宿主单调事件时间戳按宿主当前时刻与客体内核 `CLOCK_MONOTONIC` / `CLOCK_REALTIME` 精确平移（限定最大滞后 100 ms 并对每个打开句柄保单调），确保客体 `libinput` 定时器零时钟漂移告警：

| 节点 | 设备名 | 类型与坐标契约 |
| --- | --- | --- |
| `/dev/input/event0`（`13:64`） | `asl-touchscreen` | 10 点多点触控（`ABS_MT_SLOT`/`TOOL_TYPE`/`TRACKING_ID`/`POSITION_X`/`Y`，`0..65535` 归一化坐标，`INPUT_PROP_DIRECT`，分辨率按宿主真实屏幕毫米动态同步；被 Android 取消的触点先改标 `MT_TOOL_PALM` 再抬起，`libinput` 据此上报触摸取消而非一次点击） |
| `/dev/input/event1`（`13:65`） | `asl-keyboard` | 标准 Linux 键码全键盘（含硬件键盘与远控组合键/修饰键） |
| `/dev/input/event2`（`13:66`） | `asl-mouse` | 相对位移鼠标 + 高精度滚轮（`REL_X`/`Y`/`WHEEL`/`HWHEEL`/`WHEEL_HI_RES`/`HWHEEL_HI_RES`，服务触控板模式与硬件外设鼠标） |
| `/dev/input/event3`（`13:67`） | `asl-tablet` | 绝对坐标指针（`ABS_X`/`Y` `0..65535`，服务触控指针模式） |

Android 侧基于 `runtime/display/{kotlin,rust}/client`（`DisplayActivity` 内部封装 Jetpack `GameActivity` 4.4.2，`DisplayClient` 与直出 UniFFI `DisplayInputClient` 驱动 `libasl.display.client.so`）直接在 `ALooper` 线程消费 `GameActivityMotionEvent`、`GameActivityKeyEvent` 与 `GameTextInput` 状态：支持 **多点直触（默认）**、**触控板** 与 **触控指针** 三种触控模式、1.0×–4.0× 双指缩放平移（含 1.0× 软键盘避让垂直平移，自动同步反向映射触控与指针坐标）及多指手势，并经 `DisplayControl.openInputChannel()` 返回的 `AF_UNIX SOCK_SEQPACKET` 描述符直接批量投递二进制 `evdev` 帧至宿主 `InputHub`（零热路径 JNI / Binder 往返）；中文与 Emoji 软键盘输入由 `GameTextInput` 回调即时唤醒 `ALooper` 后按 `diff` 转为原子 `IME` 预编辑/原位替换/提交/退格/回车事件（区分硬/软 sentinel 重置避免异步 UI 回调竞态重复）经 `AgentBridge` 送达 `asl-guest-agent`。

## 全面屏：挖孔、系统手势与旋转

**默认以纯黑挖孔边距避开前置摄像头（可在显示设置切换为铺满屏幕），客体既不会把面板放在挖孔下，也不会把 Android 系统边缘手势当成自己的输入。** 几何只由前台客户端的 `DisplayEdgeTracker`（`runtime/display/kotlin/client`）产生一次：它把 `DisplayActivity.windowEdges`（`displayCutout`、`systemGestures`、`mandatorySystemGestures` 三类 insets）与当前 Surface 尺寸配对，再分发给三个消费方。

```mermaid
flowchart LR
    Insets["DisplayActivity.windowEdges<br/>+ displaySurface"] --> Tracker["DisplayEdgeTracker<br/>（主线程合帧，尺寸配对后才发布）"]
    Tracker -- "Surface 边距（避开挖孔）" --> SV["SurfaceView 布局（纯黑衬底）"]
    Tracker -- "SurfaceEdges（挖孔 + 28–32 dp 手势带）" --> Guard["libasl.display.client.so<br/>EdgeGuard"]
    Tracker -- "updateSafeArea（铺满时为物理挖孔）" --> Bridge["DisplayTrade → AgentBridge<br/>SafeArea 信号 / GetInitialState"]
    Bridge --> Zones["asl-guest-agent<br/>overlay 层 layer-shell 独占区"]
```

| 问题 | 机制 | 行为 |
| --- | --- | --- |
| **边缘手势冲突**（手势导航的上滑回桌面、侧滑返回，三键导航沉浸模式下的滑出系统栏） | `DisplayEdgeTracker` 对有活跃手势的边取窗口手势带 `clamp(systemGestures, 28 dp, 32 dp)`（覆盖 HyperOS 等略宽于 `systemGestures` 的底部手势区，同时截断隐藏三键导航栏 ~47 dp 避免吞掉边缘内容滚动）再扣除 Surface 边距下发至原生 `EdgeGuard`：首指按下先暂存，沿法线向内滑过 8 dp 或系统 `ACTION_CANCEL` 整段丢弃；轻点、沿边拖动或静止超过 300 ms 原样补发 | 客体收不到用户想交给 Android 的手势，边缘点击与长按照常生效（点击在抬起时送达）；区外触点零延迟直通。已转发触点被系统中途抢走时改标 `MT_TOOL_PALM`，客体收到 `wl_touch.cancel` |
| **挖孔区域适配** | `DisplayClient.CutoutMode` 提供两档：`AVOID`（默认，显示设置「避开挖孔」）在 `DisplayActivity.onApplyWindowInsets` 内同步把 `SurfaceView` 边距设为 `cutout` 并为根容器铺纯黑衬底；`EXTEND`（「铺满屏幕」）保持整屏扫描并经 `DisplayControl.updateSafeArea` → `dev.asl.DisplayAgent1.SafeArea` 仅下发物理挖孔安全区，`asl-guest-agent` 在 `overlay` 层映射透明零输入 `zwlr_layer_surface_v1` 独占区（IME 独占区只申请超出底边安全区的部分） | 默认 `AVOID` 下竖屏与双向横屏客体均拿到无挖孔矩形，Phosh / Plasma / GNOME / X11 与全屏应用零遮挡、无黑阶梯，且不因隐藏三键栏缩减桌面；`EXTEND` 下全屏视频/游戏铺满挖孔，支持的桌面面板仍避开摄像头 |
| **横竖屏切换与导航模式切换** | `DisplayActivity` 在 `onApplyWindowInsets` 中同步更新 `SurfaceView` 边距，`DisplayClient` 跳过与边距不匹配的中间尺寸避免旋转双次切模；`DisplayEdgeTracker` 在 `Dispatchers.Main` 上合并同帧 insets 与 `surfaceChanged`；显示期间窗口 `rotationAnimation = CROSSFADE`；横屏下控制中心/设置/快捷键抽屉自动切换为宽屏双栏布局，悬浮球只避让实际挖孔与可见导航栏 | 旋转时客体一次切模到位，淡入淡出代替拉伸旧画面，横屏抽屉免滚屏、悬浮球贴边不漂浮；运行中切换三键/手势导航触发 `LoadedApk.updateApplicationInfo` 重建 `SplitComponentFactory` 时经 `AppGlobals.application` 恢复 `DisplayDashboardActivity` |

## 软键盘输入框避让（自动抬升与原生安全区）

当 Android 软键盘及底部辅助键栏（`DisplayExtraKeysBar`）展开时，显示栈根据客体桌面能力自动选择零重排的宿主 GPU 视口垂直抬升（首帧贴合、光标移动 120 ms 平滑过渡，触控坐标自动反向对齐）或客体合成器原生 `exclusive_zone` 工作区收缩，避免输入框与光标被遮挡：

| 客体环境 / 协议 | 光标定位与避让机制 | 宿主视口行为 |
| --- | --- | --- |
| **GNOME Shell（`mutter`）** | `--ibus` 接收 IBus `SetCursorLocation` 屏幕坐标，配合扩展 `asl-bridge@asl.local` 上报的 `global.stage` 逻辑尺寸归一化上报 `ImeState.cursor_*` | 宿主以 1.0× 垂直视口平移（`pan_y`）抬升画面，留出 24 dp 底边距并保留顶部挖孔安全区 |
| **Plasma Mobile（`kwin_wayland` 6）** | `--kwin-im` 映射 1×1 零输入透明 `zwp_input_panel_surface_v1`（`set_overlay_panel`），由 KWin 6 脚本 `asl-cursor-tracker.js` 经 `org.asl.CursorTracker` 回传 KWin 定位的全局逻辑坐标与 `virtualScreenSize` | 宿主垂直视口抬升（横屏旋转时按新高度重算并保持抬升） |
| **wlroots（Sway / Hyprland / labwc）** | `--desktop` 通过 `wp_viewporter` 映射全屏零输入透明 `zwp_input_popup_surface_v2` 探测 `text_input_rectangle` 全局逻辑坐标 | 收到 `text_input_rectangle` 后由宿主垂直视口抬升 |
| **Phosh（`phoc`）** | `phoc` 不实现 `zwp_input_popup_surface_v2`，由 `asl-guest-agent` 依据宿主下发的 `ImeOcclusion` 底部遮挡比例映射底部零输入透明 `zwlr_layer_surface_v1` 独占区（`exclusive_zone`）并上报 `ImeInsetsState(reserved=true)`，原生收缩应用窗口与终端 | 竖屏宿主退让（`pan_y = 0`）杜绝与 Xwayland 窗口双重抬升；紧凑横屏可用高度不足 260 逻辑像素时客体自动撤回独占区，交由宿主视口抬升 |
| **Xwayland（`@im=asl`）** | 内嵌纯 Rust XIM 服务通过 `x11rb` `translate_coordinates` 将 `PreeditSpot` 换算为根窗口坐标并补齐基线下沿余量 | 宿主垂直视口抬升（Phosh 独占区生效时退让） |
| **无 IME / 终端 / 游戏等回退** | 未上报光标矩形且客体未保留独占区时，取 5 秒内的最近单指触控点作为回退锚点 | 宿主按锚点抬升并限制底边不越过键盘上沿，键盘关闭后立即复位 |

## `asl-guest-agent` 与三大桌面原生桥接

`guest/graphics/agent/` 编译为单一静态友好纯 Rust 二进制 `/mnt/asl/opt/graphics/bin/asl-guest-agent`，通过 P2P D-Bus（`dev.asl.DisplayAgent1`，由 `contracts/dbus` 与 `framework/dbus` 单源定义）直连 `/mnt/asl/run/display/agent`，基于单线程 Tokio（D-Bus / IBus / 宿主代理桥）与专用 `eventfd` + `poll()` 线程（Wayland / XIM）实现 **0.00% 空闲 CPU**：

| 子模式 | 协议与职责 | 适用场景 |
| --- | --- | --- |
| `--session-broker` | 在容器级 system D-Bus 注册最小 `org.freedesktop.login1`（`Manager`/`Seat`/`Session`、`TakeControl` 与限定白名单 `/dev/dri/card0` + `/dev/input/event0..3` 的 `TakeDevice`），生成 `/run/systemd/{seats,sessions,users}` 与 `/run/systemd/journal/stdout` 流转发（不创建 `/run/systemd/system`） | 所有无 systemd 容器内的 `libseat` / `wlroots` / `KWin` / `Mutter` 会话引导 |
| `--desktop=phosh` / `generic` | **IME**：`zwp_input_method_manager_v2`（单在途提交队列、纯提交合并与 `wl_display.sync` 屏障防 `done` serial 竞态）、`zwp_input_popup_surface_v2` 光标探测 / `zwlr_layer_surface_v1` 独占区回退、`zwp_virtual_keyboard_manager_v1`；<br/>**输出与系统**：`zwlr_output_manager_v1` 原地切模、`ext/zwlr_data_control_v1` 双向剪贴板、`sm.puri.OSK0` 软键盘开关与内嵌纯 Rust XIM（`@im=asl` 含根坐标光标追踪） | Phosh（`phoc`）、Sway、Hyprland、labwc 等 wlroots 合成器 |
| `--desktop=plasma` + `--kwin-im` | 桌面代理负责剪贴板与 XIM；`asl-ime.desktop`（`X-KDE-Wayland-VirtualKeyboard=true`）由 KWin 按私有 `WAYLAND_SOCKET` 拉起 `--kwin-im`，以 `zwp_input_method_v1` + 透明 `zwp_input_panel_v1` + KWin 6 脚本 `asl-cursor-tracker.js` 直连 `AgentBridge` 桥接 Android 输入法与光标坐标 | Plasma Mobile / `kwin_wayland` |
| `--desktop=gnome` + `--ibus` | `ibus-daemon` 加载 `/mnt/asl/opt/graphics/share/ibus/component/asl-ime.xml` 驱动 `--ibus` 引擎（中文/Emoji 预编辑、提交与光标位置上报）；GNOME Shell 扩展 `asl-bridge@asl.local` 通过会话总线 `org.asl.DisplayBridge` 完成舞台尺寸、双向剪贴板与手动软键盘开关同步（抑制 GNOME 内置软键盘并转发至宿主） | GNOME Shell / `mutter` |

## 桌面启动脚本

使用随包提供的统一入口 `/mnt/asl/opt/graphics/bin/asl-desktop-session` 启动任意原生桌面，脚本自动完成：

1. 启动容器内独立 `dbus-daemon --system`（通过 `/run/asl/system-dbus.conf` 放行非 root 会话调用 `org.freedesktop.login1`）与 `asl-guest-agent --session-broker`（按 `ASL_SESSION_UID` 生成匹配的 `/run/systemd/{seats,sessions,users}`）并等待 `org.freedesktop.login1` 就绪；
2. 导出标准图形/会话变量（`XDG_SESSION_TYPE=wayland`、`GTK_A11Y=none`、`WLR_DRM_DEVICES=/dev/dri/card0`、`KWIN_DRM_DEVICES=/dev/dri/card0`、`MUTTER_DEBUG_KMS_THREAD_TYPE=user`、`PULSE_SERVER` 等），并读取宿主在会话打开时写入的 `/mnt/asl/run/display/host.env`（宿主时区 `ASL_HOST_TZ`，未设 `TZ` 时自动导出），为 Phosh 注入透明折叠底栏样式；挖孔与手势带避让属于运行期状态，由 `asl-guest-agent` 按[全面屏](#全面屏挖孔系统手势与旋转)一节动态维护；
3. 按目标合成器自动配置 KWin `kwinrc`（`InputMethod=.../asl-ime.desktop`）与 `kscreenlockerrc`（禁用自动锁屏）或 GNOME Shell 扩展/IBus 输入源；若设置 `ASL_SESSION_USER`（如 `user`），调整 `XDG_RUNTIME_DIR` 与配置目录属主并通过 `setpriv --reuid --regid --init-groups` 降权后，在 `dbus-run-session` 内并行拉起 `asl-guest-agent --desktop=<kind>` 与桌面合成器。容器声明 `--label dev.asl.allow-suid=true` 时允许非 root 会话内免密使用 `sudo`。

常用启动方式示例（容器需带 `--label dev.asl.display=true`）：

```sh
# 1. 自动探测已安装的原生桌面（Phosh / Plasma Mobile / KWin / GNOME Shell）
/mnt/asl/opt/graphics/bin/asl-desktop-session

# 2. 直接启动解锁的 Phosh 移动桌面（推荐无 systemd 容器）
/mnt/asl/opt/graphics/bin/asl-desktop-session phoc -C /usr/share/phosh/phoc.ini \
    -E 'sh -c "gsettings set org.gnome.desktop.screensaver lock-enabled false; exec /usr/libexec/phosh --unlocked"'

# 3. 启动 Plasma Mobile / KWin 6 或 GNOME Shell
/mnt/asl/opt/graphics/bin/asl-desktop-session kwin_wayland --drm --xwayland --exit-with-session=qterminal
/mnt/asl/opt/graphics/bin/asl-desktop-session gnome-shell --wayland --display-server
```

## 现成桌面参考镜像

仓库随附两套基于未修改 Debian Trixie ARM64 的开箱即用非 root 移动桌面定义（均以 UID 1000 `user` 运行会话、配置免密 `sudo`、移除无 FUSE 与无对应容器硬件的后台常驻服务如 `portal.Documents`、`localsearch-3`/`Tracker3`、`gvfs-{afc,gphoto2,goa,mtp,udisks2}`、`evolution-dataserver`、硬件无关 `gsd-*`、`baloo`、`powerdevil` 与 `kmtpd5`，并声明 `dev.asl.display=true`、`dev.asl.audio=true` 与 `dev.asl.allow-suid=true` 标签）：

- **Phosh 桌面**（[`tests/desktop/phosh/Dockerfile`](../../../tests/desktop/phosh/Dockerfile)）：内置 `phoc`、`phosh-core`、`xwayland`、`gnome-console`、`gnome-text-editor`、`gnome-calculator`、`nautilus` 与中文/Emoji 字体；
- **Plasma Mobile 桌面**（[`tests/desktop/plasma-mobile/Dockerfile`](../../../tests/desktop/plasma-mobile/Dockerfile)）：基于现代非 `wlroots` 合成器 `kwin_wayland` 6 + `plasma-mobile`，内置 `dolphin`、`qmlkonsole`、`konsole`、`kalk`、`kwrite`、`breeze-icon-theme`、`qt6-svg-plugins`、`xwayland` 与中文/Emoji 字体，自动协商 `ABGR8888`/`XBGR8888` 命中 Tier 1 `AslLayer-0` 与硬件光标 `AslLayer-3` 直扫。

```sh
# 1. 启动主机 Docker 隧道
bazel-bin/devtools/python/cli/devtools --device "$DEVICE_SERIAL" docker &

# 2. 在目标设备上构建并启动 Plasma Mobile（或替换为 tests/desktop/phosh）
docker --context asl build -t rosetta-plasma-mobile:trixie tests/desktop/plasma-mobile
docker --context asl run -d --name rosetta-plasma rosetta-plasma-mobile:trixie
```

启动后在手机 App 容器列表中点击「打开显示器」即可进入全屏桌面（需已安装 `split_display` Split APK 或全量单包；未安装 `split_display` 时触发 `FeatureNotInstalledException`）。
