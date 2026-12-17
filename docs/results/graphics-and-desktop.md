# 图形、桌面渲染与硬件视频解码实测

[文档目录](../README.md) · [图形与媒体架构](../subsystems/media/architecture.md) · [桌面会话与输入桥接](../subsystems/media/wayland.md) · [渲染栈](../subsystems/media/rendering.md) · [硬件视频解码](../subsystems/media/video.md) · [音频实测](audio.md) · [术语表](../guide/glossary.md)

**本页汇总现行独占虚拟 DRM/KMS 显示架构在真机上的桌面验收、实屏 2D/3D/Vulkan 帧率、常驻内存与 CPU、硬件视频解码及离屏 GPU 相对原生对照结果。**

核心结论（Redmi 22101317C / Snapdragon 695 / Adreno 619，Android 14 / API 34，1080×2400 @ 120 Hz，ARM64 8 核 `top-app`，`rosetta-release.apk`）：

- **三大未修改原生 Linux 桌面全部实机跑通（零 `LD_PRELOAD` / 零私有协议）**：Phosh（`phoc` 0.46 + `wlroots` 0.18.2 + `Xwayland`，非 root 会话）、Plasma Mobile / KWin 6（`kwin_wayland` 6.3.6 + `plasma-mobile` + `dolphin` + `Xwayland`，非 root 会话）与 GNOME Shell 48.7 / Mutter 16 均在 `/dev/dri/card0` 上开启 Atomic Mode Setting 与硬件 EGL/GLES2 渲染；**Phosh（`XRGB8888`）与 Plasma Mobile / KWin 6（`ABGR8888`/`XBGR8888`）全部直接命中 `ASurfaceControl` Tier 1 HWC `DEVICE`（`RosettaLayer-0` `1080×2400` + 硬件光标 `RosettaLayer-3` `64×64`，零 `RosettaFallback`）**；按客体共享组隔离宿主原生 EGL 共享组后，Plasma Mobile 同时运行 `kwin_wayland` + `plasmashell` + `dolphin` + `kalk` + `qmlkonsole` + `kwrite` 全程零 `EGL_BAD_ALLOC`、零软件回退（QtQuick 经 MobileGlues 桌面 GL 4.0 硬件渲染）。
- **桌面应用交互拖拽、并发管线与 `gfxbench` 回归门禁**：恢复 Phosh Tier 1 `XRGB8888` 直扫并解除 `Kumquat` 全局锁阻塞后，120 Hz 实屏拖拽 Phosh 桌面达 **106.2 FPS**（p50 **8.35 ms** / p95 **16.71 ms**），Nautilus `/usr`（GLES）**82.9 FPS**（p50 **8.42 ms** / p95 **17.03 ms**），Nautilus `/usr`（GTK4 `GSK_RENDERER=vulkan`）**97.3 FPS**（p50 **8.37 ms** / p95 **16.77 ms**）；标准化 `gfxbench` 套件全部 **8 项**通过且与原生校验和逐比特一致：`context_capacity` **94.9–106.4 FPS / 48/48 PASS**、`cross_group_image` **69.3–78.8 FPS**、`concurrent_pipe_latency`（4 路并发 512×512 GPU 回读竞争）**372.7–397.6 FPS**（p95 **4.42–5.39 ms**）、`compressed_textures`（NPOT 6×6/3×3/1×1 ETC2 mipmap + ASTC 4×4 硬件直通）**332.9–447.6 FPS**（p95 **3.77–5.08 ms**，0 GL errors）、`desktop_gl_mobileglues` **1106.7–1195.4 FPS**、`kms_scanout_{xrgb,abgr}8888` 保持 Tier 1 `Layer=1 Fallback=0`（95.5 FPS / p95 ~17.0 ms）、`egl_mtrack_leak` 严格 **+0 KiB**（`5100 → 5100 KiB`）；隐藏 Dashboard WebView 后 `MainActivity` 静置 CPU 为 **0.0%**，Phosh 热 `SHC3` 桌面应用首帧启动较 `SHC2` root 会话下降 **13.9%–64.6%**。
- **动态横竖屏热插拔与全面屏适配**：旋转设备后宿主经 `DisplayChanged` + `link-status = Bad` + `NETLINK_KOBJECT_UEVENT`（内核组 1 + `libudev` 组 2）触发客体合成器重探 EDID/模式并原子切换至 `2400×1080`（~220 ms）；挖孔与圆角物理安全区经 `/mnt/asl/run/display/safe-insets.env` 透传给客体会话，Phosh 顶栏自动避让挖孔、折叠底栏透明贴边无黑底；显示页进出无缝转场（5× 连续进出零闪断/零崩溃）。
- **桌面真实交互流畅度与零空闲功耗（提交 `d0afcace`）**：消除 ASG 双端 `sched_yield` 风暴（63.7k/s → **0**，宿主渲染线程内核态 CPU 由 59%–75% 降至 **18.4%**）、修复 `platform/asl` 大小核调度与离线 4 Hz 配速、打通 GLES/Vulkan 真内核 `sync_file` Out-Fence（宿主 `SyncThread` **0 ticks**，1,000 次连续 sync 零 FD 泄漏）、启用 MobileGlues 32 MiB 持久化 GLSL 着色器缓存并修复 Wayland `zwp_input_method_v2` serial 丢字竞态后：Phosh Nautilus `/usr/bin` 热滚动达 **16.6 FPS（p50 33.8 ms**，较 99.9 ms 提速 **3.0×**，单帧呈现 13.2–14.0 ms 贴近 120 Hz 合成理论下限）；Plasma Mobile 抽屉滑动达 **45.6 FPS（p50 17.1 ms，max 50.1 ms**，消除 267–334 ms 长卡顿）；GNOME Text Editor 连续快速输入 **300/300** 字符（跨越 256 B sentinel 重置）零丢字零重复；Plasma `kalk` 触控点击 **6/6** 零丢失；桌面静置 10 秒全进程 CPU **0 ms**。
- **`GameActivity` 原生输入与双向剪贴板**：`MainActivity`（Jetpack `GameActivity` 4.4.2）+ Rust `librosetta_activity.so` 经 `SOCK_SEQPACKET` 直送 `evdev` 与 `GameTextInput` 事件，实测快速连续输入 300/300 无丢字/重复、中文输入法提交（`你好`）、退格（GTK4 与 VTE 终端均生效）、回车、彩色 Emoji（`🎉`）与 Guest↔Host 双向剪贴板全部工作；`asl-guest-agent` 静置 CPU 为 **0.00%**。
- **实屏 2D `wl_shm` 吞吐（统一 `virtio-gpu-asg` 2 MiB / 256 KiB + `OnCommit` 流水线化）**：在 `phoc` 完整合成器下（`RosettaLayer-0` = 1，零 `RosettaFallback`），`1080×2400` 全帧 **46.82 FPS**（预填像素，p50 20.93 ms；含每帧 CPU 填充 **41.61 FPS**，p50 23.76 ms），`1080×2400` 局部脏区 `256×256` **83.78 FPS**（p50 11.86 ms）。
- **开源基准 `vkmark` / `glmark2` 相对原生对照**：同机 `rosetta-release.apk` 实测（`-mask c0` 绑定原生大核），在对称 ASG 宿→客 `eventfd` 唤醒（`VIRTGPU_WAIT_ASG_EVENT`）+ CAS 通知去重 + `2 MiB / 256 KiB` ASG 合批 + `rcDestroySyncKHRAsync` + 硬件 ETC2/ASTC 直通落地后：Vulkan `vkmark`（13 项官方场景）在 `800×600` 达原生 **99.0%**（**4729 vs 4776**，全部 13 项达 **91.4%～104.4%**，`effect2d blur` 达 **99.1%**），在 `1080×1920` 达原生 **94.0%**（**1491 vs 1587**，全部 13 项达 **89.3%～100.2%**）；GLES2 `glmark2`（`800×600` 默认离屏）达原生 **63.2%**（**2117 vs 3349**，其中 `effect2d 5×5 blur` **101.3%**、`terrain` **97.0%**、`effect2d edge` **91.1%**、`refract` **90.6%**、`shading phong` **90.4%**、`pulsar` **90.4%**、`desktop blur` **87.5%**（843 FPS）、`bump high-poly` **86.8%**、`desktop shadow` **72.8%**（1554 FPS）；冷态单独运行 `conditionals` 达 **3595–3756 FPS / 原生 76%–80%**，连续跑满 90 秒末尾场景受机身温控降频收敛至 ~2460 FPS）。
- **实屏 3D 与 Vulkan 零泄漏**：`glmark2-es2-wayland --fullscreen` 连续跑分 **101–102**（`texture` 最高 **110 FPS**），MobileGlues 桌面 GL 4.0 `glmark2-wayland --fullscreen` 跑分 **102**（`texture` **110 FPS**），`vkcube --wsi wayland` **50.6 FPS**；5× 全屏 + 3× 窗口连续 `glmark2` 压测中，显示 Worker 与 `SurfaceFlinger` 的 `EGL mtrack` 均为 **+0 KiB**（零泄漏、零 `dmabuf` 失败）。
- **常驻显示 Worker 开销**：Phosh 冷态静置 **81.5 MiB Total PSS**（Native Heap 15.6 MiB），Phosh 热态静置 **128.1 MiB Total PSS**（`EGL mtrack` 10.0 MiB，10 秒静置 CPU **0.40%**，Sentry Worker **0 ms**）；Plasma Mobile（`kwin_wayland` + `plasmashell` + `Xwayland`）实屏稳态 **218.0 MiB Total PSS**（`EGL mtrack` 129.8 MiB，`RosettaLayer-0` = 1，零自旋线程）。
- **硬件视频解码逐比特精确**：Qualcomm Venus V4L2 M2M / VA-API 1080p60（H.264 / HEVC / VP9）全部 `PSNR=inf`，CPU 耗时降低 **1.7–2.5×**，纯解码吞吐 **171 FPS**。

