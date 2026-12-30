# 图形、桌面渲染与硬件视频编解码实测

[文档目录](../README.md) · [图形架构](../subsystems/graphics/architecture.md) · [原生桌面](../subsystems/graphics/desktop.md) · [客体渲染栈](../subsystems/graphics/rendering.md) · [硬件编解码](../subsystems/media/codec.md) · [术语表](../guide/glossary.md)

**在 Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Android 14，1080×2400 @ 120 Hz，`rosetta-release.apk`，ARM64 8 核）上：三大未修改原生 Linux 桌面全部命中 Tier 1 HWC 直扫；桌面拖拽达 106.2 FPS、静置 10 秒全进程 CPU 0 ms、8× 连续压测 `EGL mtrack` 泄漏 +0 KiB；`GFXBench 5.0` Aztec Ruins 达原生 99.3% 几何均值，`vkmark` 800×600 达原生 99.0%；`builtin:turnip`（Vulkan 1.3.359）开启 `HOST_CAP_ZINK=1` 后，Mesa `27.0.0-devel` Zink 完整通过 OpenGL 4.6 Core/Compat、ES 3.2 与 `Xwayland` glamor + GLX DRI3，混合模式桌面直扫 `AslLayer-0`（`DEVICE`），全屏 3D `neverball` 实屏中位数 59.00 FPS 且 `EGL mtrack` 泄漏 +0 KiB；重负载真实桌面应用长稳（Firefox ESR 153 / Chromium 156 / VS Code 1.151 / LibreOffice 26.8.3.1 与 4 应用 240 s 并发，峰值 26 应用进程）全程 `AslLayer-0` 直扫、0 崩溃/0 OOM 杀进程且退出后 `EGL mtrack` 与客体 FD 均净增 +0（Chromium / VS Code 硬件 ANGLE GLES 稳态无重启，Firefox ESR 在 `builtin:turnip` + Zink 激活硬件 WebRender 达 59.47 FPS）；Box64 x86_64 经 `/mnt/asl/opt/graphics/lib/xta64/` 隔离后，GL / GLES / Vulkan（`vkmark`/`vkcube`/`glmark2`）端到端帧率达同机 ARM64 的 89.5%–109.5%（纯 `linux/amd64` 容器零 ARM64 依赖且像素校验逐比特一致）；独立 `CodecService`（Qualcomm Venus）实现 1080p60 硬件解码 171 FPS（`PSNR=inf`），无头 `/dev/video33` 1080p60 H.264 / HEVC 硬编达 52.15 / 47.92 FPS（300/300 零丢帧，客体 CPU 较 `libx264 veryfast` / `libx265 ultrafast` 分别降 13.0× / 30.0×、宿客总 CPU 降 4.8× / 11.0×），VA-API 同进程 0 跳转码达 34.14 / 37.15 FPS（客体 CPU 较 `libx264 veryfast` 降 9.9×），Phosh KMS 桌面 `zwlr_export_dmabuf_manager_v1` 零拷贝录屏达 92.32 FPS（V4L2）/ 30.66 FPS（VA-API）且全路径 `EGL mtrack` 泄漏 +0 KiB，缺装 `split_codec` 时 `dev.asl.graphics=true` 静默正常启动。**

---

## 现行条件与对比

### 1. 三大原生 Linux 桌面实机验收（Release APK）

条件：Redmi 22101317C（Adreno 619，API 34，1080×2400 @ 120 Hz），`rosetta-release.apk`（ARM64 8 核，`top-app`），未修改 Debian Trixie ARM64 镜像，经 `/mnt/asl/opt/graphics/bin/asl-desktop-session` 启动。

| 桌面环境 | 显示与渲染栈 | 实机验收结论 |
|---|---|---|
| **Phosh**（`phoc` 0.46 / `wlroots` 0.18.2 / `Xwayland`，[`phosh/Dockerfile`](../../tests/desktop/phosh/Dockerfile)） | Atomic KMS（`/dev/dri/card0`）+ 硬件 GLES2 + Tier 1 HWC `DEVICE` 直扫（`AslLayer-0` + `AslLayer-3`，零 `AslFallback`） | **PASS**：120 Hz 首帧直出，桌面拖拽 **106.2 FPS**，横竖屏热插拔 ~220 ms，5× 转场零闪烁，全面屏安全区、触控/中文输入法、双向剪贴板与 `asl-guest-agent` 0.00% 空闲 CPU 全通 |
| **Plasma Mobile / KWin 6**（`kwin_wayland` 6.3.6 / `Xwayland`，[`plasma-mobile/Dockerfile`](../../tests/desktop/plasma-mobile/Dockerfile)） | Atomic KMS + `KWIN_COMPOSE=O2ES` + 宿主 EGL 共享组隔离 + Tier 1 HWC `DEVICE` 直扫（零 `AslFallback`） | **PASS**：UID 1000 免密 `sudo`，`plasmashell`/`dolphin`/`kalk`/`qmlkonsole`/`kwrite` 并发硬件渲染（QtQuick 走 MobileGlues GL 4.0），`--kwin-im` 中文输入、剪贴板与热插拔全通 |
| **GNOME Shell 48.7 / Mutter 16**（`gnome-shell --wayland` / `Xwayland` / `ibus`） | Atomic KMS + 硬件 GBM / `COGL_DRIVER=gles2` + HWC `DEVICE` 直扫 | **PASS**：概览、触控网格、GTK4 `kgx` 与 IBus `asl-ime` 自动装载通过，`login1.User` 零告警 |

### 2. 实屏 2D `wl_shm`、桌面交互、应用启动与常驻资源（当前绝对成本）

条件：同第 1 节（22101317C，Adreno 619，`rosetta-release.apk`，ARM64 8 核，交互与静置指标采自提交 `d0afcace`；同机无原生 Linux 桌面对照）。

| 类别 / 场景 | 现行实测（绝对成本） | 关键明细 |
|---|---|---|
| `wl_shm` 1080×2400 局部 `256×256` 脏区（每帧填充 / 预填） | **83.78 FPS**（p50 11.86 ms）/ **78.61 FPS**（p50 12.74 ms） | Tier 1 HWC `DEVICE`（`AslLayer-0` = 1，零 `AslFallback`） |
| `wl_shm` 1080×2400 全帧 10.4 MiB 脏区（预填 / 每帧填充） | **46.82 FPS**（p50 20.93 ms）/ **41.61 FPS**（p50 23.76 ms） | 经 2 MiB `virtio-gpu-asg` 环上传与合成器重绘 |
| Phosh 桌面 / Nautilus `/usr` 拖拽（SF latency） | 桌面 **106.2 FPS** · GLES **82.9 FPS** · Vulkan **97.3 FPS** | 桌面 p50 8.35 ms / p95 16.71 ms；全部命中 Tier 1 直扫 |
| Phosh Nautilus `/usr/bin` 热滚动 / Plasma 抽屉滑动 | **16.6 FPS**（p50 33.8 ms）/ **45.6 FPS**（p50 17.1 ms） | ASG 双端 `sched_yield` 0 /s；真内核 `sync_file` 1,000 次 0 FD 泄漏 |
| 桌面应用稳态首帧启动（热 `SHC3` 中位数） | `kgx` **3.21 s** · `gnome-calculator` **3.70 s** · `gnome-text-editor` **4.49 s** · `nautilus /usr` **4.68 s** · `kwrite` **3.28 s** · `dolphin /usr` **5.14 s** | 完整 GTK4 / Qt6 应用冷起至首次呈现 |
| 原生输入与触控（`GameActivity` 4.4.2 + `libasl.graphics.client.so`） | **300/300 连续输入 · 6/6 触控点击** | 中文、退格、回车、Emoji 与双向剪贴板零丢字/零重复 |
| 桌面内 3D / Vulkan（全屏 `glmark2` / `vkcube`） | GLES2 **102 分** · MobileGlues GL 4.0 **102 分** · `vkcube` **50.6 FPS** | `texture` 110 FPS；`vkcube` 200 帧零 `EGL mtrack` 增量 |
| 8× 连续 GLES 泄漏压测与静置开销 | **+0 KiB**（`40,856 → 40,856 KiB`）· 静置 10 s 全进程 CPU **0 ms** | 静置 PSS：Phosh 冷 **81.5 MiB** / 热 **128.1 MiB**；Plasma Mobile **218.0 MiB**；后台隐藏 Dashboard `MainShellActivity` CPU **0.0%** |

