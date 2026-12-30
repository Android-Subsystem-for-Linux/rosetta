# GPU 渲染、Vulkan、Zink 与 Box64 3D 实测

[文档目录](../README.md) · [图形架构](../subsystems/graphics/architecture.md) · [客体渲染栈](../subsystems/graphics/rendering.md) · [桌面与长稳实测](desktop.md) · [硬件编解码实测](codec.md) · [术语表](../guide/glossary.md)

**在 Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，Android 14，`rosetta-release.apk`）上，容器客体 GPU 在重度渲染负载下几乎追平原生：`GFXBench 5.0` Aztec Ruins 达到原生的 99.3%（几何均值），`vkmark` 800×600 达到 99.0%。** 启用内置开源驱动 `builtin:turnip`（Vulkan 1.3.359）后，Mesa 27.0 Zink 完整通过 OpenGL 4.6 Core/Compat、ES 3.2 与 `Xwayland` GLX DRI3；通过 Box64 跑 x86_64 3D 渲染达到同机 ARM64 客体的 89.5%–109.5%，且纯 `linux/amd64` 容器不依赖任何 ARM64 系统库。

---

## 1. `graphics` 9 项标准化图形回归门禁（Release APK）

**本节用 9 项标准化探针检验图形栈的渲染正确性、48 上下文并发、硬件压缩纹理和显存回收。** 全部 9 项通过，像素校验和与原生逐比特一致，8 轮连续启停后 `EGL mtrack` 零泄漏（`+0 KiB`）；这类微探针单帧负载极小，绝对 FPS 主要反映跨进程渲染管线的往返延迟，不代表真实重度 3D 比例。

条件：Redmi 22101317C（Adreno 619，API 34），`rosetta-release.apk`（提交 `2f5f459f`，ARM64 8 核），`//tests/device -- graphics --rounds 2`（原生与客体逐比特核对像素校验和）。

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

---

## 2. 开源 GPU 基准原生对照（`vkmark` / `GFXBench 4.0` / `GFXBench 5.0`）

**本节用 `vkmark` 和 `GFXBench 4.0` / `5.0` 把容器 GPU 与同机原生 Android 做了全场景对照。** 结论：所有 GPU 算力受限的场景都基本跑平原生（94.0%–100.6%）；唯一明显短板是 `GFXBench 4.0` 的 CPU 高频微 Draw-Call 压测 `gl_driver2_off`（47.1%），受限于跨 ASG 环的指令序列化开销。

条件：Redmi 22101317C（SM4375 / Adreno 619，API 34），`rosetta-release.apk`（`debuggable=false`，提交 `2f5f459f`，`cmd package compile -m speed -f`），运行 `//tests/device -- gpubench --mask c0`（原生绑双核 A78，容器保 `top-app`）。`vkmark` 使用自研三缓冲离屏 WSI 插件（每场景 5 s，全 13 场景）；`GFXBench` 4.0（每场景 60–62 s，硬件 ETC2）与 5.0 Aztec Ruins（每场景 64.3 s，硬件 ASTC）均零报错。

### 总分汇总

| 基准套件 | 原生 Android（Adreno 619） | 容器客体（GFXStream） | 客体 / 原生 | 说明 |
|---|---:|---:|---:|---|
| **`vkmark` 800×600**（Vulkan，全 13 场景） | **4,776** | **4,729** | **99.0%** | 单场景 91.4%–104.4% |
| **`vkmark` 1080×1920**（Vulkan，全 13 场景） | **1,587** | **1,491** | **94.0%** | 单场景 89.3%–100.2% |
| **`GFXBench 4.0` 1080p 离屏**（GLES 3.0/3.1，5 场景） | 见明细 | 见明细 | **85.5%**（几何均值） | 4 项 GPU 受限场景 **97.7%–100.6%**；CPU 压测 `gl_driver2_off` **47.1%** |
| **`GFXBench 5.0` Aztec Ruins**（ES 3.2 + Vulkan，4 场景） | 见明细 | 见明细 | **99.3%**（几何均值） | ES 3.2 **99.4%–100.0%**，Vulkan **98.8%–99.0%**；Vulkan 比 ES 3.2 快 **+4.0%–4.5%** |

### `vkmark` 全 13 场景明细（FPS）

