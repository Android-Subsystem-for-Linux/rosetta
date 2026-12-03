# winsys 与纯 Wayland 图形真机性能

## 纯 Wayland 零拷贝桌面路径（Adreno 619）

在真机 22101317C（Qualcomm Adreno 619，Android 14，debug APK，多核运行完整 Ubuntu 24.04 ARM64 `labwc` + `waybar` + `swaybg` + `mako` 桌面容器）上，通过未分叉 `gfxstream` Kumquat + `zwp_rosetta_gfxstream_v1` 零拷贝提交，`1280×720` 窗口化 `glmark2` 无节流（`--swap-mode=immediate`，无 Android SurfaceFlinger 上屏等待）实测 **318～372 FPS（2.69～3.15 ms/帧）**，相对同容器软件 `llvmpipe`（1 FPS / 3592 ms/帧）提升超 350 倍；`labwc` 合成器自身不加载客体 GLES。

| 设备、源码、产物 | 方法 |
| --- | --- |
| 22101317C（`sunstone`），Android 14，Qualcomm Adreno 619，系统 GLES 3.2。`app-debug.apk`（debuggable，含 `displaysys` 与 Linux ARM64 客体图形包），`gfxstream` `5c921810` 原版只读，`MobileGlues` `97558a69` | ARM64 多核容器（`dev.rosetta.display=true`、`dev.rosetta.audio=true`），未修改 Ubuntu 24.04 `labwc 0.7.1` + `swaybg` + `waybar` + `mako` + `foot` + `thunar` 运行中执行 1280×720 窗口化 `glmark2-es2-wayland` 与 `glmark2-wayland`（`--visual-config=id=2 --swap-mode=immediate`，每场景 2.0 s）。下表前段为无附加 `SurfaceView` 的纯 GPU 提交与零拷贝路径绝对成本；附加 `DisplayActivity` 实机上屏（`1080×2400 @ 120 Hz` `SurfaceView` + `AChoreographer` VSYNC + 宿主 `CompositorGl` 同时合成 `swaybg`、`waybar`、`foot` 与 `640×480` 窗口化 `glmark2-wayland` `jellyfish` 15 s）实测 **217 FPS / 4.617 ms/帧**（3D/2D 像素完整上屏、零整屏读回、关闭重开 `DisplayActivity` 无死锁且 `wl-copy` 实时回写 Android 系统剪贴板）。 |

| 1280×720 窗口化场景 | `glmark2-es2-wayland` FPS / 帧时 | `glmark2-wayland`（MobileGlues GL 4.0）FPS / 帧时 |
| --- | ---: | ---: |
| `build` | 318 FPS / 3.153 ms | 359 FPS / 2.791 ms |
| `texture` | 357 FPS / 2.804 ms | 348 FPS / 2.878 ms |
| `shading`（Phong） | 353 FPS / 2.836 ms | 350 FPS / 2.863 ms |
| `bump` | 372 FPS / 2.692 ms | 366 FPS / 2.740 ms |
| 综合得分 | **349** | **354** |

## 历史基线：早期 X11/GLX XImage 路径（Mali-G76，已移除）

同一部荣耀 YAL-AL10 上，320×240 窗口的实际呈现间隔中位数为 Android 原生 **16.66 ms**、Linux GLX 经 XImage 和整帧转发 **33.32 ms**。同一 Linux 帧按行转发时为 **66.63 ms**。按中位间隔折算，三种路径约为 60、30、15 帧/秒。独立的离屏测试中，桌面 Core GL 的三项纯绘制耗时为原生的 **1.75～2.03 倍**，每批上传 4 MiB 纹理并绘制为 **9.90 倍**。[窗口实现与支持条件](../graphics/winsys.md)

## 设备与测量口径

| 设备、源码、产物 | 方法 |
| --- | --- |
| 荣耀 YAL-AL10，Android 10 / API 29，Mali-G76 r18p0，系统 GLES 3.2，60 Hz。窗口模块 0.1.2（改名前测量，提交 `2a1c18d8`），gfxstream `5c921810`，MobileGlues `97558a69` 加多段着色器修复 | ARM64 release，宿主按 API 26 构建。渲染线程与 Linux 进程使用全部 8 核（`0xff`），设备自行调频。Linux 程序在手机上的 PRoot 内运行，原版 gfxstream 只开放 GLES，通过 virtio pipe 连接。采样与绘制都在手机上完成。 |

## 窗口实际呈现

原生组由 Android 探针直接调用系统 EGL/GLES，在 SurfaceView 绘制色块和每帧唯一的序号。Linux 组由 GLX 客户端经 MobileGlues、gfxstream 和 Mali 绘制相同内容。Xvfb 提供可读像素的虚拟 X11 屏幕，测试从窗口系统和 Android 两端分别核对画面。

