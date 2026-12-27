# 原生桌面、输入法与剪贴板接入

[文档目录](../../README.md) · [显示与图形架构](architecture.md) · [渲染栈](rendering.md) · [真机性能与开销](../../results/graphics-and-desktop.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/graphics/` · `app/graphics/` · `guest/graphics/agent/` · `guest/graphics/assets/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/vinput/`

**容器内的未修改原生 Linux 桌面合成器通过标准 Linux 内核设备接口独占整块屏幕运行。** 宿主 `GraphicsService` 经 `KmsServer`、`InputHub` 与 `AgentBridge` 提供虚拟硬件及 Android 原生输入法、剪贴板与防休眠桥接，整体呈现与同步机制见[图形与显示架构](architecture.md)。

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
    BR <-->|"P2P D-Bus dev.asl.GraphicsAgent1（/mnt/asl/run/graphics/agent）"| HostAB["宿主 AgentBridge → Android IME / ClipboardManager"]
```

## 虚拟 DRM/KMS 与动态热插拔（`/dev/dri/card0`）

Sentry `virtgpu`（`runtime/sentry/go/pkg/sentry/extensions/virtgpu/`）与宿主 `KmsServer`（`runtime/graphics/rust/server/src/kms/`）共同实现标准 Linux Atomic KMS 驱动（`virtio_gpu` 平台设备）：

| 能力面 | 实现细节 |
| --- | --- |
| **设备与主控** | `/dev/dri/card0`（`226:0`）与 `/dev/dri/renderD128`（`226:128`）同挂于 `/sys/devices/platform/virtio_gpu/drm/`，共享 GEM、PRIME 与 syncobj 表；支持 `SET_MASTER` / `DROP_MASTER`、`GETMAGIC` / `AUTH_MAGIC` 与 `Epollable` 异步事件队列 |
| **拓扑与平面** | 1× `Connector`（`DSI-1`，含 128 B EDID 1.4 与横竖屏双模式）、1× `Encoder`、1× `CRTC` 与 4× `Plane`（`Primary` + 2×`Overlay` + `Cursor`） |
| **初始模式** | `GraphicsService` 启动即读取 Android 默认显示的物理像素、刷新率（mHz）、毫米尺寸与缩放比作为初始 `KmsDisplayConfig`，保证合成器在打开显示界面前即按原生分辨率与 HiDPI 物理尺寸完成首帧模式设置 |
| **wlroots 原地旋转** | 绑定 `zwlr_output_manager_v1` 的合成器（Phosh、`sway`、`labwc`）由 `asl-guest-agent` 在 `DSI-1` 上原地切换横竖屏模式与 1/120 量化缩放，Sentry 保持 `link-status = Good (0)` 不拆毁活跃输出 |
| **KWin / Mutter 热插拔** | 未启用 `zwlr_output_manager_v1` 的合成器由 Sentry 更新 EDID 与 sysfs 模式、置位 `link-status = Bad (1)`（下次 `ALLOW_MODESET` 提交清零回 `Good`），并向 `NETLINK_KOBJECT_UEVENT` 组 1 与组 2 广播 `HOTPLUG=1` |
| **零拷贝与 2D Dumb** | 3D 与外部视频/摄像头 GEM `ADDFB2` 经 gfxstream AHB 解析器与 `ImportedAhbStore` 零拷贝直交 HWC Overlay；`CREATE_DUMB` 经 `Native2dStore` 惰性 4 槽环 AHB（按脏区追踪，稳态 2 槽）上传并响应 `DIRTYFB` |

- **KMS 属性覆盖**：`Connector` 提供 `DPMS`、`link-status` 与 `panel orientation`；`CRTC` 提供 `ACTIVE`、`MODE_ID`、`OUT_FENCE_PTR` 以及 `FLIP_COMPLETE` / `VBLANK` / `CRTC_SEQUENCE` 事件；4 个 `Plane` 完整暴露 `IN_FENCE_FD`、`FB_DAMAGE_CLIPS`、`ALPHA`、`pixel blend mode`、`HOTSPOT_X` / `Y` 与硬件探测的 `IN_FORMATS` 表。
- **双组 uevent 编码**：热插拔向 `NETLINK_KOBJECT_UEVENT` 组 1 投递内核 ASCII 事件，同时向组 2 投递兼容 `libudev` 的 40 B 二进制头（含 `0xfeedcafe` 魔数、MurmurHash2 与 Tag Bloom 滤镜）。

## 4 节点 `evdev` 输入与 `udev` 静态发现

Sentry `vinput`（`runtime/sentry/go/pkg/sentry/extensions/vinput/`）与宿主 `InputHub`（`runtime/graphics/rust/server/src/kms/input.rs`）暴露 4 个标准 `libinput` 设备，配合 `/sys/class/input/event0..3`、`SYSFS_MAGIC` 能力位掩码与只读 `/run/udev/{control,data/c13:64..67}`（后挂载于 `spec.Mounts` 之后，不被 `--tmpfs /run` 遮蔽）。`vinput` 在 `translateEventTime` 中将宿主单调时间戳按宿主当前时刻与客体 `CLOCK_MONOTONIC` / `CLOCK_REALTIME` 精确平移，限定最大滞后 100 ms 并对每个打开句柄保单调，避免客体 `libinput` 时钟漂移告警。

| 节点 | 设备名 | 类型与坐标契约 |
| --- | --- | --- |
| `/dev/input/event0`（`13:64`） | `asl-touchscreen` | 10 点多点触控（`ABS_MT_SLOT` / `TOOL_TYPE` / `TRACKING_ID` / `POSITION_X` / `Y`，`0..65535` 归一化坐标，`INPUT_PROP_DIRECT`），分辨率按宿主真实屏幕毫米动态同步 |
| `/dev/input/event1`（`13:65`） | `asl-keyboard` | 标准 Linux 键码全键盘，覆盖硬件键盘与远控组合键/修饰键 |
| `/dev/input/event2`（`13:66`） | `asl-mouse` | 相对位移鼠标与高精度滚轮（`REL_X` / `Y` / `WHEEL` / `HWHEEL` / `WHEEL_HI_RES` / `HWHEEL_HI_RES`），服务触控板模式与外设鼠标 |
| `/dev/input/event3`（`13:67`） | `asl-tablet` | 绝对坐标指针（`ABS_X` / `Y` 范围 `0..65535`），服务触控指针模式 |

被 Android 取消的触点会先改标 `MT_TOOL_PALM` 再抬起，`libinput` 据此上报 `wl_touch.cancel` 而非一次误点击。Android 前台输入管线位于 `runtime/graphics/{kotlin,rust}/client`（`DisplayActivity`、`DisplayClient` 与直出 UniFFI `DisplayInputClient` 驱动 `libasl.graphics.client.so`），在 `ALooper` 线程原生消费 `GameActivityMotionEvent`、`GameActivityKeyEvent` 与 `GameTextInput`：

- **输入传输（`SOCK_SEQPACKET`）**：经 `GraphicsControl.openInputChannel()` 获取 `AF_UNIX SOCK_SEQPACKET` 描述符，直接从原生 `ALooper` 批量投递二进制 `evdev` 帧至宿主 `InputHub`，热路径零 JNI 与 Binder 往返。
- **触控与缩放模式**：支持**多点直触（默认）**、**触控板**与**触控指针**三种模式，以及 1.0×–4.0× 双指缩放平移和多指手势；1.0× 软键盘避让垂直平移也会自动反向映射触控与指针坐标。
- **`GameTextInput` IME 闭环**：软键盘中文与 Emoji 输入由 `GameTextInput` 回调即时唤醒 `ALooper`，按文本 `diff` 转为原子 `IME` 预编辑、原位替换、提交、退格或回车事件，经 `AgentBridge` 送达 `asl-guest-agent`；区分硬/软 sentinel 重置以杜绝异步 UI 回调竞态重复。

## 全面屏：挖孔、系统手势与旋转

**默认以纯黑挖孔边距避开前置摄像头，客体既不会把面板放在挖孔下，也不会把 Android 系统边缘手势误认为自身输入。** 可在显示设置中切换为「铺满屏幕」。几何统一由前台客户端的 `DisplayEdgeTracker`（`runtime/graphics/kotlin/client`）产生一次：将 `DisplayActivity.windowEdges`（`displayCutout`、`systemGestures`、`mandatorySystemGestures`）与当前 Surface 尺寸配对后分发给三个消费方。

```mermaid
flowchart LR
    Insets["DisplayActivity.windowEdges<br/>+ displaySurface"] --> Tracker["DisplayEdgeTracker<br/>（主线程合帧，尺寸配对后才发布）"]
    Tracker -- "Surface 边距（避开挖孔）" --> SV["SurfaceView 布局（纯黑衬底）"]
    Tracker -- "SurfaceEdges（挖孔 + 28–32 dp 手势带）" --> Guard["libasl.graphics.client.so<br/>EdgeGuard"]
    Tracker -- "updateSafeArea（铺满时为物理挖孔）" --> Bridge["GraphicsService → AgentBridge<br/>SafeArea 信号 / GetInitialState"]
    Bridge --> Zones["asl-guest-agent<br/>overlay 层 layer-shell 独占区"]
```

| 场景 | 核心机制 | 实际效果 |
| --- | --- | --- |
| **边缘手势冲突** | `DisplayEdgeTracker` 对有活跃手势的边取 `clamp(systemGestures, 28 dp, 32 dp)` 并扣除 Surface 边距下发至 `EdgeGuard`；首指按下先暂存，法向内滑超 8 dp 或收到 `ACTION_CANCEL` 则整段丢弃 | 客体收不到交给 Android 的系统边缘手势；区外触点零延迟直通，边缘轻点、沿边拖动或静止超 300 ms 原样补发 |
| **挖孔区域适配** | `DisplayClient.CutoutMode` 提供两档：`AVOID`（默认）在 `onApplyWindowInsets` 中将 `SurfaceView` 边距设为 `cutout` 并铺纯黑衬底；`EXTEND` 整屏扫描并经 `SafeArea` 仅下发物理挖孔安全区 | `AVOID` 下横竖屏均给出无挖孔矩形，各类桌面与全屏应用零遮挡；`EXTEND` 下全屏画面铺满挖孔，`asl-guest-agent` 在 `overlay` 层建立透明零输入独占区供桌面面板避让 |
| **横竖屏与导航模式切换** | `DisplayActivity` 在 `onApplyWindowInsets` 同步更新边距，`DisplayClient` 跳过未匹配中间尺寸，`DisplayEdgeTracker` 在主线程合并同帧 insets 与 `surfaceChanged`，窗口启用 `CROSSFADE` 旋转动画 | 旋转时客体一次切模到位，淡入淡出代替画面拉伸；IME 独占区仅申请超出底边安全区的部分，避免重复扣减 |

- **手势带边界**：28–32 dp 夹逼同时覆盖略宽于 `systemGestures` 的底部手势区（如 HyperOS），并截断隐藏三键导航栏约 47 dp 的宽带，防止吞掉边缘内容滚动。已转发触点被系统中途抢走时仍改标 `MT_TOOL_PALM` 通知客体取消。
- **前台界面与导航模式恢复**：横屏控制中心双栏布局与悬浮球避让见[应用界面与启动管线](../../architecture/app-ui.md)；运行中切换三键/手势导航触发 `LoadedApk.updateApplicationInfo` 重建 `SplitComponentFactory` 时，由 `ProcessContext.application` 恢复 `DisplayDashboardActivity`。

## 软键盘输入框避让（自动抬升与原生安全区）

当 Android 软键盘及底部辅助键栏（`DisplayExtraKeysBar`）展开时，显示栈根据客体桌面能力自动选择宿主 GPU 视口垂直抬升或客体合成器原生 `exclusive_zone` 收缩，避免输入框与光标被遮挡。宿主视口抬升首帧贴合、光标移动 120 ms 平滑过渡，并自动反向对齐触控坐标。

| 客体环境 / 协议 | 光标定位与避让机制 | 宿主视口行为 |
| --- | --- | --- |
| **GNOME Shell（`mutter`）** | `--ibus` 接收 IBus `SetCursorLocation` 屏幕坐标，配合 `asl-bridge@asl.local` 上报的 `global.stage` 逻辑尺寸归一化上报 `ImeState.cursor_*` | 1.0× 垂直视口平移（`pan_y`）抬升画面，留出 24 dp 底边距并保留顶部挖孔安全区 |
| **Plasma Mobile（`kwin_wayland` 6）** | `--kwin-im` 映射 1×1 零输入透明 `zwp_input_panel_surface_v1`（`set_overlay_panel`），由 KWin 6 脚本 `asl-cursor-tracker.js` 经 `org.asl.CursorTracker` 回传全局逻辑坐标与 `virtualScreenSize` | 宿主垂直视口抬升，横屏旋转时按新高度重算并保持抬升 |
| **wlroots（Sway / Hyprland / labwc）** | `--desktop` 通过 `wp_viewporter` 映射全屏零输入透明 `zwp_input_popup_surface_v2`，探测 `text_input_rectangle` 全局逻辑坐标 | 收到光标矩形后由宿主垂直视口抬升 |
| **Phosh（`phoc`）** | `asl-guest-agent` 依据宿主下发的 `ImeOcclusion` 底部遮挡比例映射底部零输入透明 `zwlr_layer_surface_v1` 独占区，并上报 `ImeInsetsState(reserved=true)` 原生收缩窗口 | 竖屏宿主退让（`pan_y = 0`）杜绝双重抬升；紧凑横屏可用高度不足 260 逻辑像素时客体撤回独占区，交由宿主视口抬升 |
| **Xwayland（`@im=asl`）** | 内嵌纯 Rust XIM 服务通过 `x11rb` `translate_coordinates` 将 `PreeditSpot` 换算为根窗口坐标并补齐基线下沿余量 | 宿主垂直视口抬升；Phosh 独占区生效时自动退让 |
| **无 IME / 终端 / 游戏等回退** | 未上报光标矩形且客体未保留独占区时，取 5 秒内的最近单指触控点作为回退锚点 | 宿主按锚点抬升并限制底边不越过键盘上沿，键盘关闭后立即复位 |

## `asl-guest-agent` 与三大桌面原生桥接

`guest/graphics/agent/` 编译为单一纯 Rust 二进制 `/mnt/asl/opt/graphics/bin/asl-guest-agent`，通过 P2P D-Bus（`dev.asl.GraphicsAgent1`，由 `contracts/dbus` 与 `framework/dbus` 单源定义）直连 `/mnt/asl/run/graphics/agent`。进程基于单线程 Tokio（D-Bus / IBus / 宿主代理桥）与专用 `eventfd` + `poll()` 线程（Wayland / XIM）实现 **0.00% 空闲 CPU**：

| 子模式 | 协议与职责 | 适用场景 |
| --- | --- | --- |
| `--session-broker` | 在容器级 system D-Bus 注册最小 `org.freedesktop.login1`（`Manager` / `Seat` / `Session`、`TakeControl` 与白名单 `TakeDevice`），生成 `/run/systemd/{seats,sessions,users}` 与 journal stdout 转发，不创建 `/run/systemd/system` | 无 systemd 容器内的 `libseat`、`wlroots`、`KWin` 与 `Mutter` 会话引导 |
| `--desktop=phosh` / `generic` | 桥接 `zwp_input_method_manager_v2`、`zwp_input_popup_surface_v2` / `zwlr_layer_surface_v1` 独占区、`zwp_virtual_keyboard_manager_v1`、`zwlr_output_manager_v1`、`ext/zwlr_data_control_v1`、`sm.puri.OSK0` 与内嵌 Rust XIM（`@im=asl`） | Phosh（`phoc`）、Sway、Hyprland、labwc 等 wlroots 合成器 |
| `--desktop=plasma` + `--kwin-im` | 桌面代理负责剪贴板与 XIM；KWin 按 `asl-ime.desktop` 经私有 `WAYLAND_SOCKET` 拉起 `--kwin-im`，结合 `zwp_input_method_v1`、透明 `zwp_input_panel_v1` 与 `asl-cursor-tracker.js` 桥接输入法与光标位置 | Plasma Mobile / `kwin_wayland` 6 |
| `--desktop=gnome` + `--ibus` | `ibus-daemon` 加载 `asl-ime.xml` 驱动 `--ibus` 引擎；GNOME Shell 扩展 `asl-bridge@asl.local` 经会话总线 `org.asl.DisplayBridge` 同步舞台尺寸、双向剪贴板与手动软键盘开关，同时抑制 GNOME 内置软键盘 | GNOME Shell / `mutter` |

- `TakeDevice` 白名单严格限定为 `/dev/dri/card0`（`226:0`）、`/dev/dri/renderD128`（`226:128`）与 `/dev/input/event0..31`（`13:64..95`）；`zwp_input_method_manager_v2` 采用单在途提交队列、纯提交合并与 `wl_display.sync` 屏障，消除 `done` serial 竞态；`asl-ime.desktop` 通过 `X-KDE-Wayland-VirtualKeyboard=true` 注册，`asl-ime.xml` 位于 `/mnt/asl/opt/graphics/share/ibus/component/`。

## 桌面启动脚本

使用随包提供的统一入口 `/mnt/asl/opt/graphics/bin/asl-desktop-session` 启动任意原生桌面，脚本自动完成三步引导：

1. **会话总线与 `login1`**：启动容器内独立 `dbus-daemon --system`（通过 `/run/asl/system-dbus.conf` 放行非 root 会话调用 `org.freedesktop.login1`）与 `asl-guest-agent --session-broker`，按 `ASL_SESSION_UID` 生成 `/run/systemd/{seats,sessions,users}` 并等待 `login1` 就绪。
2. **环境变量与宿主时区**：导出 `XDG_SESSION_TYPE=wayland`、`GTK_A11Y=none`、`WLR_DRM_DEVICES=/dev/dri/card0`、`KWIN_DRM_DEVICES=/dev/dri/card0`、`MUTTER_DEBUG_KMS_THREAD_TYPE=user`、`PULSE_SERVER` 与 `MG_DIR_PATH` 等标准变量；读取 `/mnt/asl/run/graphics/host.env` 中的宿主时区 `ASL_HOST_TZ`（未设 `TZ` 时自动导出），并为 Phosh 注入透明折叠底栏样式。挖孔与手势带避让属于运行期状态，由 `asl-guest-agent` 按[全面屏](#全面屏挖孔系统手势与旋转)动态维护。
3. **合成器配置与降权启动**：自动写入 KWin `kwinrc` / `kscreenlockerrc` 或启用 GNOME Shell 扩展与 IBus 输入源；若设置 `ASL_SESSION_USER`（如 `user`），调整目录属主并经 `setpriv --reuid --regid --init-groups` 降权，在 `dbus-run-session` 内并行拉起 `asl-guest-agent --desktop=<kind>` 与合成器。声明 `--label dev.asl.allow-suid=true` 时允许非 root 会话免密使用 `sudo`。

常用启动方式示例（容器需带 `--label dev.asl.graphics=true`）：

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

仓库随附两套基于未修改 Debian Trixie ARM64 的非 root 移动桌面定义，均以 UID 1000 `user` 运行会话、配置免密 `sudo`，并声明 `dev.asl.graphics=true`、`dev.asl.audio=true` 与 `dev.asl.allow-suid=true` 标签：

- **Phosh 桌面**（[`tests/desktop/phosh/Dockerfile`](../../../tests/desktop/phosh/Dockerfile)）：内置 `phoc`、`phosh-core`、`xwayland`、`gnome-console`、`gnome-text-editor`、`gnome-calculator`、`nautilus` 与中文/Emoji 字体。
- **Plasma Mobile 桌面**（[`tests/desktop/plasma-mobile/Dockerfile`](../../../tests/desktop/plasma-mobile/Dockerfile)）：基于 `kwin_wayland` 6 + `plasma-mobile`，内置 `dolphin`、`qmlkonsole`、`konsole`、`kalk`、`kwrite`、`breeze-icon-theme`、`qt6-svg-plugins`、`xwayland` 与中文/Emoji 字体，自动协商 `ABGR8888` / `XBGR8888` 命中 Tier 1 `AslLayer-0` 与硬件光标 `AslLayer-3` 直扫。
- **轻量化裁剪**：两套镜像均移除无 FUSE 或无对应容器硬件的后台常驻服务（`portal.Documents`、`localsearch-3` / `Tracker3`、`gvfs-{afc,gphoto2,goa,mtp,udisks2}`、`evolution-dataserver`、硬件无关 `gsd-*`、`baloo`、`powerdevil` 与 `kmtpd5`）。

使用主机 Docker CLI 构建并启动上述镜像的完整步骤见[运行指南 — 使用 Docker CLI](../../guide/running.md#使用-docker-cli)。启动后在手机 App 容器列表中点击「打开显示器」即可进入全屏桌面（需已安装 `split_graphics` 或全量单包，未安装时抛出 `FeatureNotInstalledException`）。