### 3. `graphics` 9 项标准化图形回归门禁（Release APK）

条件：22101317C（Adreno 619，API 34），`rosetta-release.apk`（提交 `2f5f459f`，ARM64 8 核），`//tests/device -- graphics --rounds 2`（原生与客体逐比特核对像素校验和）。

| 用例 | 原生第 2 轮（FPS / p95） | 客体第 1 轮（FPS / p95） | 客体第 2 轮（FPS / p95） | 审计结论 |
|---|---:|---:|---:|---|
| `context_capacity`（48 独立上下文） | 765.9 / 0.96 ms | 51.1 / 22.51 ms | **88.4 / 16.56 ms** | **48/48 PASS**，像素校验一致 |
| `cross_group_image`（跨组 EGLImage + GBM） | 546.7 / 1.08 ms | 27.6 / 59.42 ms | **67.3 / 17.86 ms** | **PASS**，双校验和一致 |
| `concurrent_pipe_latency`（并发 4 路重负载回读） | 1338.4 / 1.45 ms | 123.0 / 16.39 ms | **322.0 / 6.37 ms** | **PASS**，热态 p95 **6.37 ms** |
| `compressed_textures`（NPOT ETC2 + ASTC 4×4） | 875.5 / 1.94 ms | 76.9 / 23.16 ms | **420.0 / 4.52 ms** | **PASS**，0 GL errors，硬件解压逐比特一致 |
| `desktop_gl_mobileglues`（MobileGlues GL 4.0） | — | 344.5 / 6.48 ms | **942.0 / 1.69 ms** | **PASS**，0 GL errors |
| `persistent_buffer_storage`（AHB 零拷贝 + `GL_KHR_no_error`） | — | 605.0 / 2.94 ms | **1166.4 / 2.16 ms** | **PASS**，双向一致性与硬件一致性探针通过 |
| `kms_scanout_xrgb8888` / `abgr8888`（120 Hz VSYNC） | — | 66.7 / 55.9 FPS | **89.4 / 90.9 FPS** | Tier 1 **`Layer=1 Fallback=0`** |
| `egl_mtrack_leak`（8× 启停） | — | `+0 KiB` | **`+0 KiB`** | `5100 → 5100 KiB`（零泄漏） |

### 4. 开源 GPU 基准原生对照（`vkmark` / `GFXBench 4.0` / `GFXBench 5.0`）

条件：22101317C（SM4375 / Adreno 619，API 34），`rosetta-release.apk`（`debuggable=false`，提交 `2f5f459f`，`cmd package compile -m speed -f`），`//tests/device -- gpubench --mask c0`（原生绑双核 A78，容器保 `top-app`）。`vkmark` 使用自研三缓冲离屏 WSI 插件（5 s/场景，全 13 场景）；`GFXBench` 4.0（60–62 s/场景，硬件 ETC2）与 5.0 Aztec Ruins（64.3 s/场景，硬件 ASTC）均零 GL/EGL/Vulkan 报错。

#### 总分汇总

| 基准套件 | 原生 Android（Adreno 619） | 容器客体（GFXStream） | 客体 / 原生 | 说明 |
|---|---:|---:|---:|---|
| **`vkmark` 800×600**（Vulkan，全 13 场景） | **4,776** | **4,729** | **99.0%** | 单场景 91.4%–104.4% |
| **`vkmark` 1080×1920**（Vulkan，全 13 场景） | **1,587** | **1,491** | **94.0%** | 单场景 89.3%–100.2% |
| **`GFXBench 4.0` 1080p 离屏**（GLES 3.0/3.1，5 场景） | 见明细 | 见明细 | **85.5%**（几何均值） | 4 项 GPU 受限场景 **97.7%–100.6%**；CPU 压测 `gl_driver2_off` **47.1%** |
| **`GFXBench 5.0` Aztec Ruins**（ES 3.2 + Vulkan，4 场景） | 见明细 | 见明细 | **99.3%**（几何均值） | ES 3.2 **99.4%–100.0%**，Vulkan **98.8%–99.0%**；Vulkan 较 ES 3.2 快 **+4.0%–4.5%** |

#### `vkmark` 全 13 场景明细（FPS）

| 场景 | 800×600 原生 | 800×600 容器 | 比例 | 1080×1920 原生 | 1080×1920 容器 | 比例 |
|---|---:|---:|---:|---:|---:|---:|
| `[vertex] device-local=true` / `false` | 5,600 / 5,892 | 5,832 / 5,954 | **104.1% / 101.1%** | 2,234 / 2,252 | 2,014 / 2,087 | **90.2% / 92.7%** |
| `[texture] anisotropy=0` / `16` | 6,003 / 5,889 | 5,591 / 5,382 | **93.1% / 91.4%** | 1,809 / 1,796 | 1,649 / 1,603 | **91.2% / 89.3%** |
| `[shading] gouraud` / `blinn-phong-inf` | 4,576 / 4,011 | 4,337 / 3,837 | **94.8% / 95.7%** | 1,791 / 1,526 | 1,651 / 1,448 | **92.2% / 94.9%** |
| `[shading] phong` / `cel` | 3,088 / 2,945 | 3,152 / 3,003 | **102.1% / 102.0%** | 901 / 829 | 871 / 804 | **96.7% / 97.0%** |
| `[effect2d] edge` / `blur` | 2,231 / 1,383 | 2,308 / 1,371 | **103.5% / 99.1%** | 532 / 328 | 533 / 326 | **100.2% / 99.4%** |
| `[desktop]` / `[cube]` / `[clear]` | 3,558 / 7,856 / 9,059 | 3,365 / 7,890 / 9,455 | **94.6% / 100.4% / 104.4%** | 1,606 / 2,415 / 2,617 | 1,557 / 2,331 / 2,509 | **96.9% / 96.5% / 95.9%** |

#### `GFXBench 4.0` 与 `GFXBench 5.0` 离屏明细（FPS）

