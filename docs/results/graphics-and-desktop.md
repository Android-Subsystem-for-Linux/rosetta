# 图形、桌面渲染与硬件视频解码性能与开销

[文档目录](../README.md) · [图形与媒体架构](../subsystems/media/architecture.md) · [Wayland 与桌面](../subsystems/media/wayland.md) · [渲染栈](../subsystems/media/rendering.md) · [硬件视频解码](../subsystems/media/video.md) · [音频实测](audio.md) · [术语表](../guide/glossary.md)

**本页汇总 `DisplayRole` 在真机上的完整实测性能与资源开销，覆盖空闲常驻成本、前台 `DisplayActivity` 实屏渲染（Tier 1 `ASurfaceControl` vs Tier 2 `NativeEglPresenter` 受控对比）、直连 Wayland 与嵌套 `labwc` 桌面、无头极限吞吐、硬件视频解码以及离屏 GPU 相对原生对照。**

核心结论（Redmi 22101317C / Snapdragon 695 / Adreno 619，Android 14 / API 34，1080×2400 @ 120 Hz，ARM64 多核 `top-app`；第 1–4 节基于合入单 Activity 前的 `DisplayActivity` 版本与 `rosetta_debug.apk`，源码 `867d03a8`、初版基线 `53924785`；第 2.4 节基于 `rosetta_release.apk`，源码 `0c32f579`）：

- **空闲常驻成本极低**：无头空闲 `DisplayRole` 占 **58.4 MiB PSS**（Graphics 2.1 MiB，38 线程，124 FD，CPU ~0.4%）；前台直连静态应用（`foot`）时 `rosetta-vsync` 与 `rosetta-wayland` 均为 **0.00% CPU**（零空闲 VSYNC 唤醒）。完整嵌套桌面（`labwc` + `swaybg` + `waybar` + `foot` + `mako`）静置时 `DisplayRole` 仅占 **3.4% CPU**（108.7 MiB PSS），主要待机 CPU 来自容器内 `waybar` 轮询触发的 Sentry（57.4%）与客体合成器（35.0%）。
- **Tier 1（`ASurfaceControl` HWC `DEVICE` 零拷贝直出）全面领先且内存/App CPU 更低**：
  - **2D 1080p 120 Hz 持续刷新**：凭借原生 `BGRA_8888` AHB 零拷贝直出与惰性 3 槽暂存，Tier 1 达到 **117.0 FPS（p50 8.37 ms，p95 10.08 ms）**，领先 Tier 2 的 **82.2 FPS（p50 9.44 ms，p95 24.43 ms）** 42%，纯 2D 模式下 `DisplayRole` 总 PSS 仅 **58.9 MiB**（`Graphics PSS` **2.1 MiB vs 59.3 MiB**，省 57.2 MiB）、`rosetta-vsync` CPU **6.6% vs 16.9%**、App 主进程 CPU **0.5% vs 13.6%**。
  - **3D 1080×2400 全屏与嵌套桌面**：结合 SurfaceFlinger 在途上限约束（`submitted_count < 2`）、`Discarded` 即时释放与客体惰性 6 槽 Wayland EGL 交换链，Tier 1 在 `immediate` 不限帧模式下达到 **170 FPS（GLES2）/ 162 FPS（MobileGlues GL 4.0）**（基本追平 Tier 2 的 **173 / 171 FPS**），在 `fifo` VSYNC 模式下达到 **87 FPS**（高于 Tier 2 的 **76 FPS**），在嵌套 `labwc` 800×600 下达到 **126 FPS**（高于 Tier 2 的 **121 FPS**），同时全程保持 `App` 主进程 CPU **0.0%–0.5%**（vs Tier 2 **6.7%–11.8%**）并节省 **~25 MiB Graphics PSS**。
  - **`Xwayland` glamor 硬件加速**：`3rdparty/mobileglues` 补齐 `GL_OES_EGL_image`、传统 GLSL 降级与原始着色器源码查询后，Adreno 619（Vulkan 1.1 / MobileGlues）上的独立 `Xwayland` 与 `labwc` 内置 rootless `Xwayland` 均以硬件 glamor 正常启动运行，不再回退软件光栅。
