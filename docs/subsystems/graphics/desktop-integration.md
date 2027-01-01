# 原生桌面集成、KMS 热插拔与 `asl-guest-agent`

[文档目录](../../README.md) · [显示与图形总体架构](architecture.md) · [输入与外接投屏](input-and-external.md) · [客体渲染栈](rendering.md) · [桌面实测](../../results/desktop.md)

> 对应代码：`runtime/graphics/rust/server/` · `guest/graphics/agent/` · `guest/graphics/assets/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/virtgpu/`

**容器内未修改的原生 Linux 桌面合成器（Phosh、Plasma Mobile、GNOME Shell）可以直接以标准 DRM Master 身份独占 `/dev/dri/card0` 运行，不需要对合成器源码打任何补丁。** 容器里只需配套运行一个用 Rust 编写的轻量代理 `asl-guest-agent`：它通过 P2P D-Bus（`dev.asl.GraphicsAgent1`）与宿主通信，负责提供最小的 `login1` 会话管理、中文/Emoji 输入法、软键盘避让、双向剪贴板和分辨率热插拔桥接，空闲时保持 0% CPU 唤醒。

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
        INP["/dev/input/event0..6（7 节点 evdev）"]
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

---

## 1. 虚拟 DRM/KMS 热插拔

容器内看到的是一块标准的 `virtio_gpu` 虚拟显卡，桌面合成器可以像在真机上一样完成开机设模，并在手机旋转或外接屏切换分辨率时自动重排画面。

Sentry `virtgpu` 与宿主 `KmsServer` 共同暴露这套 Atomic KMS 平台设备：
- **设备节点与权限**：在 `/sys/devices/platform/virtio_gpu/drm/` 下挂载 `/dev/dri/card0` 与 `/dev/dri/renderD128`，支持 `SET_MASTER`/`DROP_MASTER`、`GETMAGIC`/`AUTH_MAGIC` 以及 `Epollable` 异步事件。
- **管线拓扑**：暴露 1× `Connector`（`DSI-1`）、1× `Encoder`、1× `CRTC` 以及 4× `Plane`（`Primary` + 2×`Overlay` + `Cursor`）。
- **属性与 EDID 能力**：完整支持 `DPMS`、`link-status`、`OUT_FENCE_PTR`、`IN_FENCE_FD`、`FB_DAMAGE_CLIPS` 与 `HOTSPOT_X,Y`；EDID 1.4 像素时钟上限设为 1500 MHz，可覆盖 4K@120Hz 以及 2K/带鱼屏 144Hz。

不同桌面合成器在首次设模和运行期切换分辨率时的处理路径如下：

| 机制 | 行为细节 |
|---|---|
| **初始模式与 2D Dumb** | `GraphicsService` 启动时立即根据 Android 默认屏幕的物理像素、刷新率（mHz）和缩放比下发初始 `KmsDisplayConfig`，保证合成器第一帧就按原生 HiDPI 模式显示。`CREATE_DUMB` 缓冲由 `Native2dStore` 惰性管理 4 槽 AHB（稳态使用 2 槽），按脏区增量上传并响应 `DIRTYFB` |
| **wlroots 原地切模** | 对于支持 `zwlr_output_manager_v1` 的合成器（Phosh、`sway`、`labwc`），由 `asl-guest-agent` 直接在 `DSI-1` 上原地切换横竖屏、外接分辨率预设与 1/120 量化缩放；Sentry 保持 `link-status = Good (0)`，不会拆毁当前活跃输出 |
| **KWin / Mutter 热插拔** | 当合成器未启用 `zwlr_output_manager_v1` 时，Sentry 会更新 EDID 与 sysfs，置位 `link-status = Bad (1)`（待下次带 `ALLOW_MODESET` 的提交再清回 `Good`），并向 `NETLINK_KOBJECT_UEVENT` 组 1（kernel ASCII）和组 2（`libudev` 40 B 二进制头，含 `0xfeedcafe`、MurmurHash2 与 Tag Bloom）广播 `HOTPLUG=1` |

---

## 2. 软键盘避让与 `asl-guest-agent` 桥接