---

## 1. 独占虚拟 DRM/KMS 桌面实机验收（Release APK）

条件：Redmi 22101317C（Snapdragon 695 / Adreno 619，Android 14 / API 34，1080×2400 @ 120 Hz，143 mm × 318 mm），`rosetta-release.apk`（ARM64 8 核，全量 `opt` + R8），容器基于未修改 Debian Trixie ARM64（Phosh 参考镜像见 [`tests/desktop/phosh/Dockerfile`](../../tests/desktop/phosh/Dockerfile)），经 `/mnt/asl/opt/graphics/bin/asl-desktop-session` 启动。

| 桌面环境与组件 | 渲染与显示栈 | 实机验收项目与结果 |
| --- | --- | --- |
| **Phosh**（`phoc` 0.46 + `wlroots` 0.18.2 + `Xwayland` + `/usr/libexec/phosh --unlocked`） | Atomic KMS（`/dev/dri/card0`）+ 硬件 GLES2；`wlroots` 主平面 `XRGB8888` 经标准 NDK `R8G8B8A8_UNORM` AHB 直接命中 Tier 1 HWC `DEVICE` 零拷贝直扫（`RosettaLayer-0` `1080×2400` + 硬件光标 `RosettaLayer-3` `64×64`，零 `RosettaFallback`） | **PASS**：1080×2400 @ 120 Hz 首帧直出、120 Hz 拖拽 Phosh 桌面 **106.2 FPS**（p50 8.35 ms）、Nautilus `/usr` GLES **82.9 FPS** / GTK4 Vulkan **97.3 FPS**、全面屏挖孔安全区与透明折叠底栏适配、5× 显示页进出转场无闪烁零崩溃、竖屏↔横屏热插拔（~220 ms，`ROT_90` `2400×1080`）、`GameActivity` 原生多点直触/触控板/指针与返回手势拦截、`GameTextInput` 中文提交/退格/回车（GTK4 与 `kgx` 终端均生效）、Guest↔Host 剪贴板即时同步、断连重连保活、`Xwayland` + 纯 Rust XIM（`xterm`）、`asl-guest-agent` 空闲 **0.00% CPU** |
| **Plasma Mobile / KWin 6**（`startplasma-wayland --xwayland` + `kwin_wayland` 6.3.6 + `dolphin` + `Xwayland :0`，参考镜像 [`tests/desktop/plasma-mobile/Dockerfile`](../../tests/desktop/plasma-mobile/Dockerfile)） | Atomic KMS + `KWIN_COMPOSE=O2ES` 硬件 EGL/GLES2 + `ABGR8888`/`XBGR8888` 协商 + 按客体共享组隔离宿主原生共享组 + Tier 1 HWC `DEVICE` 直扫（`RosettaLayer-0` + 硬件光标 `RosettaLayer-3`，零 `RosettaFallback`） | **PASS**：非 root（UID 1000）+ 免密 `sudo` 正常启动且跳过首启向导、`kwin_wayland` + `plasmashell` + `dolphin` + `kalk` + `qmlkonsole` + `kwrite` 同时存活且全部硬件渲染（QtQuick 经 MobileGlues 桌面 GL 4.0，零 `EGL_BAD_ALLOC`、零 `OffscreenQuickView has no fbo!`、零软件回退）、KWin 自动拉起 `asl-guest-agent --kwin-im`，搜狗输入法中文提交到 `kwrite`、Guest↔Host 双向剪贴板（含中文）、Xwayland 应用（`ksmserver` 等）经 `xcb_egl` 启动、Dolphin `/usr` Breeze 图标完整渲染与拖拽、竖屏↔横屏 DRM 热插拔（`1080×2400` ↔ `2400×1080`）零回退 |
| **GNOME Shell 48.7 / Mutter 16**（`gnome-shell --wayland --display-server` + `Xwayland` + `ibus` + `kgx`） | Atomic KMS（`/run/udev/tags/seat` 发现主内置面板）+ 硬件 GBM/`COGL_DRIVER=gles2`（`GL_OES_mapbuffer`）+ HWC `DEVICE` 直扫 | **PASS**：GNOME 48 概览与桌面正常渲染、触控打开应用网格并启动 GTK4 GNOME Console（`kgx`）、`org.freedesktop.login1.User` 零告警、IBus `asl-ime` 引擎自动装载 |

