# 图形、桌面渲染与硬件视频解码实测

[文档目录](../README.md) · [图形与媒体架构](../subsystems/media/architecture.md) · [桌面会话与输入桥接](../subsystems/media/wayland.md) · [渲染栈](../subsystems/media/rendering.md) · [硬件视频解码](../subsystems/media/video.md) · [音频实测](audio.md) · [术语表](../guide/glossary.md)

**本页汇总现行独占虚拟 DRM/KMS 显示架构在真机上的桌面验收、实屏 2D 帧率、硬件视频解码与离屏 GPU 相对原生对照结果。**

核心结论（Redmi 22101317C / Snapdragon 695 / Adreno 619，Android 14 / API 34，1080×2400 @ 120 Hz，ARM64 8 核 `top-app`，`rosetta_release.apk`）：

- **三大未修改原生 Linux 桌面全部实机跑通（零 `LD_PRELOAD` / 零私有协议）**：Phosh（`phoc` 0.46 + `wlroots` 0.18.2 + `Xwayland`）、Plasma Mobile / KWin 6（`kwin_wayland` 6.3.6 + `Xwayland`）与 GNOME Shell 48.7 / Mutter 16 均在 `/dev/dri/card0` 上开启 Atomic Mode Setting 与硬件 EGL/GLES2 渲染，经 `ASurfaceControl` 命中 SurfaceFlinger HWC `DEVICE`（`RosettaLayer-0`）零拷贝直扫。
- **动态横竖屏热插拔与 1:1 触控**：旋转设备后宿主经 `DisplayChanged` + `link-status = Bad` + `NETLINK_KOBJECT_UEVENT`（内核组 1 + `libudev` 组 2）触发客体合成器重探 EDID/模式并原子切换至 `2400×1080`，端到端耗时约 **220 ms**；Phosh 与 KWin 6 均完成无重启横竖屏切换。
- **原生 Android 输入法与双向剪贴板**：实测小米搜狗输入法中文输入（`你好`）、UTF-16→UTF-8 中日韩退格（`delete_surrounding_text`）、彩色 Emoji（`🎉`）及 Guest↔Host 双向剪贴板均在 GTK4 应用（`gnome-text-editor`）与 Xwayland（纯 Rust XIM `@server=asl`）上生效；`asl-guest-agent` 静置 CPU 为 **0.00%**（5 秒采样 0 tick）。
- **实屏 2D `wl_shm` 吞吐（经 32 MiB 共享环形暂存区）**：在 `phoc` 完整合成器下，`1080×1920` 全帧 **31.52 FPS**（p50 28.06 ms），`1080×2400` 全帧 **31.01 FPS**（p50 29.33 ms），`1080×2400` 局部脏区 `256×256` **36.79 FPS**（p50 23.63 ms）。
- **硬件视频解码逐比特精确**：Qualcomm Venus V4L2 M2M / VA-API 1080p60（H.264 / HEVC / VP9）全部 `PSNR=inf`，CPU 耗时降低 **1.7–2.5×**，纯解码吞吐 **171 FPS**。

---

## 1. 独占虚拟 DRM/KMS 桌面实机验收（Release APK）

条件：Redmi 22101317C（Snapdragon 695 / Adreno 619，Android 14 / API 34，1080×2400 @ 120 Hz，143 mm × 318 mm），`rosetta_release.apk`（ARM64 8 核，全量 `opt` + R8），容器基于未修改 Debian Trixie ARM64，经 `/mnt/asl/opt/graphics/bin/asl-desktop-session` 启动。