在手机本机屏上展开 Android 软键盘和底部辅助键栏时，系统需要防止输入框被键盘盖住。ASL 会根据容器内桌面的能力自动选择避让策略：要么由宿主把画面按 1.0× 比例垂直向上抬升（首帧立即对齐，光标移动时以 120 ms 平滑过渡，并自动反向换算触控坐标），要么由容器内桌面通过原生 `exclusive_zone` 主动缩小可用视口。处于外接投屏伴侣模式时，系统会自动关闭视口抬升。

| 客体环境 / 协议 | 光标定位与避让机制 | 宿主视口行为 |
|---|---|---|
| **GNOME Shell（`mutter`）** | `--ibus` 接收 IBus `SetCursorLocation`，配合 `asl-bridge@asl.local` 上报舞台逻辑尺寸来归一化光标位置 | 宿主按 1.0× 垂直平移抬升，底部留 24 dp 边距并保留顶部挖孔安全区 |
| **Plasma Mobile（`kwin_wayland` 6）** | `--kwin-im` 映射 1×1 透明 `zwp_input_panel_surface_v1`，由 `asl-cursor-tracker.js` 回传全局逻辑坐标 | 宿主垂直抬升视口，屏幕旋转后按新高度重算 |
| **wlroots（Sway / Hyprland / labwc）** | `--desktop` 通过 `wp_viewporter` 配合透明 `zwp_input_popup_surface_v2` 探测 `text_input_rectangle` | 收到光标矩形后由宿主垂直抬升视口 |
| **Phosh（`phoc`）** | `asl-guest-agent` 按 `ImeOcclusion` 在底部映射 `zwlr_layer_surface_v1` 独占区，并上报 `ImeInsetsState(reserved=true)` | 竖屏时宿主退让（`pan_y = 0`）防止双重抬升；横屏下如果可用高度 < 260 逻辑像素，则改回宿主抬升 |
| **Xwayland（`@im=asl`）** | 内嵌的 XIM 服务端（用 Rust 编写）通过 `x11rb` 的 `translate_coordinates` 换算 `PreeditSpot` 根坐标 | 宿主垂直抬升（Phosh 独占区生效时自动退让） |
| **无 IME / 终端 / 游戏回退** | 没有光标坐标且无独占区时，取最近 5 s 内的单指触控点作为锚点 | 按该锚点抬升画面，且底边不超过键盘上沿；收起键盘后立即复位 |

`asl-guest-agent` 采用「单线程 Tokio（负责 D-Bus、IBus 与宿主桥接）+ 专用 `eventfd`/`poll()` 线程（负责 Wayland 与 XIM）」的事件循环结构，在空闲时保持 **0% CPU 占用**，按桌面环境分 4 种模式组合运行：

| 子模式 | 协议与职责 | 适用场景 |
|---|---|---|
| `--session-broker` | 在容器 system D-Bus 上注册最小 `org.freedesktop.login1`（提供 `TakeControl` 与白名单 `TakeDevice`），并生成 `/run/systemd/{seats,sessions,users}`（不创建 `/run/systemd/system`） | 无 systemd 容器内的 `libseat`、`wlroots`、`KWin` 与 `Mutter` |
| `--desktop=phosh` / `generic` | 桥接 `input_method_v2`、`layer_surface_v1`、`virtual_keyboard_v1`、`output_manager_v1`、`data_control_v1`、`sm.puri.OSK0` 以及内嵌 XIM | Phosh、`sway`、`Hyprland`、`labwc` |
| `--desktop=plasma` + `--kwin-im` | 桌面代理负责剪贴板与 XIM；KWin 按 `asl-ime.desktop` 通过 `WAYLAND_SOCKET` 拉起 `--kwin-im`，桥接 `input_method_v1` 与光标追踪 | Plasma Mobile / `kwin_wayland` 6 |
| `--desktop=gnome` + `--ibus` | `ibus-daemon` 加载 `asl-ime.xml` 驱动 `--ibus`；GNOME 扩展 `asl-bridge@asl.local` 负责同步舞台尺寸、剪贴板并抑制 GNOME 内置软键盘 | GNOME Shell / `mutter` |