| 场景 | 分辨率与 API | 原生 Android | 容器客体 | 客体 / 原生 |
|---|---|---:|---:|---:|
| `gl_manhattan_off`（Manhattan 3.0） | 1080p · GLES 3.0 | 42.61 | 41.64 | **97.7%** |
| `gl_manhattan31_off`（Manhattan 3.1） | 1080p · GLES 3.1 | 30.53 | 30.22 | **99.0%** |
| `gl_driver2_off`（Driver Overhead 2） | 1080p · GLES 3.0 | 118.09 | 55.64 | **47.1%** |
| `gl_alu2_off`（ALU 2） | 1080p · GLES 3.0 | 56.41 | 56.21 | **99.6%** |
| `gl_fill2_off`（Texturing / Fill 2） | 1080p · GLES 3.0 | 29.29 | 29.48 | **100.6%** |
| `gl_5_normal_off`（Aztec Ruins Normal） | 1080p · GLES 3.2 | 18.49 | 18.49 | **100.0%** |
| `gl_5_high_off`（Aztec Ruins High） | 1440p · GLES 3.2 | 6.81 | 6.77 | **99.4%** |
| `vulkan_5_normal_off`（Aztec Ruins Normal） | 1080p · Vulkan | 19.56 | 19.32 | **98.8%** |
| `vulkan_5_high_off`（Aztec Ruins High） | 1440p · Vulkan | 7.11 | 7.04 | **99.0%** |

### 5. Vulkan 1.1+ / Mesa 27.0-devel Zink 与 `Xwayland` DRI3 实测（Release APK）

条件：Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Android 14 / API 34，8 GiB RAM，1080×2400 @ 120 Hz），`rosetta-release.apk`（`debuggable=false`，`cmd package compile -m speed -f`，ARM64 8 核，基于提交 `734d47f9` 并合入 `libGLESv3_CM.so`、`HAVE_X11_DRM` 与非 PCI `can_present_on_device` 修复）。离屏吞吐以原生 Android Qualcomm 驱动为对照；桌面与 X11 实屏项同机无原生 Linux 对照，标为当前绝对成本。

#### 5.1 宿主驱动探测、`HOST_CAP_ZINK` 门禁与 OpenGL 4.6 验证

| 驱动配置（`dev.asl.graphics.vulkan-driver`） | 宿主探测与客体 `vulkaninfo` | `HOST_CAP_ZINK` 与门禁验证 |
|---|---|---|
| 默认 `system`（高通原厂） | `Adreno (TM) 619`，Vulkan `1.1.128`（63 扩展，`AndroidAhb` 零拷贝，一致性 `1.2.0.1`） | `zink_capable=false`（缺 `logicOp`、`transform_feedback`、`robustness2(nullDescriptor)`、`timeline_semaphore`）；`-e ASL_GL_BACKEND=zink` 与非法值均硬失败 `exit 125` |
| `builtin:turnip`（开源 Mesa Turnip） | `libvulkan_freedreno.so`（`faux123-1.3.1-32dfa03f0d`），`Turnip Adreno (TM) 619`，Vulkan **`1.3.359`**（158 扩展，`AndroidAhb` 零拷贝，一致性 `1.2.7.1`） | **`zink_capable=true`**，注入 `LD_LIBRARY_PATH=/mnt/asl/opt/graphics/lib/zink:/mnt/asl/opt/graphics/lib` 与 `MESA_LOADER_DRIVER_OVERRIDE=zink` |

- **OpenGL 4.6 Core / Compat 与 ES 3.2 正确性**：`builtin:turnip` + `ASL_GL_BACKEND=zink` 下，`eglinfo -B`（GBM / Surfaceless / Platform Device 三平台）与 `Xwayland` `:0` `glxinfo -B` 均报告 **`4.6 (Core Profile) Mesa 27.0.0-devel`（GLSL `4.60`）**、**`4.6 (Compatibility Profile) Mesa 27.0.0-devel`（GLSL `4.60`）** 与 **`OpenGL ES 3.2 Mesa 27.0.0-devel`（GLSL ES `3.20`）**，渲染器为 `zink Vulkan 1.3(Virtio-GPU GFXStream (Turnip Adreno (TM) 619) (MESA_TURNIP))`。
- **像素回读与跨后端逐比特核对**：独立无头 C 探针在 GL 4.6 Core（`#version 460 core` + `std430` SSBO + `glDrawArraysInstancedBaseInstance`）回读 `RGBA=[51,102,204,255]`，在 GL 4.6 Compat（固定管线 `glBegin(GL_QUADS)/glEnd`）回读 `RGBA=[204,102,51,255]`，均 `glGetError=0x0`；`probe_gl gl150`（`FNV1A=0xece8e5c5`）与 `gfxbench desktop_gl_mobileglues`（校验和 `3163364679332930341`）在 `system` MobileGlues GL 4.0（**2,281.93 FPS**，p95 0.50 ms）与 `builtin:turnip` Zink GL 4.6（**113.92 FPS**，p95 9.10 ms，`EGL_PLATFORM=surfaceless`）之间逐比特一致。

#### 5.2 Vulkan ASG 吞吐对照（原生 Qualcomm vs ASL `system` vs ASL `builtin:turnip`）

条件：同第 5 节，单轮测量；`vkmark 2025.01`（全 13 场景 × 5 s 离屏），`GFXBench 5.0` Aztec Ruins（硬件 ASTC，64.5–68.1 s 离屏）。

| 基准 / 场景 | 原生 Android（高通） | ASL `system`（高通） | ASL `builtin:turnip`（Turnip 1.3） | `builtin:turnip` / 对照 |
|---|---:|---:|---:|---:|
| **`vkmark` 800×600 总分**（全 13 场景） | **5,024** | **4,693**（93.4%） | **2,830** | **56.3%**（对原生） |
| `vkmark` 800×600：`cube` / `clear` / `desktop` | 8,281 / 9,741 / 3,554 | 8,261 / 7,388 / 3,431 | 8,045 / 7,815 / 3,166 | **97.2% / 80.2% / 89.1%** |
| `vkmark` 800×600：`effect2d:edge` / `blur` | 2,419 / 1,473 | 2,329 / 1,468 | **3,742** / 1,328 | **154.7% / 90.2%** |
| `vkmark` 800×600：`vertex(dev)` / `texture(0)` / `phong` | 6,357 / 6,070 / 3,344 | 6,071 / 5,656 / 3,246 | 1,799 / 1,623 / 1,440 | 28.3% / 26.7% / 43.1% |
| **`vkmark` 1080×1920 总分**（全 13 场景） | **1,562** | **1,512**（96.8%） | **814** | **52.1%**（对原生） |
| `vkmark` 1080×1920：`cube` / `clear` / `effect2d:edge` | 2,412 / 2,599 / 584 | 2,326 / 2,548 / 583 | 2,312 / 2,580 / **938** | **95.9% / 99.3% / 160.6%** |
| **`GFXBench 5.0` `vulkan_5_normal_off`**（1080p Vulkan） | **19.36 FPS** | **19.22 FPS**（99.3%） | **17.80 FPS** | **91.9%**（对原生，92.6% 对 `system`） |
| **`GFXBench 5.0` `vulkan_5_high_off`**（1440p Vulkan） | **7.07 FPS** | **7.06 FPS**（99.9%） | **6.89 FPS** | **97.5%**（对原生，97.6% 对 `system`） |
| **`GFXBench 5.0` `gl_5_normal_off`**（1080p ES 3.2） | — | **18.20 FPS**（直通 GLES） | **15.47 FPS**（Zink ES 3.2） | **85.0%**（Zink 对直通 GLES） |

#### 5.3 `glmark2-wayland` 与 `Xwayland` glamor / GLX DRI3 / XCB WSI（当前绝对成本）

条件：同第 5 节，在 Phosh KMS 桌面（`1080×2306 @ 120 Hz`）内对比 Mode 3（`system`）与 Mode 2（`builtin:turnip` 混合模式，3D 进程设 `ASL_GL_BACKEND=zink`）。

