# 图形、Wayland 与硬件视频解码真机性能

**在真机 22101317C（Snapdragon 695 / Qualcomm Adreno 619，Android 14 / API 34，debug APK，ARM64 多核，零手工环境变量覆盖）上，宿主 `DisplayRole` 原生纯 Rust Wayland Server、Tier 1 `ASurfaceControl` HWC `DEVICE` 直接扫描输出、多线程 Kumquat GPU 服务、双缓冲直写 2D `wl_shm` 管线与 `MediaCodec`/`AImageReader` 硬件视频解码已全部实测通过：原版 `glmark2` 达 339 FPS（GLES2）与 348 FPS（MobileGlues GL 4.0），嵌套 `labwc 0.7.1` 下 `glmark2-es2` 达 285 FPS；1080p 2D `wl_shm` 直写达 482 FPS（p50 1.936 ms）且实屏 HWC `DEVICE` 色彩零偏差；H.264 / HEVC / VP9 8/8 1080p60 硬解 `PSNR=inf` 逐比特精确且 CPU 占用下降 1.7–2.5×。** 架构与协议实现见 [图形与媒体架构](../graphics/architecture.md)、[Wayland 协议与桌面](../graphics/wayland.md)、[渲染栈](../graphics/rendering.md) 与 [硬件视频解码](../graphics/video.md)。

## 1. 2D `wl_shm` 直写与 Tier 1 HWC 直接扫描输出（Adreno 619）

| 设备、源码、产物 | 方法 |
| --- | --- |
| 22101317C（`sunstone`），Android 14 / API 34，Snapdragon 695 / Adreno 619（1080×2400 @ 120 Hz）。`rosetta_debug.apk`（debuggable，`DisplayRole` Tier 1 `SurfaceControlPresenter` + `Native2dStore` 双缓冲乒乓 + 原生 `HAL_PIXEL_FORMAT_BGRA_8888` 探测） | ARM64 多核容器（`--label dev.rosetta.display=true`），C `libwayland-client` 测试程序对 1920×1080 表面执行 10 次预热 + 120 次 `attach + damage_buffer + commit + wl_display_roundtrip` 测量延迟（无 SurfaceView 限帧）；实屏颜色验证在 `DisplayActivity` 前台运行下用 `screencap` 与 `dumpsys SurfaceFlinger` 核验 HWC `DEVICE` 直出与中心像素 RGBA 值。 |

| 测试项 | 结果 | 实测指标 / 说明 |
| --- | ---: | --- |
| `HAL_PIXEL_FORMAT_BGRA_8888` AHB 硬件探测 | **PASS** | `Native2dStore: native BGRA_8888 AHB overlay supported=true`（零 CPU 通道重排） |
| 实屏 HWC 直出 · `ARGB8888` (`0xFFFF4010`) | **PASS** | `RosettaLayer-0` 命中 HWC **`DEVICE`**（`0 0 1080 2400`），`screencap` 中心 `(255, 64, 16, 255)` 精确匹配 |
| 实屏 HWC 直出 · `XRGB8888` (`X=0x00`, `0x00FF4010`) | **PASS** | HWC `TRANSPARENCY_OPAQUE` 正确忽略 X 通道，`screencap` 中心 `(255, 64, 16, 255)` 精确匹配 |
| 1080p 全帧 `ARGB8888`（加封 `F_SEAL_SHRINK`） | **481.7 FPS** | p50 **1.936 ms** / p95 2.834 ms / avg 2.076 ms（与 `ABGR8888` 1.928 ms 一致，零重排开销） |
| 1080p 全帧 `ABGR8888`（加封 `F_SEAL_SHRINK`） | **482.5 FPS** | p50 **1.928 ms** / p95 3.095 ms / avg 2.073 ms |
| 1080p 全帧 `ARGB8888`（未加封 FD 直写 `pread`） | **260.2 FPS** | p50 **3.744 ms** / p95 5.159 ms / avg 3.844 ms（零 16 MiB 中转缓冲） |
| 1080p 全帧 `ABGR8888`（未加封 FD 直写 `pread`） | **260.9 FPS** | p50 **3.729 ms** / p95 4.808 ms / avg 3.833 ms |
| 256×256 局部脏区 `ARGB8888`（加封 / 未加封） | **1677.0 / 891.3 FPS** | p50 **0.496 ms** / **1.044 ms** |

## 2. 3D 渲染、硬件 Vulkan 与多线程 Kumquat 并发（Adreno 619）