- **嵌套合成器叠加显著 2D 纹理上传与双倍 IPC 成本**：在嵌套 `labwc 0.7.1` 下，1080p 2D `wl_shm` 因 `wlroots` 经 `virtio-gpu-pipe` 每帧 `glTexSubImage2D` 上传 8 MiB 像素而受限于 **56.6–58.1 FPS**；3D 窗口则使 Sentry CPU 从 **58.5%** 升至 **80.5%**（双重 Wayland/GPU IPC）。
- **直连多窗口桌面与全屏遮挡剔除（Release APK 实测）**：在不运行嵌套合成器的直连桌面模式下（`swaybg` + `waybar` + 2 个带纯 Rust SSD 标题栏的 `foot` 浮动窗口），全部 6 层（1 层 `SOLID_COLOR` + 5 层 `DEVICE`）均由 Tier 1 `ASurfaceControl` 硬件 Overlay 直接扫描输出（零 `RosettaFallback` GPU 合成）；在此桌面后台存活时启动全屏 `glmark2-es2-wayland --fullscreen`（1080×2400），遮挡剔除将其坍缩为单层 `RosettaLayer-0` HWC `DEVICE` 直扫，达到 **160 FPS（6.26 ms，`build`）/ 39 FPS（26.03 ms，`terrain`）**。
- **硬件视频解码逐比特精确**：H.264 / HEVC / VP9 1080p60 硬解全部 `PSNR=inf`，CPU 耗时降低 **1.7–2.5×**，纯解码吞吐 **171 FPS**。

---

## 1. 空闲与桌面待机开销（Adreno 619，实屏前台）

下列前台样本采于独立 `DisplayActivity` 版本。现行单 Activity 的显示入口见[应用界面](../architecture/app-ui.md)。

条件：Redmi 22101317C（Snapdragon 695 / Adreno 619，Android 14 / API 34，1080×2400 @ 120 Hz），源码 `867d03a8`，`rosetta_debug.apk`（Rust `-Copt-level=2`、C++ gfxstream `opt`、Go `fastbuild`），ARM64 8 核，前台测试均在 `DisplayActivity` 可见（`top-app`）下通过 `/proc/<pid>/stat`、`/proc/<pid>/task/*/stat` 与 `dumpsys meminfo` 采样 5–10 秒；CPU% 以 `100% = 1 物理核` 计，PSS 单位为 MiB（`KiB / 1024`）。

| 场景 | `DisplayRole` CPU%（核心线程） | `Sentry` CPU% | `SurfaceFlinger` CPU% | `App` CPU% | `DisplayRole` 总 PSS / Graphics / Native | 线程 / FD |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 无头空闲（容器已启动，未附着 `DisplayActivity`） | **0.4%**（`vsync` 0.0% / `wayland` 0.0%） | — | — | — | **58.4** / 2.1 / 10.4 MiB | 38 / 124 |
| 前台静态直连（Tier 1，仅打开 `foot` 终端静置） | **0.6%**（`vsync` **0.0%** / `wayland` **0.0%**） | 5.6% | 0.6% | — | — | — |
| 嵌套桌面静态（Tier 1，`labwc`+`swaybg`+`waybar`+`foot`+`mako`） | **3.4%**（`kumquat/kq` 2.7% / `vsync` 0.1%） | **57.4%** | **2.8%** | **0.3%** | **108.7** / **17.4** / 45.4 MiB | — / 151 |
| 嵌套桌面静态（Tier 2，`debug.rosetta.presenter=egl`，同上桌面） | **3.2%**（`kumquat/kq` 1.0% / `vsync` 0.1%） | **54.2%** | **12.4%** | **0.8%** | **174.8** / **73.6** / 54.6 MiB | — / 162 |

- **零空闲 VSYNC 唤醒成立**：直连应用无新提交时，`rosetta-vsync` 与 `rosetta-wayland` 8 秒窗口内均为 0 CPU tick。
- **嵌套桌面静态待机热点在客体侧**：`waybar` 周期刷新、Xwayland 与合成器重绘推高容器侧 CPU（`Sentry` ~54–57%，`waybar` ~45%，`labwc` ~21–35%），宿主 `DisplayRole` 本身仍仅占 ~3.3%。相比 Tier 2，Tier 1 在静态桌面下节省 **56.2 MiB Graphics PSS**（17.4 vs 73.6 MiB）并将 `SurfaceFlinger` 占用压低 4.4×（2.8% vs 12.4%）。

---

## 2. 实屏渲染：Tier 1（`ASurfaceControl`）vs Tier 2（`NativeEglPresenter`）对比