| 基准与分辨率 | 渲染路径 | 总分 | `build` | `texture` | `shading`（`phong`） | `terrain` | `shadow` | `refract` | `ideas` | `jellyfish` |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `glmark2-wayland --off-screen`（800×600） | `system` MobileGlues GL 4.0 | **172** | 263 | 326 | 165 | 31 | 166 | 40 | 146 | 98 |
| `glmark2-wayland --off-screen`（800×600） | `turnip` Zink GL 4.6 | **109**（63.4%） | 158 | 142 | 117 | 28 | 65 | 14 | 80 | 80 |
| `glmark2-wayland --fullscreen`（1080×2306） | `system` MobileGlues GL 4.0 | **74** | 87 | 84 | 82 | 49 | 74 | 34 | 72 | 78 |
| `glmark2-wayland --fullscreen`（1080×2306） | `turnip` Zink GL 4.6 | **45**（60.8%） | 62 | 60 | 41 | 20 | 37 | 11 | 42 | 41 |
| `glmark2-es2-wayland --off-screen`（800×600） | `system` 直通 GLES 3.2 | **180** | 265 | 332 | 195 | 28 | 166 | 39 | 149 | 98 |
| `glmark2-es2-wayland --off-screen`（800×600） | `turnip` Zink ES 3.2 | **110**（61.1%） | 154 | 141 | 122 | 27 | 67 | 14 | 82 | 80 |
| `glmark2-es2-wayland --fullscreen`（1080×2306） | `system` 直通 GLES 3.2 | **74** | 87 | 84 | 83 | 44 | 74 | 34 | 73 | 78 |
| `glmark2-es2-wayland --fullscreen`（1080×2306） | `turnip` Zink ES 3.2 | **46**（62.2%） | 62 | 61 | 42 | 19 | 37 | 11 | 42 | 42 |

- **`Xwayland` glamor + GLX DRI3**：`/proc/<Xwayland>/maps` 实证硬件 `glamor` 绑定 `libasl.graphics.{egl,gbm}.so`、`libGLESv2_emulation.so` 与 `libepoxy.so.0`（零 `llvmpipe`）；`xdpyinfo` 确认 `DRI3`、`Present`、`GLX`、`MIT-SHM` 全启用。随包 `libGL_zink.so` 在 `:0` 上输出 `direct rendering: Yes`、`Accelerated: yes`、`4.6 (Core/Compat) Mesa 27.0.0-devel`；`glxgears -info` 达 **59.24 FPS**（实屏 SF `AslLayer-0` **57.70 FPS**，p50 16.71 ms，p95 25.03 ms，帧差分非黑且 RGB 正确）。
- **Vulkan WSI（XCB DRI3 vs Wayland）**：`vkcube --wsi xcb --c 200` 在 `builtin:turnip` 达实屏 SF **67.92 FPS**（p50 16.69 ms，p95 16.77 ms，0% jank），在 `system` 达 **71.16 FPS**（p50 16.68 ms，p95 16.77 ms，0% jank）；同屏 `vkcube --wsi wayland --c 200` 分别为 **79.81 FPS**（p50 8.80 ms，0% jank）与 **80.07 FPS**（p50 8.93 ms，0% jank），全部命中 Tier 1 `AslLayer-0`（`DEVICE`，`AslFallback=0`）。

#### 5.4 独占 KMS 桌面模式对照与复杂 3D 应用（`/usr/games/neverball`）实屏开销（当前绝对成本）

条件：同第 5 节，Phosh KMS 桌面（`1080×2306 @ 120 Hz`）；PSS 与 `EGL mtrack` 均按二进制 `MiB`（`KiB / 1024`）折算。

| 指标 | Mode 1：全桌面 Zink（`builtin:turnip` + 全局 Zink） | Mode 2：混合模式（`builtin:turnip`，原生 `phoc` + 按需 Zink，推荐） | Mode 3：`system`（高通原生 `phoc` + MobileGlues） |
|---|---|---|---|
| HWC 呈现层 | `AslFallback`（`CLIENT`，`wlroots` `XRGB8888` 格式 `5` 边界） | **`AslLayer-0`（`DEVICE`），`AslFallback=0`** | **`AslLayer-0`（`DEVICE`），`AslFallback=0`** |
| 静置客体 CPU（`phoc`/`Xwayland`/`phosh`/`agent`） | 0.0%（宿主 `top`） | **0.00% / 0.00% / 0.00% / 0.00%** | **0.00% / 0.00% / 0.20% / 0.00%** |
| 静置整套 / `GraphicsService` PSS（`EGL mtrack`） | 1,851.1 / 406.2 MiB（211.2 MiB） | **1,553.2 / 278.6 MiB（10.1 MiB）** | **1,522.7 / 129.9 MiB（9.6 MiB）** |
| 静置客体进程 PSS（`phoc` / `Xwayland` / `phosh`） | 142.2 / 104.0 / 253.5 MiB | 103.4 / 87.4 / 240.6 MiB | 91.9 / 82.7 / 223.8 MiB |
| Phosh 快捷栏滑动实屏 SF FPS（p50 / p95） | — | **49.19 FPS**（16.75 / 33.46 ms） | **47.87 FPS**（17.11 / 33.76 ms） |

- **全屏 3D 应用（`/usr/games/neverball`，Mode 2 混合模式 + Mesa 27.0 Zink GL 4.6 Compat over X11 GLX DRI3）**：
  - **实屏 FPS**：SurfaceFlinger `AslLayer-0`（`DEVICE`，`AslFallback=0`，5 组采样）中位数 **59.00 FPS**（55.31–61.11 FPS，p50 16.71 ms，p95 25.07 ms，max 25.13–33.41 ms，4/5 采样段 0% jank），实屏截帧动态变化且零画面撕裂或色偏。
  - **CPU 占用**：宿主 `top` 采样 `runsc-sandbox` ~120%、`neverball` ~108%、`GraphicsService` ~56%、`phoc` ~35%、`Xwayland` ~18%；客体 `/proc/stat` 采样 `neverball` 175.8%、`phoc` 66.8%、`Xwayland` 39.7%、`phosh` 0.0%。
  - **PSS 与显存泄漏审计**：整套 Rosetta PSS 1,844.9 → 峰值 **2,008.9 MiB**（`GraphicsService` 355.9 MiB、`neverball` 151.8 MiB、`runsc-sandbox` 138.2 MiB、`phoc` 103.8 MiB、`Xwayland` 81.7 MiB、`phosh` 237.1 MiB）→ 退出后 1,698.5 MiB；总 `EGL mtrack` `51,452 → 134,152 → 51,452 KiB`（**`+0 KiB`**，零泄漏）。`system` 下默认 MobileGlues 不实现 X11 GLX，无法直跑 GLX 桌面 3D 游戏，印证混合模式按需启用 Zink 的实用边界。

### 6. Box64 x86_64 3D 渲染与 `/mnt/asl/opt/graphics/lib/xta64/` 隔离实测（Release APK）

条件：Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Android 14 / API 34，8 GiB RAM，1080×2400 @ 120 Hz），`rosetta-release.apk`（`debuggable=false`，`cmd package compile -m speed -f`，基于提交 `734d47f9` 并合入 `bazel/patches/box64_x64_abi_and_xcb.patch`），同屏 Phosh KMS 桌面（`1080×2306 @ 120 Hz`）对比 `x86_64`（经 `/mnt/asl/opt/xta64/boot` 与 `/mnt/asl/opt/graphics/lib/xta64/`）与同机原生 `ARM64` 客体；`vkmark --winsys headless --size 800x600` 统一 13 场景 × 2 s 离屏，`glmark2` 离屏 800×600 / 全屏 1080×2306。