为了确保安全与稳定，代理侧有以下三条固定护栏：
- **`TakeDevice` 白名单**：只放行 `/dev/dri/card0`（`226:0`）、`/dev/dri/renderD128`（`226:128`）和 `/dev/input/event0..31`（`13:64..95`），拒绝其他设备节点。
- **输入法防竞态**：`input_method_v2` 使用单请求队列加 `wl_display.sync` 屏障，消除 `done` 事件的 `serial` 错乱。
- **双向剪贴板上限**：宿主与容器的所有发送端（`GraphicsService`、`kms/agent.rs`、`DisplayClipboardSync`、`asl-guest-agent` 与 GNOME 扩展）统一强制 **128 KiB** 体积上限，且只允许同步 `text/*` 文本内容。

---

## 3. 桌面启动脚本与参考镜像

容器内无需手工拼凑 D-Bus、环境变量和降权命令，直接运行统一入口脚本 `/mnt/asl/opt/graphics/bin/asl-desktop-session`，它会自动完成三步引导：

1. **拉起会话总线与 `login1`**：启动容器独立的 `dbus-daemon --system` 与 `asl-guest-agent --session-broker`，并按 `ASL_SESSION_UID` 准备 `/run/systemd/{seats,sessions,users}`。
2. **导出环境变量与时区**：设置 `XDG_SESSION_TYPE=wayland`、`GTK_A11Y=none`、`WLR_DRM_DEVICES` 与 `KWIN_DRM_DEVICES=/dev/dri/card0`、`MUTTER_DEBUG_KMS_THREAD_TYPE=user`、`PULSE_SERVER` 以及 `MG_DIR_PATH`。如果容器未设置 `TZ`，则自动从 `/mnt/asl/run/graphics/host.env` 读取宿主时区 `ASL_HOST_TZ`。
3. **初始化触控板默认值与降权启动**：
   - 按桌面环境一次性写入 `asl-touchpad` 的轻点点击与自然滚动默认配置：`gnome`/`phosh` 由 `${XDG_CONFIG_HOME}/asl/touchpad-defaults-v1` 标记保护，仅首次写入 `gsettings` 的 `tap-to-click=true` 与 `natural-scroll=true`；`plasma` 同样做防重复写入，向 `kcminputrc` 的 `[Libinput][6900][22][asl-touchpad]` 写入 `NaturalScroll=true`；无物理按钮的触控板在 KWin 6、Sway 与 Hyprland 下由 `libinput` 零配置默认开启轻点点击。
   - 当设置了 `ASL_SESSION_USER` 时，通过 `setpriv --reuid --regid --init-groups` 降权启动桌面会话；搭配 `--label dev.asl.allow-suid=true` 即可在容器内使用免密 `sudo`。

- **无 systemd 边界**：`--session-broker` 只提供 DRM 与输入会话必需的最小 `login1` 接口，不模拟完整的 systemd 服务管理。
- **电源与 `UPower` 集成**：桌面内 `org.freedesktop.UPower` 经容器 system D-Bus 按需激活，直接读取 Sentry 默认暴露的 `/sys/class/power_supply/{AC,BAT0,hid-bat-*}` 与 `/run/udev/data/+power_supply:*` 并订阅 `NETLINK_KOBJECT_UEVENT`；system D-Bus 激活辅助程序依赖 `dev.asl.allow-suid=true`（下方 Phosh 与 Plasma Mobile 参考镜像均已默认开启）。
- **参考桌面镜像**（均基于未修改的 Debian Trixie ARM64，默认 UID 1000）：
  - **Phosh**：[`tests/images/desktop/phosh/Dockerfile`](../../../tests/images/desktop/phosh/Dockerfile)
  - **Plasma Mobile**：[`tests/images/desktop/plasma-mobile/Dockerfile`](../../../tests/images/desktop/plasma-mobile/Dockerfile)

```sh
# 在启用 dev.asl.graphics=true 的容器内启动原生桌面（自动探测或显式指定）
/mnt/asl/opt/graphics/bin/asl-desktop-session
/mnt/asl/opt/graphics/bin/asl-desktop-session phoc -C /usr/share/phosh/phoc.ini \
    -E 'sh -c "gsettings set org.gnome.desktop.screensaver lock-enabled false; exec /usr/libexec/phosh --unlocked"'
/mnt/asl/opt/graphics/bin/asl-desktop-session kwin_wayland --drm --xwayland --exit-with-session=qterminal
/mnt/asl/opt/graphics/bin/asl-desktop-session gnome-shell --wayland --display-server
```

主机 Docker CLI 构建镜像与打开显示器的完整步骤见[运行指南](../../guide/running.md)。
