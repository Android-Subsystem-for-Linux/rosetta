# winsys 与纯 Wayland 图形真机性能

**在真机 22101317C（Qualcomm Adreno 619，Android 14，debug APK，ARM64 多核，零手工环境变量覆盖）上，宿主 `DisplayRole` 原生纯 Rust Wayland Server 已完整打通硬件 GLES 3.2、MobileGlues 桌面 GL 4.0 与硬件 Vulkan 1.1.128（零拷贝 `zwp_linux_dmabuf_v1` + Android AHB→EGLImage 互操作）：直连 `glmark2` 实测 337–341 FPS（GLES2）与 345–354 FPS（桌面 GL 4.0）；直连 `vkcube-wayland`（60 帧 MAILBOX）、未修改嵌套 `labwc 0.7.1` 下 `vkcube-wayland` 与 `glmark2-es2-wayland`（244 FPS）并发、非一致内存 GPU 拷贝、跨 API Vulkan→AHB→EGLImage→GLES 像素回读与无 `libwayland-client0` 最小容器回退均全部通过。**

## 硬件 Vulkan 与跨 API 零拷贝实测（Adreno 619）

| 设备、源码、产物 | 方法 |
| --- | --- |
| 22101317C（`sunstone`），Android 14 / API 34，Qualcomm Adreno 619（系统 Vulkan `1.1.128`、GLES 3.2）。`rosetta_debug.apk`（debuggable，`DisplayRole` 启用硬件 Vulkan 探测与 AHB→EGLImage 零拷贝），`gfxstream` `ea1439df`（仓外补丁）、`@mesa` `6e4a7708`（仓外补丁）、`MobileGlues` `rosetta`（`2.0.1`） | ARM64 多核容器（`--label dev.rosetta.display=true`，零手工 `-e` 参数），由引擎按 Kumquat `CAPSET_GFXSTREAM_VULKAN` 自动注入 `VK_DRIVER_FILES`。覆盖单应用直连、未修改 Ubuntu 24.04 `labwc 0.7.1` 嵌套并发、非一致 `HOST_VISIBLE \| HOST_CACHED` 同步（`DMA_BUF_IOCTL_SYNC`）+ 100 次压测与宿主 FD 计数、跨 API Vulkan→AHB→EGLImage→GLES 像素回读、最小容器 `$ORIGIN` 回退、GLES/MobileGlues 回归与无显示标签隔离；均为无附加 `SurfaceView` 的纯 GPU/协议路径实测。 |

| 运行形态与项目 | 结果 | 实测指标 / 说明 |
| --- | ---: | --- |
| 宿主硬件 Vulkan 探测与互操作初始化 | **PASS** | `Adreno (TM) 619`（API `1.1.128`，63 扩展），`AndroidAHB` + `glInteropSupported: true` |
| 独立查询 · `vulkaninfo --summary` | **PASS** | `Virtio-GPU GFXStream (Adreno (TM) 619)`，API `1.1.128`，`VK_KHR_wayland_surface` rev 6 |
| 直连宿主 `wayland-0` · `vkcube-wayland --present_mode 1 --c 60` | **PASS** | 60 帧退出码 0，耗时 2.495 s，零拷贝 `zwp_linux_dmabuf_v1` + `open_color_buffer` |
| 嵌套 `labwc 0.7.1` · 并发 `vkcube-wayland`（60 帧）+ `glmark2-es2-wayland` | **PASS** | 两者均退出码 0，`glmark2-es2` 实测 **244 FPS**（4.112 ms/帧，Score 243） |
| 独立 Compute/Transfer · 非一致 `memType[1]` 64 KiB 拷贝 + 100× 压测 | **PASS** | `mismatches=0`，`DisplayRole` FD 数 `117 → 116`（零泄漏，零 SELinux `dmabuf` 拒绝） |
| 跨 API 零拷贝像素验证（Vulkan→AHB→EGLImage→GLES `glReadPixels`） | **PASS** | `RGBA8` 与 `BGRA8` 均精确回读 `(255, 64, 16, 255)`，无 B/R 通道反转 |
| 最小容器回退（移除系统 `libwayland-client.so*` 与 `libffi.so*`） | **PASS** | 经 `DT_RPATH` 自动装载 `/mnt/asl/opt/graphics/lib/private/` 随包库，设备枚举正常 |
| 回归 · 直连宿主 `wayland-0` `glmark2-es2-wayland` / `glmark2-wayland` | **PASS** | **337 FPS**（2.973 ms/帧） / **345 FPS**（2.904 ms/帧，MobileGlues GL 4.0） |
| 隔离 · 无 `dev.rosetta.display=true` 标签容器 | **PASS** | 无 `/dev/dri/renderD128`，`VK_DRIVER_FILES` 与 `WAYLAND_DISPLAY` 均未设置 |

