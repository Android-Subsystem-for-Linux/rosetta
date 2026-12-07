# 图形、桌面渲染与硬件视频解码性能与开销

[文档目录](../README.md) · [图形与媒体架构](../subsystems/media/architecture.md) · [Wayland 与桌面](../subsystems/media/wayland.md) · [渲染栈](../subsystems/media/rendering.md) · [硬件视频解码](../subsystems/media/video.md) · [音频实测](audio.md) · [术语表](../guide/glossary.md)

**本页汇总 `DisplayRole` 在真机上的完整实测性能与资源开销，覆盖空闲常驻成本、前台 `DisplayActivity` 实屏渲染（Tier 1 `ASurfaceControl` vs Tier 2 `NativeEglPresenter` 受控 A/B）、直连 Wayland 与嵌套 `labwc` 桌面对比、无头极限吞吐、硬件视频解码以及离屏 GPU 相对原生对照。**

核心结论（Redmi 22101317C / Snapdragon 695 / Adreno 619，Android 14 / API 34，1080×2400 @ 120 Hz，debug APK `f329810a`，ARM64 多核 `top-app`）：

- **空闲常驻成本极低**：无头空闲 `DisplayRole` 占 **58.4 MiB PSS**（Graphics 2.1 MiB，38 线程，124 FD，CPU ~0.4%）；前台直连静态应用（`foot`）时 `rosetta-vsync` 与 `rosetta-wayland` 均为 **0.00% CPU**（零空闲 VSYNC 唤醒）。完整嵌套桌面（`labwc` + `swaybg` + `waybar` + `foot` + `mako`）静置时 `DisplayRole` 仅占 **3.4% CPU**（108.7 MiB PSS），主要待机 CPU 来自容器内 `waybar` 轮询触发的 Sentry（57.4%）与客体合成器（35.0%）。
- **Tier 1 默认主路径大幅节省内存与合成 CPU，但受制于异步 `OnComplete` 回收节拍**：
  - 1080p 2D 120 Hz 持续刷新下，Tier 1 凭借 `BGRA_8888` HWC `DEVICE` 零拷贝直出跑出 **103.0 FPS（p50 8.53 ms）**，优于 Tier 2 的 **82.2 FPS（p50 9.44 ms，p95 24.4 ms）**，同时 `Graphics PSS` 仅 **2.1 MiB vs 59.3 MiB**（省 57.2 MiB）、`rosetta-vsync` CPU 仅 **3.8% vs 16.9%**（低 4.4×）、App 主进程 CPU 仅 **0.9% vs 13.6%**。
  - 全屏 1080×2400 3D `immediate` 不限帧模式下，Tier 2 靠 `SurfaceView(BLAST)` 立即回收客体缓冲达到 **173 FPS（GLES2） / 171 FPS（MobileGlues GL 4.0）**；Tier 1 因 4 槽交换链需等待 SurfaceFlinger `ASurfaceTransaction_OnComplete` 才释放被替换的 3D `wl_buffer`，帧率止步于 **76 FPS**（但节省 **82 MiB Graphics PSS** 与 ~10% App CPU）。VSYNC 限帧（`fifo`）下两者接近（**68 FPS vs 76 FPS**）。
- **嵌套合成器叠加显著 2D 纹理上传与双倍 IPC 成本**：在嵌套 `labwc 0.7.1` 下，1080p 2D `wl_shm` 因 `wlroots` 经 `virtio-gpu-pipe` 每帧 `glTexSubImage2D` 上传 8 MiB 像素而跌至 **50.8–56.3 FPS**；3D 窗口则使 Sentry CPU 从 **43.7%** 升至 **86.9%**（双重 Wayland/GPU IPC）。
- **硬件视频解码逐比特精确**：H.264 / HEVC / VP9 1080p60 硬解全部 `PSNR=inf`，CPU 耗时降低 **1.7–2.5×**，纯解码吞吐 **171 FPS**。

---

## 1. 空闲与桌面待机开销（Adreno 619，实屏前台）