---

## 2. 独占 KMS 下实屏 2D `wl_shm` 帧率（Release APK）

条件：同第 1 节（22101317C，Adreno 619，Android 14，1080×2400 @ 120 Hz，`rosetta-release.apk`，ARM64 8 核），在运行中的 `phoc` + `phosh` 桌面内运行纯 Python `wl_shm` Wayland 基准客户端，经 `phoc` 通过统一 `virtio-gpu-asg`（2 MiB 写环 / 256 KiB 步长 / 1 MiB Type-3 大包分块，`GL_EXT_read_format_bgra` 直通）上传纹理，由 `SurfaceControlPresenter`（API 31+ `ASurfaceTransaction_setOnCommit` 流水线化翻页回执 + `OnComplete` 硬件释放围栏）原子提交至 SurfaceFlinger（HWC `DEVICE`，`RosettaLayer-0` = 1，零 `RosettaFallback`）。

| 负载 | 平均 FPS | p50 | p95 |
| --- | ---: | ---: | ---: |
| `1080×2400` 全帧脏区（预填缓冲，免客户端 CPU 填充） | **46.82 FPS** | 20.93 ms | 28.53 ms |
| `1080×2400` 全帧脏区（每帧 Python 填充 10.4 MiB） | **41.61 FPS** | 23.76 ms | 30.12 ms |
| `1080×2400` 局部脏区 `256×256`（每帧 Python 填充） | **83.78 FPS** | 11.86 ms | 16.03 ms |
| `1080×2400` 局部脏区 `256×256`（预填缓冲） | **78.61 FPS** | 12.74 ms | 17.97 ms |

