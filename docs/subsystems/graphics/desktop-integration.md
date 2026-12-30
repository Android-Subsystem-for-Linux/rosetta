# 原生桌面集成、KMS 热插拔与 `asl-guest-agent`

[文档目录](../../README.md) · [显示与图形总体架构](architecture.md) · [输入与外接投屏](input-and-external.md) · [客体渲染栈](rendering.md) · [桌面实测](../../results/desktop.md)

> 对应代码：`runtime/graphics/rust/server/` · `guest/graphics/agent/` · `guest/graphics/assets/` · `contracts/dbus/` · `runtime/sentry/go/pkg/sentry/extensions/virtgpu/`

**容器内未修改的原生 Linux 桌面合成器（Phosh、Plasma Mobile、GNOME Shell）以标准 DRM Master 身份独占 `/dev/dri/card0` 运行，无需对合成器源码打补丁。** 单一纯 Rust 客体代理 `asl-guest-agent` 经 P2P D-Bus `dev.asl.GraphicsAgent1` 提供 0% 空闲唤醒的最小 `login1` 会话、中文/Emoji 输入法、软键盘避让、双向剪贴板与分辨率热插拔桥接。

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

Sentry `virtgpu` 与宿主 `KmsServer` 暴露 `virtio_gpu` 平台 Atomic KMS（`/dev/dri/card0` 与 `/dev/dri/renderD128` 挂于 `/sys/devices/platform/virtio_gpu/drm/`，支持 `SET_MASTER`/`DROP_MASTER`、`GETMAGIC`/`AUTH_MAGIC` 与 `Epollable` 异步事件；1× `Connector` `DSI-1`、1× `Encoder`、1× `CRTC`、4× `Plane`：`Primary` + 2×`Overlay` + `Cursor`），完整支持 `DPMS`/`link-status`/`OUT_FENCE_PTR`/`IN_FENCE_FD`/`FB_DAMAGE_CLIPS`/`HOTSPOT_X,Y` 与 1500 MHz 像素时钟 EDID 1.4（覆盖 4K@120Hz 与 2K/带鱼屏 144Hz）：

| 机制 | 行为细节 |
|---|---|
| **初始模式与 2D Dumb** | `GraphicsService` 启动即按 Android 默认显示物理像素、刷新率（mHz）与缩放比下发初始 `KmsDisplayConfig`，保证合成器首帧即按原生 HiDPI 设模；`CREATE_DUMB` 经 `Native2dStore` 惰性 4 槽 AHB（稳态 2 槽）按脏区上传并响应 `DIRTYFB` |
| **wlroots 原地切模** | 绑定 `zwlr_output_manager_v1` 的合成器（Phosh、`sway`、`labwc`）由 `asl-guest-agent` 在 `DSI-1` 原地切换横竖屏、外接预设与 1/120 量化缩放，Sentry 保持 `link-status = Good (0)` 不拆毁活跃输出 |
| **KWin / Mutter 热插拔** | 未启用 `zwlr_output_manager_v1` 时，Sentry 更新 EDID 与 sysfs、置位 `link-status = Bad (1)`（下次 `ALLOW_MODESET` 清回 `Good`），并向 `NETLINK_KOBJECT_UEVENT` 组 1（kernel ASCII）与组 2（`libudev` 40 B 二进制头，含 `0xfeedcafe`、MurmurHash2 与 Tag Bloom）广播 `HOTPLUG=1` |

---

## 2. 软键盘避让与 `asl-guest-agent` 桥接

Android 软键盘与底部辅助键栏展开时，本机屏按客体能力自动在宿主 1.0× GPU 视口垂直抬升（首帧贴合、光标移动 120 ms 平滑过渡并反向映射触控坐标）与客体原生 `exclusive_zone` 收缩间选路（外接投屏伴侣模式下自动抑制视口抬升）：

| 客体环境 / 协议 | 光标定位与避让机制 | 宿主视口行为 |
|---|---|---|
| **GNOME Shell（`mutter`）** | `--ibus` 接收 IBus `SetCursorLocation`，配合 `asl-bridge@asl.local` 上报舞台逻辑尺寸归一化光标 | 1.0× 垂直平移抬升，留 24 dp 底边距并保留顶部挖孔安全区 |
| **Plasma Mobile（`kwin_wayland` 6）** | `--kwin-im` 映射 1×1 透明 `zwp_input_panel_surface_v1`，由 `asl-cursor-tracker.js` 回传全局逻辑坐标 | 宿主垂直视口抬升，旋转按新高度重算 |
| **wlroots（Sway / Hyprland / labwc）** | `--desktop` 通过 `wp_viewporter` + 透明 `zwp_input_popup_surface_v2` 探测 `text_input_rectangle` | 收到光标矩形后由宿主垂直视口抬升 |
| **Phosh（`phoc`）** | `asl-guest-agent` 按 `ImeOcclusion` 映射底部 `zwlr_layer_surface_v1` 独占区并报 `ImeInsetsState(reserved=true)` | 竖屏宿主退让（`pan_y = 0`）防双重抬升；横屏可用高度 < 260 逻辑像素时退回宿主抬升 |
| **Xwayland（`@im=asl`）** | 内嵌纯 Rust XIM 通过 `x11rb` `translate_coordinates` 换算 `PreeditSpot` 根坐标 | 宿主垂直抬升（Phosh 独占区生效时退让） |
| **无 IME / 终端 / 游戏回退** | 未上报光标且无独占区时，取 5 s 内最近单指触控点作锚点 | 按锚点抬升且底边不越过键盘上沿，关键盘立即复位 |