| 桌面环境与组件 | 渲染与显示栈 | 实机验收项目与结果 |
| --- | --- | --- |
| **Phosh**（`phoc` 0.46 + `wlroots` 0.18.2 + `Xwayland` + `/usr/libexec/phosh --unlocked`） | Atomic KMS（`/dev/dri/card0`）+ 硬件 GLES2 + HWC `DEVICE` 直扫（`RosettaLayer-0`） | **PASS**：1080×2400 @ 120 Hz 首帧直出、竖屏↔横屏热插拔（~220 ms，`ROT_90` `2400×1080`）、1:1 触控启动 GTK4 `gnome-text-editor`、小米搜狗中文输入/退格/Emoji、Guest↔Host 剪贴板即时同步、断连重连保活、`Xwayland` + 纯 Rust XIM（`xterm`）、`asl-guest-agent` 空闲 **0.00% CPU** |
| **Plasma Mobile / KWin 6**（`kwin_wayland` 6.3.6 + `Xwayland :0` + `qterminal`） | Atomic KMS + `KWIN_COMPOSE=O2ES` 硬件 EGL/GLES2 + MobileGlues 标准 GLX 1.4 桩（零 `LD_PRELOAD`）+ HWC `DEVICE` 直扫 | **PASS**：自动拉起 `asl-guest-agent --kwin-im`（`asl-ime.desktop`）、`Xwayland :0` 与 `qterminal` 正常渲染、竖屏↔横屏 DRM 热插拔（`Bad link status` 触发原子模式切换） |
| **GNOME Shell 48.7 / Mutter 16**（`gnome-shell --wayland --display-server` + `Xwayland` + `ibus` + `kgx`） | Atomic KMS（`/run/udev/tags/seat` 发现主内置面板）+ 硬件 GBM/`COGL_DRIVER=gles2`（`GL_OES_mapbuffer`）+ HWC `DEVICE` 直扫 | **PASS**：GNOME 48 概览与桌面正常渲染、触控打开应用网格并启动 GTK4 GNOME Console（`kgx`）、`org.freedesktop.login1.User` 零告警、IBus `asl-ime` 引擎自动装载 |

---

## 2. 独占 KMS 下实屏 2D `wl_shm` 帧率（Release APK）

条件：同第 1 节（22101317C，Adreno 619，Android 14，1080×2400 @ 120 Hz，`rosetta_release.apk`，ARM64 8 核），在运行中的 `phoc` + `phosh` 桌面内运行 `wl_shm` 基准客户端，经 `phoc` 通过 32 MiB 共享环形暂存区上传纹理并原子提交至 `ASurfaceControl`（`RosettaLayer-0` HWC `DEVICE`）。

| 负载 | 样本帧数 | 平均 FPS | 平均帧时 | p50 | p95 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `1080×1920` 全帧脏区（`wl_shm`） | 180 | **31.52 FPS** | 31.69 ms | 28.06 ms | 59.92 ms |
| `1080×2400` 全帧脏区（`wl_shm`） | 180 | **31.01 FPS** | 32.22 ms | 29.33 ms | 56.25 ms |
| `1080×2400` 局部脏区 `256×256`（`wl_shm`） | 240 | **36.79 FPS** | 27.14 ms | 23.63 ms | 50.41 ms |

说明：当前未为 `wl_shm` 客户端做直通宿主侧合成，所有 2D 客户端帧均先经客体合成器（`phoc`）写入 `glTexSubImage2D`（经 32 MiB 共享环形暂存区传至宿主 GLES 纹理），再由合成器渲染至主平面 `gbm_bo` 后经 DRM Atomic Commit 零拷贝直扫至 SurfaceFlinger；因此 2D 持续刷新帧率受限于客体合成器每帧纹理上传与主平面重绘，而硬件 3D / 视频应用则通过 `linux-dmabuf` 零拷贝句柄直接进入客体合成器与硬件 Overlay 平面。

---

## 3. 硬件视频解码（V4L2 M2M / VA-API，Qualcomm Venus）

条件：22101317C（Android 14 / API 34，Qualcomm Venus `c2.qti.{avc,hevc,vp9}.decoder`），历史基线 `867d03a8`（V4L2 M2M 与 VA-API 路径未变动），`rosetta_debug.apk`，ARM64 8 核，1920×1080 60 fps 码流（H.264 Main/High 含 B 帧、HEVC Main、VP9 Profile 0）。