| 场景 | 800×600 原生 | 800×600 容器 | 比例 | 1080×1920 原生 | 1080×1920 容器 | 比例 |
|---|---:|---:|---:|---:|---:|---:|
| `[vertex] device-local=true` / `false` | 5,600 / 5,892 | 5,832 / 5,954 | **104.1% / 101.1%** | 2,234 / 2,252 | 2,014 / 2,087 | **90.2% / 92.7%** |
| `[texture] anisotropy=0` / `16` | 6,003 / 5,889 | 5,591 / 5,382 | **93.1% / 91.4%** | 1,809 / 1,796 | 1,649 / 1,603 | **91.2% / 89.3%** |
| `[shading] gouraud` / `blinn-phong-inf` | 4,576 / 4,011 | 4,337 / 3,837 | **94.8% / 95.7%** | 1,791 / 1,526 | 1,651 / 1,448 | **92.2% / 94.9%** |
| `[shading] phong` / `cel` | 3,088 / 2,945 | 3,152 / 3,003 | **102.1% / 102.0%** | 901 / 829 | 871 / 804 | **96.7% / 97.0%** |
| `[effect2d] edge` / `blur` | 2,231 / 1,383 | 2,308 / 1,371 | **103.5% / 99.1%** | 532 / 328 | 533 / 326 | **100.2% / 99.4%** |
| `[desktop]` / `[cube]` / `[clear]` | 3,558 / 7,856 / 9,059 | 3,365 / 7,890 / 9,455 | **94.6% / 100.4% / 104.4%** | 1,606 / 2,415 / 2,617 | 1,557 / 2,331 / 2,509 | **96.9% / 96.5% / 95.9%** |

### `GFXBench 4.0` 与 `GFXBench 5.0` 离屏明细（FPS）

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

---

## 3. Vulkan 1.1+ / Mesa 27.0 Zink 与 `Xwayland` DRI3（Release APK）

**本节检验切换到内置开源 `builtin:turnip` 驱动后，Vulkan 1.3、Mesa 27.0 Zink（OpenGL 4.6 / ES 3.2）和 `Xwayland` GLX DRI3 的兼容性与性能表现。** 结论：Turnip 补齐了高通原厂 Vulkan 1.1 缺失的扩展，完整解锁 OpenGL 4.6 Core/Compat 与 X11 GLX DRI3；重度 1440p Vulkan 渲染达到原厂的 **97.5%**，但轻载场景（`vkmark` / `glmark2`）受 GL→Vulkan 转译与驱动管线差异影响，约为直通 GLES / MobileGlues 的 52%–63%。

条件：Redmi 22101317C（Snapdragon 4 Gen 1 / Adreno 619，API 34，1080×2400 @ 120 Hz），`rosetta-release.apk`（`debuggable=false`，`cmd package compile -m speed -f`，ARM64 8 核，基于提交 `734d47f9` 并合入 `libGLESv3_CM.so`、`HAVE_X11_DRM` 与非 PCI `can_present_on_device` 修复）。

### 3.1 驱动探测、`HOST_CAP_ZINK` 门禁与 OpenGL 4.6 校验

| 驱动配置（`dev.asl.graphics.vulkan-driver`） | 宿主探测与客体 `vulkaninfo` | `HOST_CAP_ZINK` 与门禁验证 |
|---|---|---|
| 默认 `system`（高通原厂） | `Adreno (TM) 619`，Vulkan `1.1.128`（63 扩展，`AndroidAhb` 零拷贝，一致性 `1.2.0.1`） | `zink_capable=false`（缺少 `logicOp`、`transform_feedback`、`robustness2(nullDescriptor)`、`timeline_semaphore`）；传入 `-e ASL_GL_BACKEND=zink` 或非法值都会硬失败（`exit 125`） |
| `builtin:turnip`（开源 Mesa Turnip） | `libvulkan_freedreno.so`（`faux123-1.3.1-32dfa03f0d`），`Turnip Adreno (TM) 619`，Vulkan **`1.3.359`**（158 扩展，`AndroidAhb` 零拷贝，一致性 `1.2.7.1`） | **`zink_capable=true`**，自动注入 `LD_LIBRARY_PATH=/mnt/asl/opt/graphics/lib/zink:/mnt/asl/opt/graphics/lib` 与 `MESA_LOADER_DRIVER_OVERRIDE=zink` |