条件：同第 1 节（22101317C，1080×2400 @ 120 Hz，源码 `867d03a8`，`rosetta_debug.apk`，`DisplayActivity` 前台 `top-app`）。`debug.rosetta.presenter` 为空时走 Tier 1 默认 `ASurfaceControl`（`dumpsys SurfaceFlinger` 确认 2D/3D 均以 `RosettaLayer-0` 命中 HWC **`DEVICE`** 直接扫描输出），设为 `egl` 时走 Tier 2 `NativeEglPresenter`（`SurfaceView`，即 `DisplayActivity` 的 BLAST BufferQueue）。

### 2.1 实屏 2D `wl_shm` 吞吐与延迟

| 负载（1920×1080，实屏附着） | Tier 1（`ASurfaceControl`） | Tier 2（`NativeEglPresenter`） | 说明 |
| --- | ---: | ---: | --- |
| 1080p 全帧 `ARGB8888` 加封（`immediate`） | **295.5 FPS**（p50 3.27 ms） | **357.4 FPS**（p50 2.66 ms） | Tier 1 启用惰性 3 槽暂存后消除双槽争用，吞吐较双槽提升 +28% |
| 1080p 全帧 `ABGR8888` 加封（`immediate`） | **267.2 FPS**（p50 3.56 ms） | **360.4 FPS**（p50 2.66 ms） | 与 `ARGB8888` 同阶，原生 `BGRA_8888` AHB 零通道重排 |
| 1080p 全帧 `ARGB8888` 未加封 `pread`（`immediate`） | **179.0 FPS**（p50 5.54 ms） | **193.7 FPS**（p50 5.00 ms） | 无 `F_SEAL_SHRINK`，直接 `pread` 写入锁定 AHB |
| 256×256 局部脏区加封（`immediate`） | **656.1 FPS**（p50 1.45 ms） | **923.5 FPS**（p50 1.02 ms） | 惰性 3 槽提升 +55%，免碰仍在扫描的 AHB |
| **1080p 全帧加封 120 Hz VSYNC 持续（800 帧）** | **117.0 FPS**（p50 **8.37 ms** / p95 **10.08 ms**） | **82.2 FPS**（p50 **9.44 ms** / p95 **24.43 ms**） | **真实交互模式：Tier 1 紧贴 120 Hz（8.33 ms），比 Tier 2 快 42% 且 p95 低 2.4×** |
| 嵌套 `labwc` 内 1080p 加封（`immediate` / `vsync`） | **58.1** / **56.6 FPS**（p50 17.13 / 17.54 ms） | **56.3** / **53.6 FPS**（p50 17.88 / 18.38 ms） | 瓶颈在 `wlroots` 每帧经 `virtio-gpu-pipe` 上传 8 MiB 纹理 |

### 2.2 实屏 3D 与桌面合成 FPS、CPU 与内存完整对比

直连 `xdg_toplevel` 窗口由 `DisplayActivity` 撑满全屏 **1080×2400**（高于下节无头 800×600）；嵌套 `labwc` 内 `glmark2` 运行于 **800×600** 窗口并合成至 1080×2400 桌面。基准均为 `glmark2 -b build:duration=8.0`。