| 测试项 | 结果 | 实测指标 / 说明 |
| --- | ---: | --- |
| V4L2 M2M & VA-API 1080p60 精度（各 4 路 × 60 帧） | **8 / 8 PASS** | 全部 **`PSNR y:inf u:inf v:inf average:inf`**（与 FFmpeg 软解逐比特一致） |
| 300 帧 1080p60 HEVC CPU 卸载（`ffmpeg -f null -`） | **~2.5× 降低** | 软解 CPU **18.02 s**（wall 6.45 s）vs VA-API 零拷贝 **7.10 s**（wall 7.49 s，含首帧初始化 ~1.5 s） |
| 300 帧 1080p60 H.264 High CPU 卸载（`ffmpeg -f null -`） | **~1.7–2.2× 降低** | 软解 CPU **11.53 s**（wall 5.38 s）vs VA-API 零拷贝 **6.83 s**（wall 7.22 s） |
| V4L2 M2M 零拷贝纯吞吐（59 帧 1080p H.264，无写盘） | **171 FPS** | 耗时 0.345 s |
| 130× 连续 open/decode/close 压测 | **PASS** | 100 轮耗时 16.22 s，FD 收敛回落（`128 → 191 → 183`，零泄漏） |

---

## 4. 离屏绘制与上传（相对 Android 原生 GLES 对照）

条件：荣耀 YAL-AL10（Kirin 980 / Mali-G76 r18p0，Android 10 / API 29），ARM64 release，全 8 核（`0xff`），`gfxstream` `5c921810` + `MobileGlues` `97558a69`。同源编译原生 Android GLES、客体 gfxstream GLES 与 MobileGlues 桌面 GL，每轮预热 12 批、测 72 批，三轮轮换取 p50 / p95 中位数（ms）。

| 每批工作 | Android 原生 GLES | 客体 gfxstream GLES | 客体桌面 GL（MobileGlues） | 桌面 GL / 原生（p50） |
| --- | ---: | ---: | ---: | ---: |
| 64×64，1 次绘制 | 0.52 / 0.81 | 1.19 / 2.29 | 0.92 / 1.45 | 1.75× |
| 64×64，256 次 4×4 绘制 | 2.69 / 3.18 | 5.39 / 5.90 | 5.46 / 5.90 | 2.03× |
| 1024×1024，1 次全屏填充 | 1.05 / 1.55 | 1.94 / 2.42 | 1.96 / 2.40 | 1.86× |
| 复用纹理，采样绘满 1024×1024 | 1.34 / 1.53 | 2.82 / 3.23 | 2.84 / 3.51 | 2.12× |
| 上传 4 MiB RGBA8 纹理再采样绘满 1024×1024 | 2.88 / 3.43 | 28.06 / 29.47 | 28.49 / 29.54 | 9.90× |

说明：上述 4 MiB 纹理上传数据采于旧 `virtio-gpu-pipe` 1 MiB 分片路径；现行 `3rdparty/gfxstream` 已接入 32 MiB 共享环形暂存区，新路径在 Mali-G76 上的原生对照尚未重测。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
| --- | --- |
| 独占 KMS 下 3D 合成、Vulkan 与多 Overlay 平面帧率 | 本轮 Release APK 实屏已覆盖三大桌面启动/交互与 2D `wl_shm` 吞吐；独占 KMS 路径下 `glmark2` / `vkcube` / 硬件视频叠加平面（`plane[1..2]`）与常驻 PSS/CPU 矩阵尚未补齐系统化基线 |
| GNOME Shell 48 横屏热插拔与 IBus 端到端汉字提交 | GNOME Shell 48 竖屏主路径、触控应用网格与 GTK4 Console 已实机验证；横屏热插拔重探行为及 IBus `asl-ime` 汉字提交尚未完成实机收口 |
| Mesa Zink 与 Box64 x64 3D 基线 | 22101317C（Adreno 619）原厂 Vulkan 1.1.128 不满足 Zink（`zink_capable=false`）；换装 Turnip 后的 GL 4.6 对照及 Box64 x64 图形应用端到端帧率尚未建立独立基线 |