条件：Redmi 22101317C（Snapdragon 695 / Adreno 619，Android 14 / API 34，1080×2400 @ 120 Hz），源码 `f329810a`，`rosetta_debug.apk`（Rust `-Copt-level=2`、C++ gfxstream `opt`、Go `fastbuild`），ARM64 8 核，前台测试均在 `DisplayActivity` 可见（`top-app`）下通过 `/proc/<pid>/stat`、`/proc/<pid>/task/*/stat` 与 `dumpsys meminfo` 采样 5–10 秒；CPU% 以 `100% = 1 物理核` 计，PSS 单位为 MiB（`KiB / 1024`）。

| 场景 | `DisplayRole` CPU%（核心线程） | `Sentry` CPU% | `SurfaceFlinger` CPU% | `App` CPU% | `DisplayRole` 总 PSS / Graphics / Native | 线程 / FD |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 无头空闲（容器已启动，未附着 `DisplayActivity`） | **0.4%**（`vsync` 0.0% / `wayland` 0.0%） | — | — | — | **58.4** / 2.1 / 10.4 MiB | 38 / 124 |
| 前台静态直连（Tier 1，仅打开 `foot` 终端静置） | **0.6%**（`vsync` **0.0%** / `wayland` **0.0%**） | 5.6% | 0.6% | — | — | — |
| 嵌套桌面静态（Tier 1，`labwc`+`swaybg`+`waybar`+`foot`+`mako`） | **3.4%**（`kumquat/kq` 2.7% / `vsync` 0.1%） | **57.4%** | **2.8%** | **0.3%** | **108.7** / **17.4** / 45.4 MiB | — / 151 |
| 嵌套桌面静态（Tier 2，`debug.rosetta.presenter=egl`，同上桌面） | **3.2%**（`kumquat/kq` 1.0% / `vsync` 0.1%） | **54.2%** | **12.4%** | **0.8%** | **174.8** / **73.6** / 54.6 MiB | — / 162 |

- **零空闲 VSYNC 唤醒成立**：直连应用无新提交时，`rosetta-vsync` 与 `rosetta-wayland` 8 秒窗口内均为 0 CPU tick。
- **嵌套桌面静态待机热点在客体侧**：`waybar` 周期刷新、Xwayland 与合成器重绘推高容器侧 CPU（`Sentry` ~54–57%，`waybar` ~45%，`labwc` ~21–35%），宿主 `DisplayRole` 本身仍仅占 ~3.3%。相比 Tier 2，Tier 1 在静态桌面下节省 **56.2 MiB Graphics PSS**（17.4 vs 73.6 MiB）并将 `SurfaceFlinger` 占用压低 4.4×（2.8% vs 12.4%）。

---

## 2. 实屏渲染：Tier 1（`ASurfaceControl`）vs Tier 2（`NativeEglPresenter`）受控 A/B

条件：同第 1 节（22101317C，1080×2400 @ 120 Hz，`f329810a`，`rosetta_debug.apk`，`DisplayActivity` 前台 `top-app`）。仅切换 `debug.rosetta.presenter`（空 = Tier 1 默认 `ASurfaceControl`，`egl` = Tier 2 `NativeEglPresenter`），同一容器镜像与同一测试二进制串行运行。`dumpsys SurfaceFlinger` 确认 Tier 1 2D/3D 均以 `RosettaLayer-0` 命中 HWC **`DEVICE`** 直接扫描输出，Tier 2 走 `SurfaceView[DisplayActivity](BLAST)`。

### 2.1 实屏 2D `wl_shm` 吞吐与延迟