说明：纯 2D `wl_shm` 持续全屏刷新的主要成本在于每帧 10.4 MiB CPU→ASG 大包分片上传与客体合成器重绘；局部 `256×256` 更新（对应常见 UI 局部重绘）达 **83.8 FPS**（p50 **11.86 ms**）；硬件 3D 与视频应用则经 `zwp_linux_dmabuf_v1` 零拷贝直入合成器或主平面直扫。

---

## 3. 桌面框选交互、应用冷启与 3D / Vulkan 实测（Release APK）

条件：同第 1 节（22101317C，Adreno 619，Android 14，1080×2400 @ 120 Hz，`rosetta-release.apk`，ARM64 8 核）；交互框选与应用首帧启动在实屏开启的桌面内通过 `GDK_DEBUG=frames` / `SurfaceFlinger --latency` 实测（与 `c4289226` `SHC2` root Phosh 同机对照）：

| 场景 / 指标 | 优化前（`c4289226` SHC2 root） | 现行版本（SHC3 非 root + 写合批 + `buffer_age`） | 变化 |
| --- | ---: | ---: | ---: |
| Nautilus `/usr` 3 秒框选（Phosh，`adb input swipe`，`GDK_DEBUG=frames`） | 11.8 FPS（paint p50 50.9 ms / avg 95.8 ms） | **22.9 FPS（paint p50 14.5 ms / avg 20.7 ms）** | 帧率 **+94%**，paint 均值 **-78.4%** |
| Nautilus `/usr` 3 秒框选（Phosh，120 Hz `InputManager` 注入，SF latency，3 轮） | — | **61.5 FPS（p50 16.6 ms / p95 24.9 ms）** | 历史 `RosettaFallback` 基线 |
| Phosh 桌面 / Nautilus `/usr`（GLES & Vulkan）1.2 秒拖拽（`adb input swipe`，SF latency） | — | 桌面 **106.2 FPS**（p50 8.35 ms / p95 16.71 ms）；Nautilus GLES **82.9 FPS**（p50 8.42 ms）；Nautilus Vulkan **97.3 FPS**（p50 8.37 ms） | 全部命中 Tier 1 `RosettaLayer-0` 直扫 |
| Dolphin `/usr` 框选与拖拽（Plasma Mobile / KWin 6，SF latency） | — | 120 Hz 注入 **29.9 FPS**（p50 33.4 ms / p95 50.0 ms）；`adb input swipe` **25.1 FPS**（p50 33.46 ms） | 命中 Tier 1 `RosettaLayer-0` 直扫 |
| 后台隐藏 Dashboard 时 `MainActivity` 静置 CPU（2 秒） | 27.5%（550 ms / 2 s） | **0.0%（0–10 ms / 2 s）** | 消除后台 WebView 渲染 |
| `kgx` 首帧启动（稳态热 L2 中位数） | 4,406 ms | **3,206 ms**（最快 3,137 ms） | **-27.2%** |
| `gnome-text-editor` 首帧启动（稳态热 L2 中位数） | 5,809 ms | **4,486 ms**（最快 4,426 ms） | **-22.8%** |
| `gnome-calculator` 首帧启动（稳态热 L2 中位数） | 4,301 ms | **3,703 ms**（最快 3,506 ms） | **-13.9%** |
| `nautilus /usr` 首帧启动（稳态热 L2 中位数） | 13,191 ms | **4,675 ms**（最快 4,646 ms） | **-64.6%** |
| `dolphin /usr` 首帧启动（Plasma Mobile，`wl_shm` 首次 `attach`，开机后首次 / 稳态中位数） | — | **7,060 / 5,138 ms** | 当前绝对成本 |
| `kwrite` 首帧启动（Plasma Mobile，`wl_shm` 首次 `attach`，开机后首次 / 稳态中位数） | — | **3,177 / 3,277 ms** | 当前绝对成本 |