| 设备、源码、产物 | 方法 |
| --- | --- |
| 22101317C（`sunstone`），Android 14 / API 34，Adreno 619（系统 GLES 3.2、Vulkan `1.1.128`）。`rosetta_debug.apk`（debuggable，多线程 `KumquatServer` + Sentry 零分配 `kumquatConn` + `drm_syncobj` 显式同步 + 4-slot EGL/GBM），`gfxstream` `ea1439df`（仓外补丁）、`@mesa` 26.3（无 LLVM 仓外补丁）、`MobileGlues` `rosetta`（`2.0.1`） | ARM64 多核容器（`--label dev.rosetta.display=true`，零手工 `-e` 参数）。`glmark2-es2-wayland` 与 `glmark2-wayland` 直接以原版参数运行（`-b build:duration=2.0 --swap-mode=immediate`，不再需要 `--visual-config`）；嵌套桌面采用未修改 Ubuntu 24.04 `labwc 0.7.1`（`WLR_BACKENDS=wayland WLR_RENDERER=gles2 WLR_WL_OUTPUTS=1`）；4 客户端并发压测同时运行 `glmark2-es2-wayland`、`glmark2-wayland`、720 帧 1080p `shm_bench` 与 10 轮 `glmark2 --validate` + `vainfo`。无附加 `SurfaceView` 限帧。 |

| 运行形态与项目 | 结果 | 实测指标 / 说明 |
| --- | ---: | --- |
| 宿主硬件 Vulkan 与 Zink 能力探测 | **PASS** | `Adreno (TM) 619`（API `1.1.128`，63 扩展，`zink_capable=false`，自动路由 MobileGlues GL 4.0） |
| 9 格式 AHB DMA-BUF 探测 | **PASS** | `scanout` 与 `linear` 均支持 `[AB24, XB24, AR24, XR24, AB30, XB30, AB4H, NV12, P010]` |
| 直连宿主 `wayland-0` · 原版 `glmark2-es2-wayland` | **339 FPS**（Score 338） | 2.956 ms/帧，零 `--visual-config` 开箱运行 |
| 直连宿主 `wayland-0` · 原版 `glmark2-wayland`（MobileGlues GL 4.0） | **348 FPS**（Score 347） | 2.881 ms/帧，`libasl-egl.so` → `mg_egl_dispatch()` |
| 嵌套 `labwc 0.7.1` 桌面 · `glmark2-es2-wayland` | **285 FPS**（Score 284） | 3.519 ms/帧（多线程 Kumquat + 4-slot 交换链） |
| 4 客户端并发压测（GLES + 桌面 GL + 720 帧 2D shm + 10× 校验循环） | **PASS**（4/4 退出码 0） | 并发下仍维持 GLES **116 FPS** + GL **142 FPS** + 2D shm **575.6 FPS**，零死锁、零报错、`DisplayRole` 145 FD |
| 独立 Vulkan · `vulkaninfo --summary` / `vkcube-wayland --present_mode 1 --c 60` | **PASS** | `Virtio-GPU GFXStream (Adreno (TM) 619)`，60 帧零拷贝 `zwp_linux_dmabuf_v1` + `wp_linux_drm_syncobj_v1` |
| 非一致 `HOST_VISIBLE \| HOST_CACHED` 64 KiB 拷贝 + 100× 压测 | **PASS** | `mismatches=0`，`DisplayRole` FD `117 → 116`（零泄漏） |
| 跨 API 零拷贝回读（Vulkan→AHB→EGLImage→GLES `glReadPixels`） | **PASS** | `RGBA8` 与 `BGRA8` 均精确回读 `(255, 64, 16, 255)` |
| 最小容器回退（移除系统 `libwayland-client.so*` 与 `libffi.so*`） | **PASS** | `$ORIGIN` `DT_RPATH` 自动装载随包私有库 |
| 独立 `Xwayland :1`（glamor）与 `Xwayland :2 -shm` | **PASS** | 零退出、零符号异常 |
| Box64 x86_64 官方测试集（`xta64` 图形隔离后） | **34 / 34 PASS** | `/mnt/asl/opt/graphics/lib/xta64/` 隔离验证无回退 |

## 3. 硬件视频解码（V4L2 M2M / VA-API，Qualcomm Venus）

| 设备、源码、产物 | 方法 |
| --- | --- |
| 22101317C（`sunstone`），Android 14 / API 34，Qualcomm Venus 硬件解码器（`c2.qti.avc.decoder`、`c2.qti.hevc.decoder`、`c2.qti.vp9.decoder`，上限 1920×1920）。`rosetta_debug.apk`（debuggable，`VideoDecoderHost.kt` 异步 `MediaCodec` + UniFFI `0.33.0` `&mut [u8]` + NDK `AImageReader` + `/dev/video0` + `asl_drv_video.so`） | ARM64 多核容器（`--label dev.rosetta.display=true`）。采用 1920×1080 60 fps 测试码流（H.264 Main、H.264 High 含 B 帧、HEVC Main、VP9 Profile 0）：① 60 帧全解码并与 FFmpeg 软解参考逐帧计算 PSNR；② 300 帧 `ffmpeg -f null -` 对比软解与 VA-API 零拷贝硬解 CPU 耗时；③ 59 帧直通 V4L2 M2M 无写盘吞吐；④ `mpv --hwdec=vaapi --vo=dmabuf-wayland` 零拷贝播放；⑤ 130 轮连续 open/decode/close 压测与 `DisplayRole` FD 计数。 |