| 负载（1920×1080，实屏附着） | Tier 1（`ASurfaceControl`） | Tier 2（`NativeEglPresenter`） | 说明 |
| --- | ---: | ---: | --- |
| 1080p 全帧 `ARGB8888` 加封（`immediate`） | **231.7 FPS**（p50 4.23 ms） | **357.4 FPS**（p50 2.66 ms） | Tier 1 受双槽 AHB 与异步 `OnComplete` 乒乓影响，见下节归因 |
| 1080p 全帧 `ABGR8888` 加封（`immediate`） | **228.8 FPS**（p50 4.18 ms） | **360.4 FPS**（p50 2.66 ms） | 与 `ARGB8888` 持平，证实原生 `BGRA_8888` AHB 零通道重排 |
| 1080p 全帧 `ARGB8888` 未加封 `pread`（`immediate`） | **153.8 FPS**（p50 6.37 ms） | **193.7 FPS**（p50 5.00 ms） | 无 `F_SEAL_SHRINK`，直接 `pread` 写入锁定 AHB |
| 256×256 局部脏区加封（`immediate`） | **423.9 FPS**（p50 2.26 ms） | **923.5 FPS**（p50 1.02 ms） | Tier 2 帧间及时清空 `in_flight` 从而原地更新前槽 |
| **1080p 全帧加封 120 Hz VSYNC 持续（800 帧）** | **103.0 FPS**（p50 **8.53 ms** / p95 **17.27 ms**） | **82.2 FPS**（p50 **9.44 ms** / p95 **24.43 ms**） | **真实交互模式：Tier 1 快 25% 且尾延迟显著更稳** |
| 嵌套 `labwc` 内 1080p 加封（`immediate` / `vsync`） | **53.4** / **50.8 FPS**（p50 18.74 / 19.37 ms） | **56.3** / **53.6 FPS**（p50 17.88 / 18.38 ms） | 瓶颈在 `wlroots` 每帧经 `virtio-gpu-pipe` 上传 8 MiB 纹理 |

### 2.2 实屏 3D 与桌面合成 FPS、CPU 与内存完整对比

直连 `xdg_toplevel` 窗口由 `DisplayActivity` 撑满全屏 **1080×2400**（高于下节无头 800×600）；嵌套 `labwc` 内 `glmark2` 运行于 **800×600** 窗口并合成至 1080×2400 桌面。基准均为 `glmark2 -b build:duration=8.0`。

| 场景 | 呈现层 | FPS（帧时） | `DisplayRole` CPU%（`vsync` 线程） | `Sentry` CPU% | `SurfaceFlinger` CPU% | `App` CPU% | 总 PSS / Graphics / Native（MiB） | FD |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 2D 1080p VSYNC（120 Hz） | **Tier 1** | **103.0**（8.53 ms） | **48.7%**（**3.8%**） | 19.5% | 63.1% | **0.9%** | **68.4** / **2.1** / 11.0 | 130 |
| 2D 1080p VSYNC（120 Hz） | Tier 2 | 82.2（9.44 ms） | 53.9%（**16.9%**） | 30.1% | 57.7% | **13.6%** | 124.0 / **59.3** / 11.9 | 140 |
| 3D GLES2 全屏（`immediate`） | **Tier 1** | 76（13.31 ms） | **44.8%**（**4.7%**） | 43.7% | **47.7%** | **1.2%** | **94.1** / **22.2** / — | 139 |
| 3D GLES2 全屏（`immediate`） | Tier 2 | **173**（5.78 ms） | 59.3%（**10.7%**） | 49.8% | 68.0% | **10.8%** | 208.5 / **104.2** / 55.0 | 182 |
| 3D GLES2 全屏（`fifo` VSYNC） | **Tier 1** | 68（14.80 ms） | **39.1%**（**4.2%**） | 41.7% | **45.7%** | **0.7%** | **152.6** / **48.2** / 55.8 | 176 |
| 3D GLES2 全屏（`fifo` VSYNC） | Tier 2 | **76**（13.28 ms） | 41.7%（**9.5%**） | 39.4% | 53.2% | **11.8%** | 201.9 / **99.5** / 53.1 | 180 |
| 3D MobileGlues GL 4.0（`immediate`） | **Tier 1** | 76（13.25 ms） | **45.8%**（**4.7%**） | 41.8% | **45.4%** | **0.9%** | **105.9** / **32.6** / 24.9 | 162 |
| 3D MobileGlues GL 4.0（`immediate`） | Tier 2 | **171**（5.87 ms） | 66.1%（**12.0%**） | 49.5% | 72.0% | **11.8%** | 166.7 / **83.4** / 34.1 | 173 |
| 嵌套 `labwc` GLES2 800×600（`immediate`） | **Tier 1** | 84（11.96 ms） | **31.7%**（**3.3%**） | **86.9%** | **37.3%** | **0.1%** | —（`labwc` 33.0%） | — |
| 嵌套 `labwc` GLES2 800×600（`immediate`） | Tier 2 | **121**（8.29 ms） | 39.3%（**8.1%**） | **80.7%** | 43.8% | **6.7%** | —（`labwc` 28.5%） | — |