以下为完整 Phosh 桌面内 3D / Vulkan 与常驻内存的绝对实测成本（同机无原生 Linux 桌面对照）：

| 负载 / 指标 | 实测结果 | 关键明细与内存稳定性 |
| --- | ---: | --- |
| **GLES2** `glmark2-es2-wayland --fullscreen`（5 轮连续） | **Score 101–102** | `build` **95–96 FPS** · `shading` **103–105 FPS** · `texture` **107–110 FPS**；零 `error 7` / `dmabuf` 失败 |
| **桌面 GL 4.0** `glmark2-wayland --fullscreen`（MobileGlues 2.0.1） | **Score 102** | `build` **96 FPS** · `shading` **105 FPS** · `texture` **110 FPS** |
| **Vulkan** `vkcube --wsi wayland --c 200`（`Virtio-GPU GFXStream (Adreno 619)`） | **50.6 FPS** | 200 帧耗时 3956 ms（`4× 540×1153` `zwp_linux_dmabuf_v1` 交换链）；`EGL mtrack` / `Graphics` **+0 KiB** |
| **8× 连续 GLES 泄漏压测**（5× 全屏 + 3× 窗口 `glmark2-es2-wayland`） | **+0 KiB** | `worker5` `EGL mtrack` 稳定 `40,856 → 40,856 KiB`；`SurfaceFlinger` `EGL mtrack` 稳定 `62,016 → 62,016 KiB` |
| **显示 Worker 静置开销** | **Phosh 81.5 / 128.1 MiB · Plasma 218.0 MiB PSS** | Phosh 冷态静置 Total PSS **81.5 MiB**（Native Heap **15.6 MiB**），热态静置 **128.1 MiB**（`EGL mtrack` 10.0 MiB，10 s 静置 CPU **0.40%**，Sentry **0 ms**）；Plasma Mobile（`kwin_wayland` + `plasmashell` + `Xwayland`）实屏稳态 **218.0 MiB**（`Native Heap` 25.4 MiB，`EGL mtrack` 129.8 MiB，零自旋线程） |

---

## 3.1 `gfxbench` 标准化图形回归基准（Release APK）

条件：Redmi 22101317C（Snapdragon 695 / Adreno 619，Android 14 / API 34，1080×2400 @ 120 Hz），`rosetta-release.apk`（ARM64 8 核），`bazel run --config=rbe_run //tools/device -- gfxbench -serial 951bc1ce0622 -rounds 2`（原生与客体同源运行并逐项比对像素校验和，下表列出两轮实测范围与第 2 轮热态值）：