`asl-guest-agent` 以单线程 Tokio（D-Bus / IBus / 宿主桥）+ 专用 `eventfd`/`poll()` 线程（Wayland / XIM）维持 **0% 空闲 CPU**，按 4 种模式组合运行：

| 子模式 | 协议与职责 | 适用场景 |
|---|---|---|
| `--session-broker` | 在容器 system D-Bus 注册最小 `org.freedesktop.login1`（`TakeControl` + 白名单 `TakeDevice`），生成 `/run/systemd/{seats,sessions,users}`（不建 `/run/systemd/system`） | 无 systemd 容器内的 `libseat` / `wlroots` / `KWin` / `Mutter` |
| `--desktop=phosh` / `generic` | 桥接 `input_method_v2`、`layer_surface_v1`、`virtual_keyboard_v1`、`output_manager_v1`、`data_control_v1`、`sm.puri.OSK0` 与内嵌 XIM | Phosh、`sway`、`Hyprland`、`labwc` |
| `--desktop=plasma` + `--kwin-im` | 桌面代理负责剪贴板与 XIM；KWin 按 `asl-ime.desktop` 经 `WAYLAND_SOCKET` 拉起 `--kwin-im` 桥接 `input_method_v1` 与光标追踪 | Plasma Mobile / `kwin_wayland` 6 |
| `--desktop=gnome` + `--ibus` | `ibus-daemon` 加载 `asl-ime.xml` 驱动 `--ibus`；GNOME 扩展 `asl-bridge@asl.local` 同步舞台尺寸、剪贴板并抑制内置软键盘 | GNOME Shell / `mutter` |

- **安全与剪贴板护栏**：`TakeDevice` 白名单严格限定 `/dev/dri/card0`（`226:0`）、`/dev/dri/renderD128`（`226:128`）与 `/dev/input/event0..31`（`13:64..95`）；`input_method_v2` 以单在途队列与 `wl_display.sync` 屏障消除 `done` serial 竞态；宿客双向剪贴板全发端（`GraphicsService`、`kms/agent.rs`、`DisplayClipboardSync`、`asl-guest-agent` 与 GNOME 扩展）统一强制 **128 KiB** 与 `text/*` 上限。

---

## 3. 桌面启动脚本与参考镜像

统一入口 `/mnt/asl/opt/graphics/bin/asl-desktop-session` 自动完成三步引导：

1. **会话总线与 `login1`**：拉起容器独立 `dbus-daemon --system` 与 `asl-guest-agent --session-broker`，按 `ASL_SESSION_UID` 准备 `/run/systemd/{seats,sessions,users}`。
2. **环境变量与时区**：导出 `XDG_SESSION_TYPE=wayland`、`GTK_A11Y=none`、`WLR_DRM_DEVICES`/`KWIN_DRM_DEVICES=/dev/dri/card0`、`MUTTER_DEBUG_KMS_THREAD_TYPE=user`、`PULSE_SERVER` 与 `MG_DIR_PATH`；未设 `TZ` 时自动读取 `/mnt/asl/run/graphics/host.env` 中的 `ASL_HOST_TZ`。
3. **合成器与触控板默认配置**：按桌面一次性初始化 `asl-touchpad` 的轻点点击与自然滚动（`gnome`/`phosh` 由 `${XDG_CONFIG_HOME}/asl/touchpad-defaults-v1` 保护首次写入 `gsettings` `tap-to-click=true`/`natural-scroll=true`，`plasma` 防重写入 `kcminputrc` 的 `[Libinput][6900][22][asl-touchpad]` `NaturalScroll=true`，无按钮触控板在 KWin 6 / Sway / Hyprland 下由 `libinput` 零配置默认启用轻点点击）；设 `ASL_SESSION_USER` 时经 `setpriv --reuid --regid --init-groups` 降权启动（搭配 `--label dev.asl.allow-suid=true` 支持免密 `sudo`）。

- **无 systemd 边界**：`--session-broker` 仅提供 DRM/输入会话所需的最小 `login1` 子集，不模拟 systemd 服务管理。
- **参考桌面镜像**（未修改 Debian Trixie ARM64，UID 1000）：
  - **Phosh**：[`tests/desktop/phosh/Dockerfile`](../../../tests/desktop/phosh/Dockerfile)
  - **Plasma Mobile**：[`tests/desktop/plasma-mobile/Dockerfile`](../../../tests/desktop/plasma-mobile/Dockerfile)

```sh
# 在启用 dev.asl.graphics=true 的容器内启动原生桌面（自动探测或显式指定）
/mnt/asl/opt/graphics/bin/asl-desktop-session
/mnt/asl/opt/graphics/bin/asl-desktop-session phoc -C /usr/share/phosh/phoc.ini \
    -E 'sh -c "gsettings set org.gnome.desktop.screensaver lock-enabled false; exec /usr/libexec/phosh --unlocked"'
/mnt/asl/opt/graphics/bin/asl-desktop-session kwin_wayland --drm --xwayland --exit-with-session=qterminal
/mnt/asl/opt/graphics/bin/asl-desktop-session gnome-shell --wayland --display-server
```

主机 Docker CLI 构建与打开显示器的步骤见[运行指南](../../guide/running.md)。
