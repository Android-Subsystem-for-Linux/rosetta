# 图形、桌面渲染与硬件视频解码实测

[文档目录](../README.md) · [图形架构](../subsystems/graphics/architecture.md) · [原生桌面](../subsystems/graphics/desktop.md) · [客体渲染栈](../subsystems/graphics/rendering.md) · [硬件编解码](../subsystems/media/codec.md) · [术语表](../guide/glossary.md)

**在 Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Android 14，1080×2400 @ 120 Hz，`rosetta-release.apk`，ARM64 8 核）上：三大未修改原生 Linux 桌面全部命中 Tier 1 HWC 直扫；桌面拖拽达 106.2 FPS、静置 10 秒全进程 CPU 0 ms、8× 连续压测 `EGL mtrack` 泄漏 +0 KiB；`GFXBench 5.0` Aztec Ruins 达原生 99.3% 几何均值，`vkmark` 800×600 达原生 99.0%；Qualcomm Venus 1080p60 硬件解码达 171 FPS（`PSNR=inf`），总 CPU 降 1.7–2.5×。**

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

### 5. 硬件视频解码（V4L2 M2M / VA-API，Qualcomm Venus）

条件：22101317C（API 34，Qualcomm Venus `c2.qti.{avc,hevc,vp9}.decoder`），提交 `867d03a8`（V4L2 M2M / VA-API 通路未变动），`rosetta-debug.apk`，ARM64 8 核，1080p60 码流（H.264 / HEVC / VP9）。

| 测试项 | 结果 | 实测指标 |
|---|---|---|
| V4L2 M2M & VA-API 1080p60 精度（8 路 × 60 帧） | **8 / 8 PASS** | 全部 **`PSNR=inf`**（与 FFmpeg 软解逐比特一致） |
| 300 帧 HEVC / H.264 High CPU 卸载（`ffmpeg -f null -`） | **~2.5× / ~1.7–2.2× 降低** | HEVC 软解 CPU 18.02 s vs VA-API **7.10 s**；H.264 软解 11.53 s vs VA-API **6.83 s** |
| V4L2 M2M 零拷贝纯解码吞吐（59 帧 1080p H.264） | **171 FPS** | 耗时 0.345 s |
| 130× 连续 open/decode/close 压测 | **PASS** | 100 轮耗时 16.22 s，FD 收敛无泄漏 |

---

## 成本归因

- **重度 GPU 与 3A 管线逼近原生（94%–100.6%）**：硬件 ETC2/ASTC 纹理直通、2 MiB `virtio-gpu-asg` 批量编码、真内核 `sync_file` Out-Fence 与零拷贝 AHB 消除中间回读与线程自旋，使 GPU 受限负载几乎无虚拟化折损（`vkmark` 部分场景略超 100% 源于 `top-app` 获得更高 GPU 升频策略）。
- **高频微小 GLES Draw-Call 受限于 API 序列化（`gl_driver2_off` 47.1%）**：单帧大量微小状态切换仍需跨 ASG 环编解码并经宿主 GLES 分发，成为当前 CPU 驱动压测项的主要剩余开销。
- **全帧 2D `wl_shm` 受限于 CPU 上传带宽**：1080×2400 全帧 10.4 MiB/帧经 CPU 分块上传至 ASG 环并由合成器重绘（41.6–46.8 FPS），局部 `256×256` 更新则达 83.8 FPS；3D 与视频经 `zwp_linux_dmabuf_v1` 零拷贝直扫绕开该路径。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
|---|---|
| 多硬件 Overlay 平面视频叠加 | 已验证主平面 `AslLayer-0` 直扫；多平面硬件视频叠加（`plane[1..2]`）在独占 KMS 下的帧率与功耗矩阵尚待补齐 |
| GNOME Shell 48 横屏热插拔与 IBus 汉字 | 竖屏主路径、触控网格与 GTK4 应用已实测；横屏热插拔与 IBus `asl-ime` 汉字提交尚待收口 |
| Mali-G76 `virtio-gpu-asg`、Mesa Zink 与 Box64 3D | Mali-G76 现行 `virtio-gpu-asg` 离屏对照、Turnip 驱动下 Zink GL 4.6 对照及 Box64 x64 3D 基线尚待补测 |
| 独立 `CodecService` 硬编与 `CameraService` | 硬件解码数据采自 `867d03a8` debug APK；`/dev/video33` 硬编/VA-API 录屏与 `/dev/video0..N` CPU/HW 零拷贝采集的真机吞吐与 PSNR 尚待补采 |