#### 6.1 端到端性能对照（Box64 x86_64 vs 同机 ARM64 客体）

| 工作负载与渲染栈 | `system` x64 | `system` ARM64 | x64 / ARM64 | `builtin:turnip` x64 | `builtin:turnip` ARM64 | x64 / ARM64 |
|---|---:|---:|---:|---:|---:|---:|
| `vkmark --winsys headless`（Vulkan，13×2 s） | **266** | 267 | **99.6%** | **256** | 258 | **99.2%** |
| `vkcube --wsi wayland --c 200`（实屏 SF FPS） | **75.25** | 80.07 | **94.0%** | **72.5–74.3** | 79.81 | **92.0%** |
| `vkcube --wsi xcb --c 200`（实屏 SF FPS，`rc=0`） | **69.00** | 71.16 | **97.0%** | **60.76** | 67.92 | **89.5%** |
| `es2gears_wayland`（GLES2，实屏 SF FPS） | **79.54–80.08** | — | — | — | — | — |
| `glxgears`（X11 GLX DRI3 Zink GL 4.6） | — | — | — | **60.27–68.87**（SF **70.45**） | 59.24（SF 57.70） | **116%** |
| `glmark2-es2-wayland --off-screen`（800×600） | **195**（直通 ES 3.2） | 180 | **108.3%** | **108**（Zink ES 3.2） | 110 | **98.2%** |
| `glmark2-es2-wayland --fullscreen`（1080×2306） | **81**（SF 103.0–110.9） | 74 | **109.5%** | — | 46 | — |
| `glmark2-wayland --off-screen`（800×600） | **175**（MobileGlues 4.0） | 172 | **101.7%** | **107**（Zink GL 4.6） | 109 | **98.2%** |
| `glmark2-wayland --fullscreen`（1080×2306） | **80**（SF 94.4–103.2） | 74 | **108.1%** | **46**（SF 62.4–66.2，*`AslFallback`*） | 45 | **102.2%** |

*注：`builtin:turnip` 下全屏 Wayland Zink 直接扫描输出触发已知的格式 `5`（`HAL_PIXEL_FORMAT_BGRA_8888`）`AslFallback` 边界（p50 16.7 ms、0% jank）；`glxgears`、`vkcube`（Wayland / XCB）与全部 `system` 实屏项均命中 Tier 1 `AslLayer-0`（`DEVICE`，`AslFallback=0`）。*

#### 6.2 隔离性、正确性与回归审计

- **纯 `linux/amd64` 容器零 ARM64 依赖实证**：在不含任何 `/usr/lib/aarch64-linux-gnu/` 共享库的纯 `amd64` Debian Trixie 容器内（`EGL_PLATFORM=surfaceless`），`system` 与 `builtin:turnip` + Zink 双驱动均完整通过：`probe_gles2`（`FNV1A=0x02263dc5`）、`probe_gl` `gl150` / `core46` / `compat46`（`0xece8e5c5` / `0x8e5e1dc5` / `0x826f9dc5`）与 `probe_vulkan`（`RGBA=[51,102,153,255]`）全部与同机 ARM64 逐比特一致（`GL_ERR=0x0`）；无头 6 场景 `vkmark` 800×600 得分为 `system` **274**、`builtin:turnip` **337**。
- **`/mnt/asl/opt/graphics/lib/xta64/` 隔离审计**：全 10 份运行期 `/proc/<pid>/maps` 与 `BOX64_LOG=1` 证实全部 x86_64 3D 进程均经 `/mnt/asl/opt/xta64/boot` 的 `DT_RPATH` 自发现 `/mnt/asl/opt/graphics/lib/xta64/*` 与 `lib/{private,zink/private}/*`，**零**混载容器 `/usr/lib/aarch64-linux-gnu/` 图形/WSI 库且**零**回落 `llvmpipe`/`lavapipe`；`DISPLAY=:0 glxinfo -B` 在 x86_64 进程内报告 `direct rendering: Yes`、`4.6 (Core Profile) Mesa 27.0.0-devel` 与 `OpenGL ES 3.2 Mesa 27.0.0-devel`。
- **ABI 稳定性与显存审计**：`extra_env=0..3` 奇偶环境变量对齐检查跨纯 `amd64` 与桌面 `system`/`builtin:turnip` **16/16 `rc=0`**，`vkcube --wsi xcb` 与 `vulkaninfo(DISPLAY=:0)` 双驱动 `rc=0` 干净退场；Box64 官方 58 项测试集在同包上取得 **34/34 x64 逐字节通过**、**24/24 x86 `rc=0`**（23 项逐字节通过，`fork_32bits` 仅父子进程 stdout 行序不同）。显存方面，`system` 全套跑后 `GraphicsService` `EGL mtrack` 为 `9,836 → 10,348 KiB`（`+512 KiB`）；`builtin:turnip` 为 `9,836 → 25,054 KiB`（`+15,218 KiB`，即全屏 Zink 首次触发 `AslFallback` 分配的单份 `OffscreenRing`，SurfaceFlinger 同步 `+14,706 KiB`）。

### 7. 重负载真实桌面应用长稳实测（Release APK）

条件：Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Android 14 / API 34，8 GiB RAM，1080×2400 @ 120 Hz），Phosh KMS 桌面容器（Debian Trixie ARM64，`/dev/shm` 512 MiB），`rosetta-release.apk`（`debuggable=false`，`cmd package compile -m speed -f`，基于提交 `734d47f9` 并合入 `-Wl,-Bsymbolic-functions` 去 `RTLD_DEEPBIND` 与 gVisor `sendmsg` 过滤 `MSG_CMSG_CLOEXEC` 修复）；每项执行连续交互滚屏/编辑长稳并同步采集 SurfaceFlinger `--latency`、整套 Rosetta Host+Guest PSS、`EGL mtrack`、客体 `/proc/<pid>/fd` 计数与 `am_kill`/`lmkd` 事件（同机无原生 Linux 对照，标为当前绝对成本；二进制 `KiB`/`MiB`）。