- **OpenGL 4.6 Core / Compat 与 ES 3.2 识别**：开启 `builtin:turnip` 与 `ASL_GL_BACKEND=zink` 后，`eglinfo -B`（GBM、Surfaceless、Platform Device 三个平台）以及 `Xwayland` `:0` 上的 `glxinfo -B` 均报告 **`4.6 (Core Profile) Mesa 27.0.0-devel`**（GLSL `4.60`）、**`4.6 (Compatibility Profile) Mesa 27.0.0-devel`**（GLSL `4.60`）与 **`OpenGL ES 3.2 Mesa 27.0.0-devel`**（GLSL ES `3.20`），渲染器为 `zink Vulkan 1.3(Virtio-GPU GFXStream (Turnip Adreno (TM) 619) (MESA_TURNIP))`。
- **像素回读与跨后端逐比特核对**：独立无头 C 探针在 GL 4.6 Core（`#version 460 core` + `std430` SSBO + `glDrawArraysInstancedBaseInstance`）回读 `RGBA=[51,102,204,255]`，在 GL 4.6 Compat（固定管线 `glBegin(GL_QUADS)/glEnd`）回读 `RGBA=[204,102,51,255]`，均为 `glGetError=0x0`。`probe_gl gl150`（`FNV1A=0xece8e5c5`）和 `gfxbench desktop_gl_mobileglues`（校验和 `3163364679332930341`）在 `system` MobileGlues GL 4.0（**2,281.93 FPS**，p95 **0.50 ms**）与 `builtin:turnip` Zink GL 4.6（**113.92 FPS**，p95 **9.10 ms**，`EGL_PLATFORM=surfaceless`）之间逐比特一致。

### 3.2 Vulkan ASG 吞吐对照（原生 Qualcomm vs `system` vs `builtin:turnip`）

条件：同第 3 节，单轮测量；`vkmark 2025.01`（全 13 场景 × 5 s 离屏），`GFXBench 5.0` Aztec Ruins（硬件 ASTC，64.5–68.1 s 离屏）。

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

### 3.3 `glmark2-wayland` 与 `Xwayland` DRI3 / Vulkan WSI（当前绝对成本）

条件：同第 3 节，在 Phosh KMS 桌面（`1080×2306 @ 120 Hz`）内对比 `system` 与 `builtin:turnip` 混合模式（3D 进程设 `ASL_GL_BACKEND=zink`）。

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

- **`Xwayland` glamor + GLX DRI3**：检查 `/proc/<Xwayland>/maps` 确认硬件 `glamor` 绑定了 `libasl.graphics.{egl,gbm}.so`、`libGLESv2_emulation.so` 与 `libepoxy.so.0`（零 `llvmpipe`），`xdpyinfo` 确认 `DRI3`、`Present`、`GLX`、`MIT-SHM` 全部启用。随包 `libGL_zink.so` 输出 `direct rendering: Yes`、`Accelerated: yes`、`4.6 (Core/Compat) Mesa 27.0.0-devel`；`glxgears -info` 跑到 **59.24 FPS**（实屏 SF `AslLayer-0` 为 **57.70 FPS**，p50 16.71 ms，p95 25.03 ms，帧差分非黑且 RGB 正常）。
- **Vulkan WSI（XCB DRI3 vs Wayland）**：`vkcube --wsi xcb --c 200` 在 `builtin:turnip` 下实屏 SF 跑到 **67.92 FPS**（p50 16.69 ms，p95 16.77 ms，0% jank），在 `system` 下跑到 **71.16 FPS**（p50 16.68 ms，p95 16.77 ms，0% jank）；改走 `--wsi wayland --c 200` 分别达到 **79.81 / 80.07 FPS**（p50 8.80 / 8.93 ms，0% jank，命中 Tier 1 `AslLayer-0` 硬件直扫）。

---

## 4. Box64 x86_64 3D 渲染与隔离实测（Release APK）

**本节检验通过 Box64 跑 x86_64 3D 程序的性能损耗，以及纯 `amd64` 容器的库隔离、ABI 稳定性和显存表现。** 结论：Box64 直接把图形 API 桥接到原生 ARM64 图形库，x86_64 3D 渲染达到同机 ARM64 客体的 **89.5%–109.5%**，且在完全不含 ARM64 系统库的纯 `linux/amd64` 容器里也能逐比特一致通过；已知边界是 `builtin:turnip` 下全屏 Wayland Zink 会命中格式 `5` 的 `*AslFallback*`（仍保持 p50 16.7 ms、0% jank）。

条件：同第 3 节（合入 `bazel/patches/box64_x64_abi_and_xcb.patch`），在同一 Phosh KMS 桌面（`1080×2306 @ 120 Hz`）对比 `x86_64`（通过 `/mnt/asl/opt/xta64/boot` 和 `/mnt/asl/opt/graphics/lib/xta64/`）与同机 `ARM64` 客体；`vkmark --winsys headless --size 800x600` 统一测 13 场景 × 2 s 离屏，`glmark2` 测离屏 800×600 和全屏 1080×2306。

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