| Linux 组一次上屏经过的边界 | 像素如何移动 |
| --- | --- |
| gfxstream 宿主 → 客体内存 | winsys 请求 `TransferRead`。宿主把整张颜色缓冲读入线性缓冲 `mLinear`，再复制进客体可读的内存段（iovec）。[宿主颜色读回](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/virtio_gpu_resource.cpp#L751-L767) · [传到 iovec](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/virtio_gpu_resource.cpp#L549-L587) |
| winsys → Xvfb | winsys 在 CPU 上把 RGBA 换序为 BGRA，用 X11 `PutImage` 写入 pixmap，由 Present 更新可见窗口。[窗口提交](../../winsys/gfxstream/src/present.rs) |
| Xvfb → Android 探针 → SurfaceView | 探针先读本帧序号，再用 `XGetImage` 取回整窗，通过手机本机 TCP 发送。Android 收齐字节后拷入上传缓冲，调用 GLES 更新纹理，再画到同一 SurfaceView。应用级确认使下一帧在上一帧提交到 Android 后才开始。 |

本页下表的 **15 / 30 帧/秒只对应早期 320×240 Xvfb 验证链**；现行纯 Wayland 零拷贝 `DisplayActivity` 路径的实测见文首表格。[winsys 现行实现](../graphics/winsys.md)

每轮预热 30 帧、测量 150 帧。Linux 按逐行、整帧、整帧、逐行交错测量，原生在同一台手机上复测。下表使用 SurfaceFlinger 对应图层每轮保留的 126 个相邻呈现间隔。每轮末帧的 76,800 个像素均通过 PixelCopy 比对。

| 同一 320×240 场景 | 第一轮 p50 / p95（ms） | 第二轮 p50 / p95（ms） | 按中位间隔折算，相对原生的呈现速率 |
| --- | ---: | ---: | ---: |
| Android 原生 GLES | 16.66 / 16.67 | 16.66 / 16.67 | 100% |
| Linux GLX，探针一次提交整帧像素 | 33.32 / 33.33 | 33.32 / 33.33 | 50% |
| Linux GLX，探针把每帧按 240 行发送 | 66.63 / 83.30 | 66.63 / 83.30 | 25% |

### 时间花在哪里

Linux 客户端和 Android 接收端使用同一台手机的单调时钟，按帧序号对齐。下表是每种方式 300 帧的**平均墙钟时间**，各段可以相加。总计从客户端开始绘制算到它收到 Android 的确认。屏幕实际呈现另由上表的 SurfaceFlinger 时间戳衡量。

| 相邻的两个测量点 | 按行发送（ms） | 整帧发送（ms） |
| --- | ---: | ---: |
| 更新画面、绘制，到 `glXSwapBuffers` 返回 | 6.20 | 5.81 |
| 交换返回，到 X11 窗口读到本帧序号 | 15.60 | 18.39 |
| 读出整个 X11 窗口并核对采样像素 | 1.05 | 1.00 |
| X11 完成读回，到 Android 收齐 307,200 字节 | 28.17 | 2.26 |
| Android 拷入上传缓冲、提交纹理和绘制 | 1.73 | 1.69 |
| Android 交换缓冲，到 Linux 收到确认 | 3.13 | 3.06 |
| **合计** | **55.88** | **32.21** |

两种方式使用相同的驱动、像素数量和接收端。合并发送使接收整帧这段平均缩短 **25.91 ms**。整帧模式下，绘制到 X11 读到序号仍占 **24.20 ms**，已经超过 60 Hz 的一帧预算。该段包含 XImage 读回、Present 排队以及探针观察可见序号的等待。单独给逐行发送端设置 `TCP_NODELAY`，两轮呈现间隔中位数分别为 49.98、83.30 ms，整帧发送的改善在两轮均出现。

## 离屏绘制与上传

三个程序由同一份测试源码编译。原生组在 Android 直接调用 EGL/GLES，Linux GLES 组直接使用 gfxstream 客体 GLES，桌面 Core 组经 MobileGlues 调用同一 gfxstream。三组使用相同的顶点、纹理、RGBA8 帧缓冲和等价着色器。每批从第一次绘图或上传调用计时到 `glFinish` 返回，覆盖命令提交和 GPU 完成。该测量不经过 XImage、Xvfb 转发和手机屏幕。

三种路径轮换顺序跑三轮，每项每轮预热 12 批、测量 72 批，结束时独立核对 16 个像素。表内为各轮 p50 和 p95 的中位数，单位为毫秒。

| 每批工作 | Android GLES p50 / p95 | Linux gfxstream GLES p50 / p95 | Linux 桌面 GL p50 / p95 | 桌面 GL / 原生耗时（p50） |
| --- | ---: | ---: | ---: | ---: |
| 64×64，1 次绘制 | 0.52 / 0.81 | 1.19 / 2.29 | 0.92 / 1.45 | 1.75× |
| 64×64，分成 256 个 4×4 区域逐个绘制 | 2.69 / 3.18 | 5.39 / 5.90 | 5.46 / 5.90 | 2.03× |
| 1024×1024，1 次全屏填充 | 1.05 / 1.55 | 1.94 / 2.42 | 1.96 / 2.40 | 1.86× |
| 复用已上传的纹理，采样绘满 1024×1024 | 1.34 / 1.53 | 2.82 / 3.23 | 2.84 / 3.51 | 2.12× |
| 上传 4 MiB RGBA8 纹理，再采样绘满 1024×1024 | 2.88 / 3.43 | 28.06 / 29.47 | 28.49 / 29.54 | 9.90× |

256 次小绘制与一次小绘制覆盖相同的 4,096 个像素，前者另有 256 次 scissor 设置，能观察频繁提交的成本。保持采样着色器和输出尺寸相同，纹理常驻时桌面 GL 需 2.84 ms，每批重传后需 28.49 ms，相差 25.65 ms。原生相同对照相差 1.53 ms。两种 Linux 接口的大上传结果接近，主要额外成本落在它们共用的客体环境和 gfxstream 路径。手机自行调频，三轮大上传的原生 p50 为 2.82、2.88、5.47 ms，桌面 GL 为 28.62、28.49、28.27 ms。表中的倍率对应这组输入与取样方法。