| 应用与驱动配置 | 时长 | 渲染路径与进程稳态 | 实屏 SF FPS（p50） | Host+Guest 峰值 PSS | 峰值 `EGL mtrack`（退出净增） | 客体 FD（前→峰→后） | 崩溃 / `am_kill` |
|---|---:|---|---|---:|---:|---|---|
| **Firefox ESR `153.9.0esr`**（`system`，原生 Wayland） | 180 s | 原生 `wayland-proxy` 零报错；MobileGlues `eglCreateContext` `0x300d`/`0x3000` 退回 SW-WR | 峰值 **47.88**（16.67 ms），活跃中位数 7.17 | **3,065.9 MiB**（`3,139,437 KiB`） | 49.9 MiB（**`+0 KiB`**） | `160 → 650 → 181` | `0 / 0` |
| **Firefox ESR `153.9.0esr`**（`builtin:turnip` 混合模式 + Zink） | 实时复验 | **硬件 WebRender**（`libEGL_zink` / `libGL_zink` / `libgallium_zink`，零 `EGLContext` 报错） | **43.25–59.47**（16.70 ms，jank 1.3%） | **2,965.0 MiB**（`3,036,151 KiB`） | **284.2 MiB**（运行期 `+234.4 MiB`，**`+0 KiB`**） | — | `0 / 0` |
| **Chromium `156.0.8078.159`**（`system`，Wayland + ANGLE GLES） | 180 s | **硬件 ANGLE GLES**（GPU `PID 563 → 563` 零重启，绑定 `libEGL_emulation`/`libGLESv2_emulation`，零 SwiftShader） | 峰值 **30.57**（16.71 ms），活跃中位数 **19.62** | **3,018.8 MiB**（`3,091,245 KiB`） | **165.7 MiB**（运行期 `+116.0 MiB`，**`+0 KiB`**） | `181 → 647 → 192` | `0 / 0` |
| **VS Code `1.151.1`**（`system`，50 文件 / 18.5k LOC 工作区） | 180 s | **硬件 Electron ANGLE GLES**（GPU `PID 778 → 778` 零重启，零 SwiftShader） | 编辑脉冲 1.88–8.55（峰值 8.55，116.96 ms） | **3,218.8 MiB**（`3,296,090 KiB`） | **125.6 MiB**（运行期 `+75.9 MiB`，**`+0 KiB`**） | `192 → 775 → 192`（**`+0`**） | `0 / 0`* |
| **LibreOffice Writer `26.8.3.1`**（`system`，50 页 `.docx`） | 90 s | GTK3 原生 Wayland（视觉滚屏变动 2/3，`non_black=93.4%`） | 中位数 **7.04** / 峰值 10.11（129.49 ms） | **2,243.2 MiB**（`2,297,083 KiB`） | 50.2 MiB（**`+0 KiB`**） | `229 → 266 → 229`（**`+0`**） | `0 / 0` |
| **LibreOffice Calc `26.8.3.1`**（`system`，5,000 行 `=SUM` `.xlsx`） | 90 s | GTK3 原生 Wayland（视觉滚屏变动 3/3，`non_black=92.3%`） | 中位数 **8.63** / 峰值 9.21（131.53 ms） | **2,247.4 MiB**（`2,301,388 KiB`） | 50.2 MiB（**`+0 KiB`**） | `229 → 264 → 229`（**`+0`**） | `0 / 0` |
| **4 应用并发长稳**（Firefox + LibreOffice + VS Code + Chromium，`system`） | 240 s + 30 s 冷却 | 峰值 **26 应用进程**（客体总计 47 进程），GPU `PID 1238 → 1238` 零重启，视觉滚屏变动 2/3 | 峰值 **26.82**（25.12 ms），活跃中位数 **12.32** | **4,148.0 MiB**（`4,247,502 KiB`）→ 冷却 **1,420.9 MiB** | **163.4 MiB**（运行期 `+113.7 MiB`，冷却后 **`+0 KiB`**） | `192 → 1,250 → 192`（**`+0`**） | **`0 / 0`** |

*注：全部 7 项长稳全程命中 Tier 1 `AslLayer-0`（`DEVICE`，`AslFallback=0`）；\*VS Code 期间系统仅回收无关后台 `com.miui.weather2`，Rosetta/ASL 全程零 `am_kill`/零 `lmkd`/零崩溃。同版本 Release APK 上 `gfxbench desktop_gl_mobileglues` 同步复验通过（`2,514.64 FPS`，p50 0.241 ms，`gl_errors=0`，校验和 `3163364679332930341`）。*

### 8. 独立 `CodecService` 与硬件视频编解码 / VA-API / 零拷贝录屏实测

#### 8.1 硬件视频解码（`/dev/video32` V4L2 M2M / VA-API）

条件：22101317C（API 34，Qualcomm Venus `c2.qti.{avc,hevc,vp9}.decoder`），提交 `867d03a8`（V4L2 M2M / VA-API 解码通路未变动），`rosetta-debug.apk`，ARM64 8 核，1080p60 码流（H.264 / HEVC / VP9）。

| 测试项 | 结果 | 实测指标 |
|---|---|---|
| V4L2 M2M & VA-API 1080p60 精度（8 路 × 60 帧） | **8 / 8 PASS** | 全部 **`PSNR=inf`**（与 FFmpeg 软解逐比特一致） |
| 300 帧 HEVC / H.264 High CPU 卸载（`ffmpeg -f null -`） | **~2.5× / ~1.7–2.2× 降低** | HEVC 软解 CPU 18.02 s vs VA-API **7.10 s**；H.264 软解 11.53 s vs VA-API **6.83 s** |
| V4L2 M2M 零拷贝纯解码吞吐（59 帧 1080p H.264） | **171 FPS** | 耗时 0.345 s |
| 130× 连续 open/decode/close 压测 | **PASS** | 100 轮耗时 16.22 s，FD 收敛无泄漏 |

#### 8.2 无头硬编（`/dev/video33`）与 VA-API 0 跳转码（Release APK）

条件：Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Qualcomm Venus `c2.qti.{avc,hevc}.encoder` + `c2.qti.{avc,hevc,vp9}.decoder`，Android 14 / API 34），`rosetta-release.apk`（`debuggable=false`，`cmd package compile -m speed -f`，ARM64 8 核，基于提交 `88b0d0f7` 并合入本轮 `CodecService` 色彩 dataspace、`priority=1`、`encMinCaptureBufs=16`、`RGBA32`/`RGBX32` 与 0 跳裁切修复）。输入为 1080p60 300 帧（5 s、`testsrc2`、`8 Mbps`、`GOP=60`），默认 FFmpeg 命令（无 `-num_capture_buffers` 覆盖）；对照同机同容器 FFmpeg 软编（`libx264`/`libx265`）。硬件 Surface 编码器按 BT.601 Limited 转换并如实标注 `smpte170m/tv` VUI，RGB PSNR 将源按源色域、编码输出按其内嵌 `smpte170m` VUI 同转 `rgb24` 后测算。

| 场景与路径 | 帧数 | 墙钟 / 帧率 | 码率 | RGB PSNR | 客体 CPU（`user+sys`） | 宿主 CPU（Sentry / QTI C2 / Codec） | `CodecService` 峰值 PSS / `EGL mtrack`（退出净增） |
|---|---:|---|---:|---:|---|---|---|
| 无头 `h264_v4l2m2m`（1080p60 NV12） | 300/300 | **5.75 s（52.15 FPS）** | 7.81 Mbps | **31.50 dB** | **4.87 s（87%）** | 3.29 s / 2.69 s / 2.43 s | 75.6 MiB / 16.0 MiB（**`+0 KiB`**） |
| 无头 `hevc_v4l2m2m`（1080p60 NV12） | 300/300 | **6.26 s（47.92 FPS）** | 7.68 Mbps | **31.29 dB** | **4.96 s（81%）** | 3.48 s / 2.73 s / 2.39 s | 84.0 MiB / 24.0 MiB（**`+0 KiB`**） |
| 对照：软编 `libx264 ultrafast`（raw NV12） | 300/300 | 4.43 s（67.71 FPS） | 8.37 Mbps | — | 22.85 s（538%） | — | — |
| 对照：软编 `libx264 veryfast`（raw NV12） | 300/300 | 10.82 s（27.73 FPS） | 8.08 Mbps | — | 63.28 s（595%） | — | — |
| 对照：软编 `libx265 ultrafast`（raw NV12） | 300/300 | 22.26 s（13.48 FPS） | 8.45 Mbps | — | 148.53 s（672%） | — | — |
| VA-API 0 跳 H.264→H.264（`1920×1080`） | 300/300 | **8.79 s（34.14 FPS）** | 7.63 Mbps | **31.60 dB** | **6.86 s（79%）** | 4.75 s / 3.90 s / 2.91 s | 221.7 MiB / 187.0 MiB（**`+0 KiB`**） |
| VA-API 0 跳 H.264→HEVC（`1920×1088`*） | 300/300 | **8.07 s（37.15 FPS）** | 7.64 Mbps | —* | **6.88 s（87%）** | 4.75 s / 3.98 s / 3.04 s | 221.7 MiB / 187.0 MiB（**`+0 KiB`**） |
| VA-API `hwupload` NV12→H.264（`1920×1080`） | 300/300 | **8.01 s（37.48 FPS）** | 7.81 Mbps | **31.50 dB** | **5.81 s（74%）** | 3.78 s / 2.58 s / 1.95 s | 54.9 MiB / 16.0 MiB（**`+0 KiB`**） |
| 对照：软转码 `libx264 ultrafast`（MP4→MP4） | 300/300 | 5.07 s（59.13 FPS） | 8.36 Mbps | 33.72 dB | 26.83 s（550%） | Sentry 2.65 s | — |
| 对照：软转码 `libx264 veryfast`（MP4→MP4） | 300/300 | 11.36 s（26.40 FPS） | 8.08 Mbps | 36.01 dB | 67.68 s（604%） | Sentry 6.98 s | — |