*注：`builtin:turnip` 下全屏 Wayland Zink 直接扫描输出会触发已知的格式 `5`（`HAL_PIXEL_FORMAT_BGRA_8888`）`AslFallback` 边界（p50 16.7 ms、0% jank）；`glxgears`、`vkcube`（Wayland / XCB）以及全部 `system` 实屏项都命中 Tier 1 `AslLayer-0`（`DEVICE`，`AslFallback=0`）。*

- **纯 `linux/amd64` 零 ARM64 依赖实证**：在不含任何 `/usr/lib/aarch64-linux-gnu/` 共享库的纯 `amd64` 容器下（`EGL_PLATFORM=surfaceless`），`system` 和 `builtin:turnip` + Zink 双驱动全部通过。`probe_gles2`（`FNV1A=0x02263dc5`）、`probe_gl` `gl150` / `core46` / `compat46`（`0xece8e5c5` / `0x8e5e1dc5` / `0x826f9dc5`）与 `probe_vulkan`（`RGBA=[51,102,153,255]`）全部与同机 ARM64 逐比特一致（`GL_ERR=0x0`）；无头 6 场景 `vkmark` 800×600 成绩为 `system` **274**、`builtin:turnip` **337**。
- **`/mnt/asl/opt/graphics/lib/xta64/` 库隔离审计**：检查全部 10 份运行期 `/proc/<pid>/maps` 和 `BOX64_LOG=1` 日志，证实所有 x86_64 3D 进程都通过 `/mnt/asl/opt/xta64/boot` 的 `DT_RPATH` 自动找到 `/mnt/asl/opt/graphics/lib/xta64/*` 与 `lib/{private,zink/private}/*`，没有混载容器自带库，也没有退回 `llvmpipe` 或 `lavapipe`。在 x86_64 内跑 `DISPLAY=:0 glxinfo -B` 正确报告 `direct rendering: Yes`、`4.6 (Core Profile) Mesa 27.0.0-devel` 与 `OpenGL ES 3.2`。
- **ABI 稳定性与 `EGL mtrack` 显存审计**：`extra_env=0..3` 奇偶环境变量对齐检查 **16/16 `rc=0`**，`vkcube --wsi xcb` 与 `vulkaninfo(DISPLAY=:0)` 在双驱动下均 `rc=0` 干净退出；同包 Box64 官方测试达到 **34/34 x64 逐字节通过**、**24/24 x86 `rc=0`**（23 项逐字节通过，`fork_32bits` 仅父子 stdout 行序不同）。显存方面，`system` 全套跑完后 `GraphicsService` `EGL mtrack` 为 `9,836 → 10,348 KiB`（**`+512 KiB`**）；`builtin:turnip` 为 `9,836 → 25,054 KiB`（**`+15,218 KiB`**，对应全屏 Zink 首次触发 `AslFallback` 时分配的单份 `OffscreenRing`，SurfaceFlinger 同步 `+14,706 KiB`）。

---

## 成本归因与覆盖缺口

- **重度 GPU 负载逼近原生（94%–100.6%）**：硬件 ETC2/ASTC 纹理直通、2 MiB `virtio-gpu-asg` 合批、真内核 `sync_file` Out-Fence 以及零拷贝 AHB 消除了回读和自旋等待；`vkmark` 部分场景略超 100%，是因为前台 `top-app` 拿到了更高的 GPU 升频档位。
- **高频微 Draw-Call 瓶颈（`gl_driver2_off` 47.1%）**：单帧内塞进大量极小的 GLES 状态切换时，耗时仍由跨 ASG 环序列化主导。
- **Turnip + Zink 与 Box64 3D**：在重度 1440p Vulkan 下，`builtin:turnip` 达到原厂驱动的 **97.5%**；轻载的 `glmark2` 和 `vkmark` 受 GL→Vulkan 转换及驱动管线差异影响，表现约为 52%–63%（但 `effect2d:edge` 反超至 155%–161%）。Box64 wrapping 直接把图形 API 桥接到原生 ARM64 图形库，GPU 和 ASG 管线没有任何额外指令转译。

| 未覆盖项 | 当前边界 |
|---|---|
| Mali-G76 `virtio-gpu-asg` 离屏对照 | Mali-G76 上现行 `virtio-gpu-asg` 离屏吞吐对照尚待补测 |