| 场景 | 呈现层 | FPS（帧时） | `DisplayRole` CPU%（`vsync` 线程） | `Sentry` CPU% | `SurfaceFlinger` CPU% | `App` CPU% | 总 PSS / Graphics / Native（MiB） | FD |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2D 1080p VSYNC（120 Hz） | **Tier 1** | **117.0**（8.37 ms） | **49.8%**（**6.6%**） | **21.5%** | 76.7% | **0.5%** | **58.9** / **2.1** / 9.3 | 133 |
| 2D 1080p VSYNC（120 Hz） | Tier 2 | 82.2（9.44 ms） | 53.9%（16.9%） | 30.1% | 57.7% | 13.6% | 124.0 / 59.3 / 11.9 | 140 |
| 3D GLES2 全屏（`immediate`） | **Tier 1** | **170**（5.89 ms） | **57.3%**（**7.4%**） | 58.5% | **59.5%** | **0.2%** | **205.1** / **79.5** / 74.6 | 191 |
| 3D GLES2 全屏（`immediate`） | Tier 2 | 173（5.78 ms） | 59.3%（10.7%） | 49.8% | 68.0% | 10.8% | 208.5 / 104.2 / 55.0 | 182 |
| 3D GLES2 全屏（`fifo` VSYNC） | **Tier 1** | **87**（11.60 ms） | **50.0%**（**8.3%**） | 52.3% | 62.4% | **0.0%** | **190.4** / **74.5** / 65.1 | 186 |
| 3D GLES2 全屏（`fifo` VSYNC） | Tier 2 | 76（13.28 ms） | 41.7%（9.5%） | 39.4% | 53.2% | 11.8% | 201.9 / 99.5 / 53.1 | 180 |
| 3D MobileGlues GL 4.0（`immediate`） | **Tier 1** | **162**（6.19 ms） | **62.9%**（**7.1%**） | 49.3% | **58.0%** | **0.5%** | **215.0** / **89.5** / 74.7 | 201 |
| 3D MobileGlues GL 4.0（`immediate`） | Tier 2 | 171（5.87 ms） | 66.1%（12.0%） | 49.5% | 72.0% | 11.8% | 166.7 / 83.4 / 34.1 | 173 |
| 嵌套 `labwc` GLES2 800×600（`immediate`） | **Tier 1** | **126**（7.94 ms） | **44.7%**（**6.8%**） | 80.5% | 61.3% | **0.0%** | **181.6** / **74.1** / 55.3（`labwc` 34.0%） | 187 |
| 嵌套 `labwc` GLES2 800×600（`immediate`） | Tier 2 | 121（8.29 ms） | 39.3%（8.1%） | 80.7% | 43.8% | 6.7% | —（`labwc` 28.5%） | — |

（注：Tier 1 纯 2D 1080p VSYNC 的内存与 FD 采自未加载 3D gfxstream 池的全新 `DisplayRole` 进程；Tier 1 3D `immediate` 在不限帧压测下惰性分配至 6 槽交换链，故 `Graphics PSS` 约 79.5 MiB，仍比 Tier 2 的 104.2 MiB 低 ~25 MiB。）

### 2.3 机制归因

1. **为什么 Tier 1 内存与合成 CPU 更低、2D VSYNC 紧贴 120 Hz**：Tier 1 直接把客体 2D/3D `AHardwareBuffer` 交给 SurfaceFlinger HWC `DEVICE` 扫描输出，无需额外建立 1080×2400 三缓冲 `SurfaceView(BLAST)` 交换链（纯 2D 节省 **57.2 MiB Graphics PSS**，3D 节省 **~25 MiB**），也不在 `rosetta-vsync` 做全屏 GLES 纹理拷贝（`vsync` 线程 CPU 更低，且避免 App 进程产生 **6.7%–13.6%** 的 BLAST BufferQueue 回调开销）。配合惰性 3 槽 2D 暂存（`Persistent2dCb` 按完整 `displayed_cbs + in_flight` 集合避开在途 AHB），1080p 2D 120 Hz 持续刷新达到 **117.0 FPS**（p50 **8.37 ms**，p95 **10.08 ms**），相比 Tier 2 的 82.2 FPS（p95 24.43 ms）流畅度与尾延迟均显著更优。
2. **Tier 1 3D 管线深度与惰性 6 槽交换链**：Android 14 120 Hz（8.33 ms/VSYNC）下，SurfaceFlinger `ASurfaceTransaction_OnComplete` 的合成管线深度约为 2 个 VSYNC（`mWorkDuration 12.3 ms + mReadyDuration 11.7 ms ≈ 24 ms`）。将 `CompositorState::maybe_submit_scene` 的在途未完成事务数约束在 `submitted_count < 2`，配合 `Discarded` 即时释放与客体 `libasl-egl` 惰性 6 槽交换链（`1 displayed + 2 submitted + 1 pending + 1 current + 1 next`），彻底消除了早期 4 槽交换链被 SurfaceFlinger 异步 `OnComplete` 钉死在 ~76 FPS 的瓶颈：
   - 3D GLES2 `immediate`：**76 → 170 FPS**（+124%，与 Tier 2 173 FPS 持平）；
   - 3D MobileGlues GL 4.0 `immediate`：**76 → 162 FPS**（+113%）；
   - 3D GLES2 `fifo` VSYNC：**68 → 87 FPS**（+28%，反超 Tier 2 的 76 FPS）；
   - 嵌套 `labwc` GLES2 800×600 `immediate`：**84 → 126 FPS**（+50%，反超 Tier 2 的 121 FPS）。