- **卸载倍率与码流完整性**：
  - 无头 1080p60 硬编 H.264 客体 CPU 较 `libx264 ultrafast` / `veryfast` 分别降 **4.7× / 13.0×**（宿客总 CPU 降 **1.7× / 4.8×**，且墙钟快 **1.9×** 于 `veryfast`）；硬编 HEVC 客体 CPU 较 `libx265 ultrafast` 降 **30.0×**（宿客总 CPU 降 **11.0×**，墙钟快 **3.6×**）。全部 H.264 / HEVC IDR 帧（第 `0/60/120/180/240` 帧）均前置 `SPS+PPS` / `VPS+SPS+PPS`（`5/5`）。
  - VA-API 0 跳转码 H.264→H.264 客体 CPU 较 `libx264 ultrafast` / `veryfast` 软转码分别降 **3.9× / 9.9×**（宿客总 CPU 降 **1.6× / 4.1×**，墙钟快 **1.3×** 于 `veryfast`）；客体 `/proc/<ffmpeg>/maps` 零 `/dev/video*` / `memfd` 映射（仅持 `renderD128`/`video32`/`video33` FD），`QC2ImageConverter` 精确以 `1920×1080` 运行且同机 1080p60 并发解编零 `QC2V4l2Codec -ENOMEM`。
  - `vainfo` 报告 `ASL Hardware Video Codec (V4L2 M2M)`（`VA-API 1.22`），完整覆盖 `H264`（Constrained Baseline/Main/High）与 `HEVC Main` 的 `VLD`/`EncSlice`/`EncSliceLP` 及 `VP9 Profile 0` `VLD`（不虚报设备缺失的 VP8/AV1/10-bit）。
  - *注：VA-API 0 跳 H.264→HEVC 因 libva `VAEncSequenceParameterBufferHEVC` 不携带一致性窗口裁切字段且 FFmpeg 向 `vaCreateContext` 传入 CTU 对齐 `1920×1088`，输出流保持 `1920×1088`（故未与 `1920×1080` 源直接比对未裁切 RGB PSNR）；静态 `smptebars` SD `640×360` BT.601 经 `/dev/video33` 直接硬编取得 `42.60 dB` 原始 YUV PSNR（`Y 47.28 / U 38.63 / V 39.28`）。*

#### 8.3 Wayland 桌面零拷贝录屏（Phosh KMS，当前绝对成本）

条件：同第 8.2 节，Phosh KMS 桌面（`rosetta-release.apk`，`dev.asl.graphics=true`，`/dev/shm` 512 MiB，Tier 1 `AslLayer-0` `DEVICE` 直扫、`AslFallback=0`）；使用 `zwlr_export_dmabuf_manager_v1` 导出合成器 `XR24` dma-buf 直连 VA-API PRIME2 与 V4L2 `DMABUF`（`wl_zc_rec`，各 6–7 s；同机无原生 Linux 对照，标为当前绝对成本）。

| 录屏场景 | 帧数 / 丢帧 | 帧率 / 码率 | 客体 CPU | 宿主 CPU（Sentry / QTI C2 / Gfx / Codec） | `CodecService` `EGL mtrack`（峰→后） | 零拷贝与视觉审计 |
|---|---:|---|---:|---|---|---|
| 竖屏 VA-API H.264（`504×1080`） | 162/162（0 丢） | **26.74 FPS** / 0.20 Mbps | 21% | 54.7% / 13.5% / 17.3% / 13.8% | `8,732 → 0 KiB`（**`+0`**） | 0 `memfd` 映射，`asl-ahb-*-1` + `asl-enc-gl-1` 活跃，`diff_1_3=75.83` |
| 竖屏 VA-API HEVC（`504×1080`） | 186/186（0 丢） | **30.66 FPS** / 1.11 Mbps | 22% | 37.7% / 17.0% / 12.3% / 14.3% | `8,732 → 0 KiB`（**`+0`**） | 0 `memfd` 映射，`smpte170m/tv` VUI，`GraphicsService` `EGL mtrack` `+0 KiB` |
| 竖屏 V4L2 `DMABUF` H.264（`504×1080`） | 566/566（0 丢） | **92.32 FPS** / 0.93 Mbps | 47% | 70.1% / 44.1% / 28.7% / 38.6% | `13,124 → 0 KiB`（**`+0`**） | 仅持 `/dev/video33` + `anon_inode:dmabuf`，`GraphicsService` `EGL mtrack` `+0 KiB` |
| 横屏 VA-API H.264（`1920×864`） | 139/139（0 丢） | **22.88 FPS** / 0.88 Mbps | 20% | 31.5% / 17.7% / 9.6% / 12.1% | `13,169 → 0 KiB`（**`+0`**） | 对比 `screencap`：**`MAE_RGB=8.02`** vs `MAE_RB_swapped=49.34`（无 R↔B 反色/色偏） |
| 录中横竖屏切换 V4L2 H.264（`1920×864`） | 496/496（0 丢） | **68.37 FPS** / 2.11 Mbps | 33% | 65.9% / 46.2% / 27.7% / 33.2% | `26,185 → 0 KiB`（**`+0`**） | `user_rotation 1→0`：`cancels=0`、`geom_changes=1`、`diff_2_3=12.22`，零崩溃 |

- 全 5 项录屏退出后 `CodecService` `EGL mtrack` 归 `0 KiB`、`GraphicsService` `EGL mtrack` 维持稳态基线（竖屏 `9,836 → 9,836 KiB`、横屏 `10,024 → 9,836 KiB`，零泄漏）；运行期客体 `/proc/<pid>/maps` 零 `memfd:asl-video-enc-in` / dma-buf 映射，实证 `GraphicsService → AhbBroker → CodecService` 跨进程零拷贝闭环。

#### 8.4 无头隔离、配额、空闲自愈与缺装 `split_codec` 静默回退

条件：同第 8.2 节（无头与 Split APK 验证均在 `rosetta-release.apk` / 对应分包组合上完成）。