| 测试项 | 结果 | 实测指标 / 说明 |
| --- | ---: | --- |
| 硬件解码器探测、`vainfo` 与 `v4l2-ctl` | **PASS** | 自动发现 `c2.qti.{avc,hevc,vp9}.decoder`；`LIBVA_DRIVER_NAME=asl` 与 `/dev/video0` 自动就绪 |
| V4L2 M2M 1080p60 精度（`h264_main` / `h264_high` / `hevc` / `vp9`） | **4 / 4 PASS** | 全部 60/60 帧 **`PSNR y:inf u:inf v:inf average:inf min:inf max:inf`**（逐比特一致） |
| VA-API 1080p60 精度（`h264_main` / `h264_high` B 帧 / `hevc` / `vp9`） | **4 / 4 PASS** | 全部 60/60 帧 **`PSNR y:inf u:inf v:inf average:inf min:inf max:inf`**（逐比特一致） |
| 300 帧 1080p60 HEVC CPU 卸载（`ffmpeg -f null -`） | **~2.5× 降低** | 软解 CPU **18.02 s**（user 16.13 + sys 1.89，wall 6.45 s）vs VA-API 零拷贝 **7.10 s**（user 4.87 + sys 2.23，wall 7.49 s，含首次初始化 ~1.5 s） |
| 300 帧 1080p60 H.264 High CPU 卸载（`ffmpeg -f null -`） | **~1.7–2.2× 降低** | 软解 CPU **11.53 s**（user 9.51 + sys 2.02，wall 5.38 s）vs VA-API 零拷贝 **6.83 s**（user 4.36 + sys 2.47，wall 7.22 s） |
| V4L2 M2M 零拷贝纯吞吐（59 帧 1080p H.264，无写盘） | **171 FPS** | 耗时 0.345 s |
| `mpv --hwdec=vaapi --vo=dmabuf-wayland`（H.264 High & VP9） | **PASS** | 零拷贝 `zwp_linux_dmabuf_v1` NV12 播放，零解码报错、零 `RosettaDisplay` 警告 |
| 130× 连续 open/decode/close 压测 | **PASS** | 100/100 轮耗时 16.22 s，`DisplayRole` FD 收敛回落（`128 → 191 → 183`，Android Codec2 `BufferPool2.0` 缓存，零 socket/memfd/dmabuf/sync_file 泄漏） |
| 隔离 · 无 `dev.rosetta.display=true` 标签容器 | **PASS** | 无 `/dev/dri/renderD128`、无 `/dev/video0`，`WAYLAND_DISPLAY`/`VK_DRIVER_FILES`/`LIBVA_DRIVER_NAME` 均未注入 |

## 4. 离屏绘制与上传（客体 GLES / MobileGlues 相对原生绝对成本）

以下离线微基准不经过窗口系统与屏幕呈现，用于衡量 `gfxstream` 客体 GLES 与 MobileGlues 桌面 GL 相对 Android 原生 GLES 的纯命令编码与纹理上传成本。[渲染栈实现与约束](../graphics/rendering.md)

| 设备、源码、产物 | 方法 |
| --- | --- |
| 荣耀 YAL-AL10，Android 10 / API 29，Mali-G76 r18p0，系统 GLES 3.2。`gfxstream` `5c921810`，`MobileGlues` `97558a69` 加多段着色器修复 | ARM64 release，全 8 核（`0xff`）。原生、Linux gfxstream GLES 与 Linux MobileGlues 桌面 GL 由同一份源码编译，使用相同顶点、纹理、RGBA8 帧缓冲与等价着色器，从首次绘制/上传计时到 `glFinish` 返回；三组轮换跑三轮（每轮预热 12 批、测量 72 批），表内为各轮 p50 / p95 中位数（ms）。 |

| 每批工作 | Android GLES p50 / p95 | Linux gfxstream GLES p50 / p95 | Linux 桌面 GL p50 / p95 | 桌面 GL / 原生耗时（p50） |
| --- | ---: | ---: | ---: | ---: |
| 64×64，1 次绘制 | 0.52 / 0.81 | 1.19 / 2.29 | 0.92 / 1.45 | 1.75× |
| 64×64，分成 256 个 4×4 区域逐个绘制 | 2.69 / 3.18 | 5.39 / 5.90 | 5.46 / 5.90 | 2.03× |
| 1024×1024，1 次全屏填充 | 1.05 / 1.55 | 1.94 / 2.42 | 1.96 / 2.40 | 1.86× |
| 复用已上传的纹理，采样绘满 1024×1024 | 1.34 / 1.53 | 2.82 / 3.23 | 2.84 / 3.51 | 2.12× |
| 上传 4 MiB RGBA8 纹理，再采样绘满 1024×1024 | 2.88 / 3.43 | 28.06 / 29.47 | 28.49 / 29.54 | 9.90× |

纹理常驻时桌面 GL 为 2.84 ms，每批重传 4 MiB 纹理后升至 28.49 ms（与客体 GLES 28.06 ms 接近），额外成本主要落在两者共用的 `virtio-gpu-pipe` 命令流传输与客体内存拷贝上。