### 2.3 机制归因与已知瓶颈

1. **为什么 Tier 1 内存与合成 CPU 显著更低、2D VSYNC 更快**：Tier 1 直接把客体 2D/3D `AHardwareBuffer` 交给 SurfaceFlinger HWC `DEVICE` 扫描输出，无需额外建立 1080×2400 三缓冲 `SurfaceView(BLAST)` 交换链（节省 **51–82 MiB Graphics PSS**），也不在 `rosetta-vsync` 做全屏 GLES 纹理拷贝（`vsync` 线程 CPU 降低 **2.3×–4.4×**，且避免 App 进程产生 **10–13%** 的 BLAST BufferQueue 回调开销）。在 1080p 2D 120 Hz 持续刷新时，省去这次全屏 GPU blit 让帧时间稳在 8.33 ms 预算内（**103.0 FPS vs 82.2 FPS**）。
2. **为什么 Tier 1 3D `immediate` 止步 76 FPS（vs Tier 2 173 FPS）**：
   - `NativeEglPresenter`（Tier 2）以 `eglSwapInterval(0)` 将客体缓冲拷贝到自身 BLAST 交换链后即刻返回 `FrameResult::Presented` 并附 GPU 绘制完成 fence（~1–2 ms），客体 4 槽交换链得以不限帧高速循环。
   - `SurfaceControlPresenter`（Tier 1）返回 `PresentOutcome::AsyncDispatched`，被替换 3D 缓冲的 `wl_buffer.release` / `drm_syncobj` 释放点必须等到 SurfaceFlinger 实际锁存下一帧并触发 `ASurfaceTransaction_OnComplete`（约 1–2 个 VSYNC 周期，~12–16 ms）才下发；此外，在 `wayland/state.rs` 中，两次 VSYNC 之间被合并丢弃（`Discarded`）的中间帧所对应的旧 `cb_handle` 已经挂进后继帧的 `releases_on_present`，未能随中间帧丢弃立即释放，使 4 槽交换链迅速填满并在 `available_syncobj` 中阻塞等待 `OnComplete`。
3. **为什么 Tier 1 2D `immediate` 低于 Tier 2**：`wayland/shm_upload.rs` 为每个 2D 表面维护 2 槽 AHB（`Persistent2dCb`）。Tier 1 的异步 `OnComplete` 让 `in_flight` 长时间同时占用两槽，使 `immediate` 压测每帧都在两槽间乒乓（并触碰在途 AHB 锁）；Tier 2 每次 VSYNC 后立即清空 `in_flight`，高频提交可直接原地更新空闲前槽（256×256 达 **923.5 FPS vs 423.9 FPS**）。
4. **MobileGlues GL 4.0 开销极低**：在 1080×2400 全屏下，MobileGlues（Tier 1 **76 FPS** / Tier 2 **171 FPS**）与原生 GLES2（**76 FPS** / **173 FPS**）几乎持平（差距 < 1.5%）。

---

## 3. 无头极限吞吐与功能并发（Adreno 619，无屏幕限帧）

条件：22101317C（Android 14 / API 34，Adreno 619，Vulkan `1.1.128`），`rosetta_debug.apk`，ARM64 多核，无 `DisplayActivity` 附加限帧，用于测量客体库、Kumquat、Wayland Server 与 `Native2dStore` 自身上限（不含 SurfaceFlinger 扫描等待）。