| 用例 | Android 原生（第 2 轮 FPS / p95） | 客体第 1 轮（FPS / p95 / max） | 客体第 2 轮（FPS / p95 / max） | 硬件与正确性审计 |
| --- | ---: | ---: | ---: | --- |
| `context_capacity`（48 独立上下文） | 708.0 / 1.20 ms | 106.4 / 20.75 / 54.66 ms | **94.9 / 14.71 / 57.29 ms** | **48/48 PASS**，校验和与原生逐比特一致 |
| `cross_group_image`（跨组 EGLImage + GBM） | 565.5 / 1.14 ms | 78.8 / 24.88 / 24.88 ms | **69.3 / 27.19 / 27.19 ms** | **PASS**，`checksum` 与 `gbm_checksum` 均逐比特一致 |
| `concurrent_pipe_latency`（并发 4 路重负载回读 + 前台绘制） | 1455.3 / 1.09 ms | 397.6 / 4.42 / 10.75 ms | **372.7 / 5.39 / 7.19 ms** | **PASS**，p95 **4.42–5.39 ms** |
| `compressed_textures`（NPOT 6×6/3×3/1×1 ETC2 mipmap + ASTC 4×4） | 1157.7 / 1.48 ms | 332.9 / 5.08 / 17.86 ms | **447.6 / 3.77 / 15.79 ms** | **PASS**，0 GL errors，与原生 Adreno 619 硬件解压逐比特一致 |
| `desktop_gl_mobileglues`（MobileGlues GL 4.0） | — | 1195.4 / 0.70 / 7.46 ms | **1106.7 / 2.28 / 5.89 ms** | **PASS**，0 GL errors，像素校验和一致 |
| `kms_scanout_xrgb8888`（DRM `XRGB8888` 扫描输出） | — | 72.5 / 24.66 / 54.56 ms | **95.5 / 17.07 / 59.35 ms** | Tier 1 **`Layer=1 Fallback=0`**（120 Hz 实屏 VSYNC 配速） |
| `kms_scanout_abgr8888`（DRM `ABGR8888` 扫描输出） | — | 53.5 / 25.55 / 62.49 ms | **95.5 / 16.98 / 53.69 ms** | Tier 1 **`Layer=1 Fallback=0`**（120 Hz 实屏 VSYNC 配速） |
| `egl_mtrack_leak`（8× 启停内存审计） | — | `5100 → 5100 KiB (+0 KiB)` | **`5100 → 5100 KiB (+0 KiB)`** | **+0 KiB**（零泄漏） |

---

## 3.2 开源基准 `vkmark` / `glmark2` 原生对照（Release APK）

条件：Redmi 22101317C（Snapdragon 695 / Adreno 619，Android 14 / API 34），`rosetta-release.apk`，`bazel run --config=rbe_run //tools/device -- gfxmark -serial 951bc1ce0622 -mask c0 ...`（原生侧通过 `-mask c0` 固定双大核 A78，容器侧保持 `top-app` 前台）。`vkmark` 使用自研三缓冲离屏 WSI 插件（`tests/bench/gfxmark/offscreen_window_system_plugin.cpp`，不依赖 Adreno 619 原厂驱动缺失的 `VK_EXT_headless_surface`），每场景运行 5 秒、覆盖全部 13 个官方默认场景；`glmark2` 使用上游 `null-glesv2` 离屏后端，每场景运行 3 秒、覆盖全部官方默认场景（原生 Adreno 619 不支持 `GL_OES_mapbuffer` 跳过 2 项 `buffer:map`，共同可比场景 31 项）。

### 总分对照

| 基准套件与口径 | 原生 Android（`Adreno 619`） | 容器客体（`GFXStream`） | 客体 / 原生 | 说明 |
| --- | ---: | ---: | ---: | --- |
| **`vkmark` 800×600**（Vulkan，全 13 场景） | **4776** | **4729** | **99.0%** | 全部 13 场景达 **91.4%～104.4%**，`effect2d blur` **99.1%** |
| **`vkmark` 1080×1920**（Vulkan，全 13 场景） | **1587** | **1491** | **94.0%** | 全部 13 场景达 **89.3%～100.2%**，`clear` **95.9%** |
| **`glmark2` 800×600 默认离屏**（GLES2，全 31 场景） | **3349** | **2117** | **63.2%** | 对称 ASG `eventfd` 唤醒 + CAS 通知去重 + `2 MiB / 256 KiB` 合批 + `rcDestroySyncKHRAsync`；常规与多 pass 场景达 **72.8%～101.3%**（`desktop shadow` 2.47×、`desktop blur` 2.02× 跃升）；末尾 8 项 `conditionals/function/loop` 连续跑满 90 秒受温控降频收敛至 ~2460 FPS（冷态单跑 3595–3756 FPS / 原生 76%–80%） |
| **`glmark2` 800×600 `--frame-end finish`**（GLES2 同口径，基线 `35fd56ae`） | **899** | **551** | **61.3%** | 每帧显式 `glFinish()` 对齐；常规绘制场景达 **63%～73%** |

### `vkmark` 全部 13 项官方场景明细（FPS）