## 宿主 Wayland Server 与嵌套桌面实测（Adreno 619）

| 设备、源码、产物 | 方法 |
| --- | --- |
| 22101317C（`sunstone`），Android 14 / API 34，Qualcomm Adreno 619，系统 GLES 3.2。`app-debug.apk`（debuggable，`:sys:display` 宿主纯 Rust Wayland Server + `libasl-{egl,gbm,gles}.so`），`gfxstream` `ea1439df` 原版只读，`MobileGlues` `rosetta`（基于 `2.0.1`） | ARM64 多核容器（`--label dev.rosetta.display=true`，零手工 `-e` 参数），容器内直接执行 `glmark2-es2-wayland` / `glmark2-wayland`（`-b build:duration=2.0 --visual-config=stencil=8 --swap-mode=immediate`，默认 800×600；Adreno 619 仅提供 `depth=24, stencil=8` 离屏配置，而 `glmark2` 默认参数硬拒绝 `stencil > 0`，普通 EGL/Wayland 应用按 `>= 0` 匹配不受影响）。直连模式为客户端直接连接宿主 `wayland-0`（经 `/mnt/asl/run/xdg/wayland-0`）；嵌套桌面模式在容器内运行未修改 Ubuntu 24.04 `labwc 0.7.1`（`WLR_BACKENDS=wayland WLR_RENDERER=gles2 WLR_WL_OUTPUTS=1`，默认自启 `swaybg`、`waybar` 与 rootless `Xwayland :0`），由 `labwc` 经 `EGL_EXT_image_dma_buf_import` 将窗口化 3D 表面采样合成后再提交宿主 `wayland-0`。两类数据均为无附加 `SurfaceView` 时的纯 GPU/协议路径绝对成本。 |

| 运行形态与项目 | 结果 | 帧时 / 说明 |
| --- | ---: | --- |
| 直连宿主 `wayland-0` · `glmark2-es2-wayland`（`build`） | **341 FPS**（Score 340） | 2.938 ms/帧，Adreno 619 硬件 GLES 3.2 |
| 直连宿主 `wayland-0` · `glmark2-wayland`（`build`，MobileGlues GL 4.0） | **354 FPS**（Score 353） | 2.830 ms/帧，`libasl-egl.so` → `mg_egl_dispatch()` |
| 直连宿主 `wayland-0` · 2D `foot` / `wl-copy` & `wl-paste` | **PASS** | 客体 `tmpfs` memfd 惰性提升与双向剪贴板管道零崩溃 |
| 嵌套 `labwc 0.7.1` 桌面 · 窗口化 `glmark2-es2-wayland`（`build`） | **112 FPS**（Score 111） | 8.969 ms/帧，`labwc` + `swaybg` + `waybar` + `Xwayland :0` 全程存活 |
| 嵌套 `labwc 0.7.1` 桌面 · 窗口化 `glmark2-wayland`（`build`，MobileGlues GL 4.0） | **149 FPS**（Score 148） | 6.728 ms/帧，含 `labwc` GLES2 窗口合成 + 宿主零拷贝提交 |
| 嵌套 `labwc 0.7.1` 桌面 · 窗口化 2D `foot` | **PASS** | `GL_EXT_unpack_subimage` 硬件纹理上传正常 |
| 独立 `Xwayland :1`（默认 glamor）与 `Xwayland :2 -shm` | **PASS** | 持续运行 6 s 零退出、零 `libepoxy` / 符号异常 |
| Android 侧 `DisplayHostSmokeTest`（真机 `DisplayRole` 渲染管线） | **PASS**（0.642 s） | Adreno 619 宿主 EGL/GLES 3.2 + Kumquat + Wayland Server 启动与呈现 |

嵌套桌面模式的帧率低于直连模式，成本主要来自多出的一级客体合成：`labwc` 需要对客户端 DMA-BUF 执行一次 `wlroots` GLES2 渲染合成后再提交给宿主 `wayland-0`，且同屏叠加了 `swaybg` 与 `waybar`。当前结果均测自 `app-debug.apk`（debuggable，无 SurfaceView 上屏限帧）；附加 `DisplayActivity` 实机上屏后的帧率受屏幕刷新率与 `AChoreographer` VSYNC 节流。

## 离屏绘制与上传（客体 GLES / MobileGlues 相对原生绝对成本）

以下离线微基准不经过窗口系统与屏幕呈现，用于衡量 `gfxstream` 客体 GLES 与 MobileGlues 桌面 GL 相对 Android 原生 GLES 的纯命令编码与纹理上传成本。[窗口实现与支持条件](../graphics/winsys.md)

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

纹理常驻时桌面 GL 为 2.84 ms，每批重传 4 MiB 纹理后升至 28.49 ms（与客体 GLES 28.06 ms 接近），额外成本主要落在两者共用的 virtio-gpu 命令流传输与客体内存拷贝上。