| 类别与测试项 | 结果 | 实测指标 / 说明 |
| --- | ---: | --- |
| 2D `wl_shm` 1080p 全帧 `ARGB8888` / `ABGR8888`（加封 `F_SEAL_SHRINK`） | **481.7 / 482.5 FPS** | p50 **1.936 / 1.928 ms**（零 BGRA 重排开销） |
| 2D `wl_shm` 1080p 全帧 `ARGB8888` / `ABGR8888`（未加封 `pread`） | **260.2 / 260.9 FPS** | p50 **3.744 / 3.729 ms**（零 16 MiB 中转缓冲） |
| 2D `wl_shm` 256×256 局部脏区（加封 / 未加封） | **1677.0 / 891.3 FPS** | p50 **0.496 / 1.044 ms** |
| 实屏 HWC 色彩验证（`ARGB8888` & `XRGB8888` `X=0x00`） | **PASS** | `RosettaLayer-0` HWC `DEVICE`，`screencap` 中心 `(255, 64, 16, 255)` 精确匹配 |
| 直连 `glmark2-es2-wayland` / `glmark2-wayland`（800×600，`immediate`） | **339 / 348 FPS** | 2.956 / 2.881 ms/帧，零 `--visual-config` 开箱运行 |
| 嵌套 `labwc 0.7.1` 下 `glmark2-es2-wayland`（800×600，`immediate`） | **285 FPS** | 3.519 ms/帧 |
| 4 客户端并发压测（GLES + GL + 720 帧 2D shm + 10× 校验） | **4/4 PASS** | GLES **116 FPS** + GL **142 FPS** + 2D **575.6 FPS**，零死锁，`DisplayRole` 145 FD |
| 独立硬件 Vulkan（`vulkaninfo` / `vkcube-wayland` 60 帧 / 100× 非一致同步） | **PASS** | `Virtio-GPU GFXStream (Adreno 619)`，`mismatches=0`，FD `117 → 116`（零泄漏） |
| 跨 API 零拷贝回读（Vulkan→AHB→EGLImage→GLES `glReadPixels`） | **PASS** | `RGBA8` 与 `BGRA8` 精确回读 `(255, 64, 16, 255)` |
| `Xwayland`（Adreno 619 MobileGlues 路径） | **软件回退** | `Xwayland` 可正常启动并运行 X11 应用，但因 MobileGlues 桌面 GL 尚未提供 `GL_OES_EGL_image`，glamor 自动禁用并回落软件光栅 |
| Box64 x86_64 官方测试集（`xta64` 图形隔离后） | **34 / 34 PASS** | `/mnt/asl/opt/graphics/lib/xta64/` 隔离验证无回退 |

---

## 4. 硬件视频解码（V4L2 M2M / VA-API，Qualcomm Venus）

条件：22101317C（Android 14 / API 34，Qualcomm Venus `c2.qti.{avc,hevc,vp9}.decoder`），`rosetta_debug.apk`，ARM64 多核，1920×1080 60 fps 码流（H.264 Main/High 含 B 帧、HEVC Main、VP9 Profile 0）。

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

纹理常驻时桌面 GL 约为原生 1.8–2.1×；每批重传 4 MiB 纹理升至 **9.9×**（28.49 ms），额外成本集中在两者共用的 `virtio-gpu-pipe` 命令流传输与客体内存拷贝上（亦解释了嵌套 `labwc` 上传 8 MiB `wl_shm` 降至 ~51 FPS 的现象）。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
| --- | --- |
| Release APK 实屏对比 | 第 1–4 节均为 `rosetta_debug.apk`（Rust `-Copt-level=2`、gfxstream `opt`，Go/ART 为 debug）；Release（全量 `opt` + R8 + Baseline Profile）尚未同机复测 |
| Vulkan 1.2+ / Mesa Zink 设备 | 22101317C（Adreno 619）为 Vulkan 1.1.128（`zink_capable=false`）；Zink 桌面 GL 4.6 与 `Xwayland` glamor 硬件加速需在支持 Vulkan 1.2+ 且具备全部 Zink 扩展的真机上实测 |
| 真实复杂桌面应用与 x64 3D | 浏览器/办公套件的长期内存与交互帧率、以及 Box64 x64 图形应用的端到端 3D 帧率尚未建立独立基线 |