| 场景 | 800×600 原生 | 800×600 容器 | 800×600 比例 | 1080×1920 原生 | 1080×1920 容器 | 1080×1920 比例 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `[vertex] device-local=true` | 5600 | 5832 | **104.1%** | 2234 | 2014 | **90.2%** |
| `[vertex] device-local=false` | 5892 | 5954 | **101.1%** | 2252 | 2087 | **92.7%** |
| `[texture] anisotropy=0` | 6003 | 5591 | **93.1%** | 1809 | 1649 | **91.2%** |
| `[texture] anisotropy=16` | 5889 | 5382 | **91.4%** | 1796 | 1603 | **89.3%** |
| `[shading] shading=gouraud` | 4576 | 4337 | **94.8%** | 1791 | 1651 | **92.2%** |
| `[shading] shading=blinn-phong-inf` | 4011 | 3837 | **95.7%** | 1526 | 1448 | **94.9%** |
| `[shading] shading=phong` | 3088 | 3152 | **102.1%** | 901 | 871 | **96.7%** |
| `[shading] shading=cel` | 2945 | 3003 | **102.0%** | 829 | 804 | **97.0%** |
| `[effect2d] kernel=edge` | 2231 | 2308 | **103.5%** | 532 | 533 | **100.2%** |
| `[effect2d] kernel=blur` | 1383 | 1371 | **99.1%** | 328 | 326 | **99.4%** |
| `[desktop] <default>` | 3558 | 3365 | **94.6%** | 1606 | 1557 | **96.9%** |
| `[cube] <default>` | 7856 | 7890 | **100.4%** | 2415 | 2331 | **96.5%** |
| `[clear] <default>` | 9059 | 9455 | **104.4%** | 2617 | 2509 | **95.9%** |
| **vkmark Score** | **4776** | **4729** | **99.0%** | **1587** | **1491** | **94.0%** |

### `glmark2` 代表场景明细（800×600，FPS）

| 场景 | 默认原生（EGL 1.5 sync） | 默认容器（EGL 1.5 sync + ASG） | 默认比例 | 同口径原生（`finish`） | 同口径容器（`finish`） | 同口径比例 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `[build] use-vbo=true` | 5293 | 3935 | **74.3%** | 1213 | 825 | **68.0%** |
| `[build] use-vbo=false` | 4297 | 959 | 22.3% | — | — | — |
| `[texture] texture-filter=mipmap` | 5814 | 3839 | **66.0%** | 1607 | 1017 | **63.3%** |
| `[shading] shading=phong` | 3636 | 3286 | **90.4%** | 953 | 690 | **72.4%** |
| `[shading] shading=cel` | 3623 | 3151 | **87.0%** | — | — | — |
| `[bump] bump-render=high-poly` | 1917 | 1663 | **86.8%** | 777 | 332 | 42.7% |
| `[effect2d] 5×5 blur` | 1348 | 1365 | **101.3%** | 654 | 269 | 41.1% |
| `[effect2d] edge` | 2208 | 2011 | **91.1%** | 611 | 515 | **84.3%** |
| `[pulsar] quads=5` | 3957 | 3578 | **90.4%** | — | — | — |
| `[desktop] effect=blur (4 windows)` | 963 | 843 | **87.5%** | 204 | 150 | **73.5%** |
| `[desktop] effect=shadow (4 windows)` | 2135 | 1554 | **72.8%** | — | — | — |
| `[ideas] speed=duration` | 2062 | 599 | 29.0% | — | — | — |
| `[buffer] update-method=subdata` | 167 | 102 | **61.1%** | 71 | 50 | **70.4%** |
| `[terrain] <default>` | 132 | 128 | **97.0%** | 54 | 61 | 113.0% |
| `[refract] <default>` | 267 | 242 | **90.6%** | 102 | 110 | 107.8% |
| `[conditionals] fragment-steps=0`（90 s 热态末尾 / 冷态单跑） | 4671 | 2460（冷态 3595–3756） | **52.7%**（冷态 ~78%） | — | — | — |
| **glmark2 Score（全量）** | **3349** | **2117** | **63.2%** | **899** | **551** | **61.3%** |

说明：部分场景容器侧略超原生（100.2%–104.4%），源于容器运行在前台 `top-app` 进程获得更高的 Adreno GPU 升频策略，而 `adb shell` 仅绑定大核 CPU；`[build] use-vbo=false` 与 `[ideas]` 受制于每帧 client-side 顶点数组上传及高频小 draw call 的 GLES 指令序列化成本；此外，MobileGlues 已补齐 `GL_EXT_framebuffer_object` 全套入口（含 `glGenFramebuffersEXT` 与 1D/3D FBO、非定长 RBO 映射），桌面 GL 离屏 `glmark2` 路径已可用（实屏全屏结果见第 3 节）。