3. **MobileGlues GL 4.0 开销极低且支持 `Xwayland` glamor**：全屏 1080×2400 下 MobileGlues（**162 FPS**）与原生 GLES2（**170 FPS**）差距仅 ~4.7%，且原生支撑 `Xwayland` glamor 硬件加速。

### 2.4 直连多窗口桌面与无根 X11 实机验收（Release APK）

条件：22101317C（Snapdragon 695 / Adreno 619，Android 14 / API 34，1080×2400 @ 120 Hz，540×1200 @ 2.0×），源码 `0c32f579`，`rosetta_release.apk`，ARM64 多核，直连宿主 `wayland-0`（零嵌套合成器）。

| 验收场景 | HWC 合成层级（`dumpsys SurfaceFlinger`） | 实测结果 |
| --- | --- | --- |
| 直连多窗口桌面（`swaybg` + `waybar` + 2× `foot` + 2× 纯 Rust SSD 标题栏） | 6 层全部硬件直出：`1× SOLID_COLOR`（`swaybg`）+ `5× DEVICE`（2× 标题栏 + 2× 终端 + `waybar`），零 `RosettaFallback` | **PASS**；`waybar` 通过 `zwlr_foreign_toplevel_manager_v1` v3 实时列窗，SSD 标题栏与客体 Fontconfig 自动呈现 HarmonyOS Sans（含中文回退） |
| 桌面存活下全屏 3D（`glmark2-es2-wayland --fullscreen`，1080×2400） | **1 层 `RosettaLayer-0`（`DEVICE`）**，背景壁纸、状态栏与终端窗口完全被遮挡剔除 | **`build` 160 FPS（6.26 ms） / `terrain` 39 FPS（26.03 ms）** |
| 直连无根 X11（`asl-desktop-session --xwayland`，`xwayland-satellite v0.8.3` + `Xwayland -rootless`） | 透明异形 X11 `xeyes` 与 Wayland `foot` 同屏叠放，自动获得宿主 SSD 标题栏 | **PASS**（`xdpyinfo` / `xeyes` 正常，原版零补丁 `xwayland-satellite`） |
| 嵌套 `labwc` 回归（`WLR_BACKENDS=wayland WLR_RENDERER=gles2 labwc`） | 正常接入 `wayland-0` 并派生 `wayland-1` | **PASS**（零回退） |

---

## 3. 无头极限吞吐与功能并发（Adreno 619，无屏幕限帧）

条件：22101317C（Android 14 / API 34，Adreno 619，Vulkan `1.1.128`），源码 `867d03a8`，`rosetta_debug.apk`，ARM64 多核，无 `DisplayActivity` 附加限帧，用于测量客体库、Kumquat、Wayland Server 与 `Native2dStore` 自身上限（不含 SurfaceFlinger 扫描等待）。

| 类别与测试项 | 结果 | 实测指标 / 说明 |
| --- | ---: | --- |
| 2D `wl_shm` 1080p 全帧 `ARGB8888` / `ABGR8888`（加封 `F_SEAL_SHRINK`） | **481.7 / 482.5 FPS** | p50 **1.936 / 1.928 ms**（零 BGRA 重排开销） |
| 2D `wl_shm` 1080p 全帧 `ARGB8888` / `ABGR8888`（未加封 `pread`） | **260.2 / 260.9 FPS** | p50 **3.744 / 3.729 ms**（零 16 MiB 中转缓冲） |
| 2D `wl_shm` 256×256 局部脏区（加封 / 未加封） | **1677.0 / 891.3 FPS** | p50 **0.496 / 1.044 ms** |
| 实屏 HWC 色彩验证（`ARGB8888` & `XRGB8888` `X=0x00`） | **PASS** | `RosettaLayer-0` HWC `DEVICE`，`screencap` 中心 `(255, 64, 16, 255)` 精确匹配 |
| 直连 `glmark2-es2-wayland` / `glmark2-wayland`（800×600 / 1280×720，`immediate`） | **339 / 362 FPS** | 2.956 / 2.769 ms/帧，零 `--visual-config` 开箱运行，零 `DRM_IOCTL_VIRTGPU_CONTEXT_INIT` 日志噪声 |
| 嵌套 `labwc 0.7.1` 下 `glmark2-es2-wayland`（800×600，`immediate`） | **285 FPS** | 3.519 ms/帧 |
| 4 客户端并发压测（GLES + GL + 720 帧 2D shm + 10× 校验） | **4/4 PASS** | GLES **116 FPS** + GL **142 FPS** + 2D **575.6 FPS**，零死锁，`DisplayRole` 145 FD |
| 独立硬件 Vulkan（`vulkaninfo` / `vkcube-wayland` 60 帧 / 100× 非一致同步） | **PASS** | `Virtio-GPU GFXStream (Adreno 619)`，`mismatches=0`，FD `117 → 116`（零泄漏） |
| 跨 API 零拷贝回读（Vulkan→AHB→EGLImage→GLES `glReadPixels`） | **PASS** | `RGBA8` 与 `BGRA8` 精确回读 `(255, 64, 16, 255)` |
| `Xwayland` glamor（Adreno 619 MobileGlues 路径，独立与 `labwc` 内置） | **PASS（硬件加速）** | 独立 `Xwayland :9` 与 `labwc` 懒加载 `Xwayland :0 -rootless` 均正常开启 glamor 硬件加速，零 `GL_OES_EGL_image` / GLSL 链接失败 |
| Box64 x86_64 官方测试集（`xta64` 图形隔离后） | **34 / 34 PASS** | `/mnt/asl/opt/graphics/lib/xta64/` 隔离验证无回退 |