| 验证维度 | 实测结果 | 关键证据 |
|---|---|---|
| 无头隔离（`graphics=false, codec=true`） | **PASS** | 仅启动 `CodecService`（零 `GraphicsService`）；`/dev/dri*` 与 `LIBVA_*` 缺席；`/dev/video32`（`H264`/`HEVC`/`VP90`）与 `/dev/video33`（`NV12`/`NM12`/`AR24`/`XR24`/`BA24`/`BX24`/`AB24`/`XB24`，`min_number_of_capture_buffers=16`）完整就绪 |
| 单连接 4 实例配额保护 | **PASS** | 并发第 1–4 路 `STREAMON` 成功，第 5 路立即返回 `EMFILE (24)`；关闭第 1 路后重试第 5 路立即成功 |
| 60 s 空闲回收与自动拉起自愈 | **PASS** | 空闲满 60 s `CodecService` 自动退出（`Idle singleton codec timed out after 1m`），随后容器直接访问 `/dev/video33` 透明唤醒新进程并完成 30/30 帧编码 |
| 显式关闭（`graphics=true, codec=false`） | **PASS** | `/dev/dri/{card0,renderD128}` 与 Vulkan 正常；`/dev/video*`、`/mnt/asl/opt/codec`、`LIBVA_*` 缺席，零 `CodecService` 进程 |
| 缺装 `split_codec` 分包（仅装 `base`+`graphics`+`devtools`+`audio`） | **PASS** | `dev.asl.graphics=true`（`AUTO`）以 `rc=0` 正常启动，`/dev/dri/*` + Vulkan 可用，Sentry 仅记软告警 `boot: 探测硬编解码器 ... 失败: I/O error`，零崩溃；显式 `dev.asl.codec=true` 以 `rc=125` 精确报错 `Optional feature 'codec' is not installed (requested by dev.asl.codec)` |

---

## 成本归因

- **重度 GPU 与 3A 管线逼近原生（94%–100.6%）**：硬件 ETC2/ASTC 纹理直通、2 MiB `virtio-gpu-asg` 批量编码、真内核 `sync_file` Out-Fence 与零拷贝 AHB 消除中间回读与线程自旋，使 GPU 受限负载几乎无虚拟化折损（`vkmark` 部分场景略超 100% 源于 `top-app` 获得更高 GPU 升频策略）。
- **高频微小 GLES Draw-Call 受限于 API 序列化（`gl_driver2_off` 47.1%）**：单帧大量微小状态切换仍需跨 ASG 环编解码并经宿主 GLES 分发，成为当前 CPU 驱动压测项的主要剩余开销。
- **Turnip + Zink 呈现重度接近原厂、轻载受翻译与开源驱动主导**：重度 3A `GFXBench 5.0` Aztec Ruins 1440p 下，开源 `builtin:turnip` Vulkan 达原厂高通驱动 **97.5%**，Zink ES 3.2 在 1080p 达直通 GLES **85.0%**；`glmark2` 与 `vkmark` 几何/纹理轻载场景为原厂 52%–63%，源于 GL→Vulkan 状态转换开销及 Turnip 对 Adreno 619 特定管线差异（`effect2d:edge` 反而超原厂 155%–161%）。因此桌面默认走混合模式（合成器原生直通 + 3D 应用按需 Zink）兼顾 Tier 1 直扫与完整 GL 4.6 / GLX 能力。
- **Box64 x86_64 3D 性能与 ARM64 持平（`vkmark`/`vkcube`/`glmark2` 89.5%–109.5%）**：Box64 wrapping 将 x86_64 进程的 GL / GLES / Vulkan / Wayland / X11 / XCB 调用直接桥接至 `/mnt/asl/opt/graphics/lib/{,zink/,xta64/}` 下的原生 ARM64 硬件库，GPU 管线与 `virtio-gpu-asg` 传输零额外转译，仅剩极低的宿客调用边界开销；纯 `linux/amd64` 镜像亦无需安装任何 ARM64 用户态图形依赖。
- **重负载桌面应用稳态、显存收敛与渲染器分流**：宿主模拟库以 `-Wl,-Bsymbolic-functions` 替代 `RTLD_DEEPBIND` 后，`libEGL_emulation`/`libGLESv2_emulation` 的堆分配回归进程全局分配器（`mozjemalloc` / `PartitionAlloc`），Chromium 与 VS Code 的硬件 ANGLE GLES GPU 进程可连续运行 180–240 s 零重启，全部 7 项单应用与 4 应用并发长稳退出后 `EGL mtrack` 均净增 `+0 KiB`、并发冷却后客体 FD 回归基线（`192 → 1,250 → 192`）。Firefox ESR 经 gVisor `sendmsg` 兼容过滤 `MSG_CMSG_CLOEXEC` 后默认原生 Wayland 直接可用；`system` 默认 MobileGlues 下因 `eglCreateContext` 返回 `0x300d` 退回 SW-WR，切至 `builtin:turnip` 混合模式 + `ASL_GL_BACKEND=zink` 即可激活完整硬件 WebRender（59.47 FPS，p50 16.70 ms，jank 1.3%）。
- **全帧 2D `wl_shm` 受限于 CPU 上传带宽**：1080×2400 全帧 10.4 MiB/帧经 CPU 分块上传至 ASG 环并由合成器重绘（41.6–46.8 FPS），局部 `256×256` 更新则达 83.8 FPS；3D 与视频经 `zwp_linux_dmabuf_v1` 零拷贝直扫绕开该路径。
- **硬件视频编码卸载与 Surface 色彩对齐**：`CodecService` 经独立 GL 线程与 Qualcomm Venus 硬编将 1080p60 H.264 / HEVC 编码客体 CPU 分别压低 **13.0× / 30.0×**（宿客总 CPU 降 **4.8× / 11.0×**），VA-API 0 跳转码将解码→编码全链路留在同进程 `LocalFrameStore` 且 `priority=1` 避免并发 1080p60 抢占 Venus 实时配额；Wayland 桌面录屏经 `zwlr_export_dmabuf_manager_v1` + `AhbBroker` 绕开 CPU 回读，V4L2 路径达 **92.32 FPS**、VA-API 路径客体 CPU 仅 **20%–22%**。Qualcomm `QC2C2DEngine` 在 `COLOR_FormatSurface`（`RGBA8888_UBWC → VENUS_NV12`）路径上固定按 BT.601 Limited 转换（与系统自带 `screenrecord` 一致），由 `EglBlitter` 按源矩阵准确解码并在输出侧同步如实声明 `smpte170m` VUI 与 `0x10c40000` dataspace，从而在全路径消除色偏（RGB PSNR 31.3–31.6 dB，桌面录屏 `MAE_RGB=8.02` vs 反色 `49.34`）。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
|---|---|
| 多硬件 Overlay 平面视频叠加 | 已验证主平面 `AslLayer-0` 直扫；多平面硬件视频叠加（`plane[1..2]`）在独占 KMS 下的帧率与功耗矩阵尚待补齐 |
| GNOME Shell 48 横屏热插拔与 IBus 汉字 | 竖屏主路径、触控网格与 GTK4 应用已实测；横屏热插拔与 IBus `asl-ime` 汉字提交尚待收口 |
| Mali-G76 `virtio-gpu-asg` 离屏对照 | Mali-G76 现行 `virtio-gpu-asg` 离屏吞吐对照尚待补测 |
| `CameraService` 真机采集闭环 | `/dev/video0..N` CPU `MMAP` 与 `HW_AHB` 零拷贝采集的真机吞吐、旋转/镜像与绿点熄灭延迟尚待补采 |