---

## 4. 硬件视频解码（V4L2 M2M / VA-API，Qualcomm Venus）

条件：22101317C（Android 14 / API 34，Qualcomm Venus `c2.qti.{avc,hevc,vp9}.decoder`），历史基线 `867d03a8`（V4L2 M2M 与 VA-API 路径未变动），`rosetta_debug.apk`，ARM64 8 核，1920×1080 60 fps 码流（H.264 Main/High 含 B 帧、HEVC Main、VP9 Profile 0）。

| 测试项 | 结果 | 实测指标 / 说明 |
| --- | ---: | --- |
| V4L2 M2M & VA-API 1080p60 精度（各 4 路 × 60 帧） | **8 / 8 PASS** | 全部 **`PSNR y:inf u:inf v:inf average:inf`**（与 FFmpeg 软解逐比特一致） |
| 300 帧 1080p60 HEVC CPU 卸载（`ffmpeg -f null -`） | **~2.5× 降低** | 软解 CPU **18.02 s**（wall 6.45 s）vs VA-API 零拷贝 **7.10 s**（wall 7.49 s，含首帧初始化 ~1.5 s） |
| 300 帧 1080p60 H.264 High CPU 卸载（`ffmpeg -f null -`） | **~1.7–2.2× 降低** | 软解 CPU **11.53 s**（wall 5.38 s）vs VA-API 零拷贝 **6.83 s**（wall 7.22 s） |
| V4L2 M2M 零拷贝纯吞吐（59 帧 1080p H.264，无写盘） | **171 FPS** | 耗时 0.345 s |
| 130× 连续 open/decode/close 压测 | **PASS** | 100 轮耗时 16.22 s，FD 收敛回落（`128 → 191 → 183`，零泄漏） |

---

## 5. 离屏绘制与上传（相对 Android 原生 GLES 对照）

条件：荣耀 YAL-AL10（Kirin 980 / Mali-G76 r18p0，Android 10 / API 29），ARM64 release，全 8 核（`0xff`），`gfxstream` `5c921810` + `MobileGlues` `97558a69`。同源编译原生 Android GLES、客体 gfxstream GLES 与 MobileGlues 桌面 GL，每轮预热 12 批、测 72 批，三轮轮换取 p50 / p95 中位数（ms）。

| 每批工作 | Android 原生 GLES | 客体 gfxstream GLES | 客体桌面 GL（MobileGlues） | 桌面 GL / 原生（p50） |
| --- | ---: | ---: | ---: | ---: |
| 64×64，1 次绘制 | 0.52 / 0.81 | 1.19 / 2.29 | 0.92 / 1.45 | 1.75× |
| 64×64，256 次 4×4 绘制 | 2.69 / 3.18 | 5.39 / 5.90 | 5.46 / 5.90 | 2.03× |
| 1024×1024，1 次全屏填充 | 1.05 / 1.55 | 1.94 / 2.42 | 1.96 / 2.40 | 1.86× |
| 复用纹理，采样绘满 1024×1024 | 1.34 / 1.53 | 2.82 / 3.23 | 2.84 / 3.51 | 2.12× |
| 上传 4 MiB RGBA8 纹理再采样绘满 1024×1024 | 2.88 / 3.43 | 28.06 / 29.47 | 28.49 / 29.54 | 9.90× |

说明：上述 4 MiB 纹理上传数据采于旧 `virtio-gpu-pipe` 1 MiB 分片路径；现行 `3rdparty/gfxstream` 已统一使用 `virtio-gpu-asg`（2 MiB 写环 / 1 MiB Type-3 分块），新路径在 Mali-G76 上的原生对照尚未重测。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
| --- | --- |
| 多硬件 Overlay 平面（视频叠加）实屏矩阵 | 已验证主平面 `RosettaLayer-0` 全屏直扫与 2D/3D/Vulkan 吞吐；并发多平面硬件视频叠加（`plane[1..2]`）在独占 KMS 下的端到端帧率与功耗矩阵尚未补齐 |
| GNOME Shell 48 横屏热插拔与 IBus 端到端汉字提交 | GNOME Shell 48 竖屏主路径、触控应用网格与 GTK4 Console 已实机验证；横屏热插拔重探行为及 IBus `asl-ime` 汉字提交尚未完成实机收口 |
| Mesa Zink 与 Box64 x64 3D 基线 | 22101317C（Adreno 619）原厂 Vulkan 1.1.128 不满足 Zink（`zink_capable=false`）；换装 Turnip 后的 GL 4.6 对照及 Box64 x64 图形应用端到端帧率尚未建立独立基线 |