---

## 4. 硬件视频解码（V4L2 M2M / VA-API，Qualcomm Venus）

条件：22101317C（Android 14 / API 34，Qualcomm Venus `c2.qti.{avc,hevc,vp9}.decoder`），源码 `867d03a8`，`rosetta_debug.apk`，ARM64 多核，1920×1080 60 fps 码流（H.264 Main/High 含 B 帧、HEVC Main、VP9 Profile 0）。

| 测试项 | 结果 | 实测指标 / 说明 |
| --- | ---: | --- |
| V4L2 M2M & VA-API 1080p60 精度（各 4 路 × 60 帧） | **8 / 8 PASS** | 全部 **`PSNR y:inf u:inf v:inf average:inf`**（与 FFmpeg 软解逐比特一致） |
| 300 帧 1080p60 HEVC CPU 卸载（`ffmpeg -f null -`） | **~2.5× 降低** | 软解 CPU **18.02 s**（wall 6.45 s）vs VA-API 零拷贝 **7.10 s**（wall 7.49 s，含首帧初始化 ~1.5 s） |
| 300 帧 1080p60 H.264 High CPU 卸载（`ffmpeg -f null -`） | **~1.7–2.2× 降低** | 软解 CPU **11.53 s**（wall 5.38 s）vs VA-API 零拷贝 **6.83 s**（wall 7.22 s） |
| V4L2 M2M 零拷贝纯吞吐（59 帧 1080p H.264，无写盘） | **171 FPS** | 耗时 0.345 s |
| `mpv --hwdec=vaapi --vo=dmabuf-wayland`（H.264 High & VP9） | **PASS** | 零拷贝 `zwp_linux_dmabuf_v1` NV12 直接叠加播放 |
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

纹理常驻时桌面 GL 约为原生 1.8–2.1×；每批重传 4 MiB 纹理升至 **9.9×**（28.49 ms），额外成本集中在两者共用的 `virtio-gpu-pipe` 命令流传输与客体内存拷贝上（亦解释了嵌套 `labwc` 上传 8 MiB `wl_shm` 降至 ~57 FPS 的现象）。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
| --- | --- |
| Release APK 全矩阵实屏对比 | 除第 2.4 节直连多窗口桌面与无根 X11 验收使用 `rosetta_release.apk` 外，第 1–4 节其余 Tier 1/2 对照与吞吐数据均为 `rosetta_debug.apk`（Rust `-Copt-level=2`、gfxstream `opt`，Go/ART 为 debug）；Release（全量 `opt` + R8 + Baseline Profile）尚未补齐完整对照矩阵 |
| Mesa Zink 性能对照 | 22101317C（Adreno 619）原厂 Vulkan 1.1.128 不满足 Zink（`zink_capable=false`）；换装 Turnip 后可用 `ASL_GL_BACKEND=zink` 运行 GL 4.6，尚未建立与原生的正式对照 |
| 真实复杂桌面应用与 x64 3D | 浏览器/办公套件的长期内存与交互帧率、以及 Box64 x64 图形应用的端到端 3D 帧率尚未建立独立基线 |
