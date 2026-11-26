# Android gVisor 图形加速实施计划

**实施路线定为 gfxstream 同时承载 Vulkan 和 OpenGL ES（GLES）。** 容器里的 Linux 程序（guest）照常使用桌面 OpenGL。guest 用户态驱动完成 OpenGL → GLES 转译，再把 GLES 命令交给 gfxstream。兼容管线复用 **GL4ES**，现代 Core 管线以 **MobileGlues** 的轻量实现为基础，补齐通用桌面语义。产品把两者的实现收进同一个对应用公开的 GL 驱动。Vulkan 应用则通过 Linux gfxstream ICD（由 Vulkan loader 装载的驱动）使用 Android 硬件 Vulkan。

**MobileGL 自带跨进程渲染在本机跑通了桌面 GL 4.3 计算和真实屏幕呈现。** GL4ES → gfxstream 在共同通过图像校验的 Linux `glmark2` 上领先，分数中位数为读回 **945 对 268**、交换到 Xvfb **130 对 120**。同场 VirGL 为 **185 / 81**。现代 Core 的轻量转译也已在 gfxstream 上完成逐像素验证。由此选择轻量前端加 gfxstream 的性能方向，MobileGL 的正确性与呈现实现用作工程参照，VirGL 保留为 Mesa 行为对照。分块上传是 MobileGL 自带协议胜出的负载，产品要针对它优化。以下测量来自 Adreno 619。

| 宿主条件与应用请求 | 固定的数据路径 | 发布条件 |
| --- | --- | --- |
| **系统 GLES ≥ 3.2**，桌面 GL，含无可用硬件 Vulkan 的手机 | Linux GLX/EGL → 桌面 GL 用户态前端 → gfxstream GLES → Android EGL/GLES | 产品目标是桌面 GL 2.1 兼容管线和 Core 3.3/4.3。按通过 API 正确性、真实窗口和普通应用性能验收的版本与扩展公布能力 |
| 系统 GLES ≥ 3.2，原生 Linux GLES | Linux EGL/GLES → gfxstream GLES → Android EGL/GLES | 实测虚拟 ES 上限为 3.1。完整客体 ES 3.2 须补全命令和扩展并通过对应 CTS。设备门槛以宿主真实 context 为准 |
| 系统 GLES ≥ 3.2，应用请求 Vulkan | Linux Vulkan loader → gfxstream ICD → Kumquat → Android gfxstream → 系统 Vulkan | 同时具备可用硬件 Vulkan、符合规范的 guest 可见内存、同步及窗口系统集成（WSI）。设备缺 Vulkan 时保留硬件 GL，Vulkan loader 看到零个可用硬件设备或相应初始化错误 |
| 系统 GLES < 3.2 | 此设备不开放图形加速会话 | 返回实际 GPU、版本和不满足的准入条件 |

## 桌面 OpenGL 的真机对照

固定版本为 GL4ES 1.1.7（`8b1a3da5`）、MobileGlues 2.0.0（`97558a69`）、MobileGL 26.11-alpha.1（`9df3600f`）、gfxstream `5c921810`、Kumquat/Rutabaga `9f22cc99`、AOSP Mesa guest `6e4a7708`。下表五条路径都在同一台 Redmi 的硬件 GPU 上执行过桌面着色器。VirGL 使用 Mesa 的 Gallium 命令流，gfxstream 传 GLES，MobileGL 自带的 MGPipe 在 Linux 客户端和 Android 服务端之间传渲染状态、命令及资源数据。[GL4ES][gl4es] · [MobileGlues][mg-glues] · [gfxstream GLES][gfx-gltest] · [MobileGL 跨进程客户端][mg-client] · [VirGL guest][vtest-winsys]

| 实际连接的进程和协议 | 验证结果与接入条件 |
| --- | --- |
| Linux GL4ES 1.1.7 → gfxstream GLES 编码器 → Kumquat/ASG 共享环 → Android gfxstream → 系统 GLES | 旧式固定管线和桌面 GLSL 可复用 GL4ES。它在 guest 用 GLES2 后端，基础绘制走共享环，能在关闭 Vulkan 的构建中运行。宿主 EGL 还需提供 `EGL_KHR_gl_texture_2D_image`。Linux EGL 胶合须把桌面可渲染位映射到对应 ES 位，GLX 须按分量报告真实的 `GLX_BUFFER_SIZE`。[GL4ES 能力与限制][gl4es] · [gfxstream guest EGL][gfx-egl] · [宿主 EGL 要求][gfx-gl-ext] |
| Linux MobileGlues → 同一 gfxstream GLES → 系统 GLES | AArch64 Linux 库直接处理 Core GL 与 GLSL，底层明确装载 gfxstream EGL/GLES。强制关闭 ANGLE 和错误忽略后，Core 3.3 的三项图像负载均通过。默认 4.0 配置会拒绝 4.3 context。单独启用上游的 4.3 和 compute 配置后，SSBO 结果 64/64 正确。完整 4.3 仍须逐项验证。[MobileGlues EGL][mgl-egl] · [上游设置][mgl-settings] |
| Linux MobileGL → 上游自带 MGPipe 共享内存 → Android MobileGL Espryt → 系统 GLES | 选 `MOBILEGL_TRANSPORT=spawn`、`MOBILEGL_IPC_DATA=shm`、`MOBILEGL_BACKEND_TYPE=DirectGLES`。服务端通过路径型 socket 交付 command、staging、reply、event 四个共享段和三个唤醒用 socket 描述符。Android 的 `ASharedMemory_create` 在此机上产生的段，guest 映射 8,392,704 字节时报 `ENODEV`。改为服务端用普通 `memfd_create + ftruncate` 分配后，同版 Linux 客户端、Android 服务和原有同步协议工作。共享段承载命令与数据，显示 buffer 留在宿主。[共享段布局][mg-rings] · [分配实现][mg-shm] · [握手与唤醒][mg-client] |
| Linux MobileGL 单进程转译 → 同一套 gfxstream GLES → 系统 GLES | 让同版 Espryt 在 guest 执行并显式装载 gfxstream EGL/GLES。私有 GLES1/2 编码库须隐藏重复导出的公共 `gl*` 符号，否则 GLES2 查符号会误入 GLES1 的 `glLogicOp`。修正后离屏图像正确、正常退出。底层虚拟上下文报告 ES 3.1 / ESSL 3.10。该组合运行 X11 `glmark2` 时，请求 ES 3.2 被编码器以 `EGL_BAD_CONFIG` 拒绝，随后客户端退出 139。[gfxstream 版本检查][gfx-egl] · [MobileGL Linux 窗口接口][mg-linux] |
| Linux Mesa 25.1.9 virpipe → vtest → Android virglrenderer 1.3.0 → 系统 GLES | 使用上文已验证的双源混合修正。普通资源由服务端创建 memfd，宿主接收 Gallium 批次。此版 `virgl_vtest_flush_frontbuffer` 在已有 displaytarget 时调用 `transfer_get_internal` 再显示，常规 X11 路径包含像素读回。[vtest 传输][vtest-client] · [frontbuffer 与资源映射][vtest-winsys] · [服务端资源][vtest-server] |

gfxstream 的 ASG（address-space graphics）在可映射的共享环里批量提交命令。固定版 Linux GLES 首连把 ASG 的 capset 写成 Vulkan。显式设置名为 `virtio-gpu-asg` 的环境值还会在这条 GLES 客户端路径选中 pipe。验证构建按实际 API 选择 `gfxstream-gles`、让 Linux 走 ASG，修正 transfer 的完成 FD 方向，选择 Android 的 EGL-on-EGL 与 native-window 实现，并用 API 26 可用的对齐分配入口。宿主只启动 `gfxstream-gles` capset。以上改动都在图形用户态，沿用既有 Sentry、executor 和 decorfs。[GLES 建连][gfx-hostconn] · [Linux ASG][asg] · [Kumquat transfer][kum-client] · [Android 窗口实现][gfx-android-window]

### 普通 Linux 图形程序

| 设备、构建与输入 | 测量方式 |
| --- | --- |
| 2026-11-27，Redmi 22101317C，Adreno 619，Android 14。Rosetta `1740487a` 的 release core/Sentry/shim，多核缺省调度，不可调试的独立试验 APK。图形适配链接在这个包里。所有 guest 路线走同一包的 OCI/runsc 和 AArch64 Linux ELF | 未改动的桌面 GLX `glmark2 2023.01`。同一 Alpine rootfs、Xvfb、RGBA8/D24S8、禁用 MSAA。800×600 跑上游的场景采样点颜色验证，320×240 依次跑 VBO build、linear texture 和 Phong shading，各 2 秒。两种结束方式分别为读回帧中心像素和交换到同一 X server。各路线通过上游颜色验证并正常退出后计分。[glmark2 帧结束实现][glmark-end] |

| 桌面 GL 路线 | 读单像素，三轮分数中位数（范围） | 交换到 Xvfb，三轮分数中位数（范围） |
| --- | ---: | ---: |
| GL4ES → gfxstream GLES | **945**（926–999） | **130**（129–132） |
| MobileGL 自带跨进程 | 268（238–273） | 120（115–131） |
| Mesa VirGL | 185（182–194） | 81（78–81） |
| MobileGL 单体 → gfxstream GLES | 创建上下文时退出 | 同一初始化故障，无分数 |

三轮变换执行顺序。GL4ES → gfxstream 相对 VirGL 的读回分数为 **5.11 倍**，交换到 Xvfb 为 **1.60 倍**。相对 MobileGL 自带跨进程分别为 3.53 和 1.08 倍，后者的三轮交换分数范围有重叠。窗口开销明显缩小了渲染端的差距。

`readpixels` 有 GPU 完成依赖。交换列还包含到 Xvfb 的窗口开销。GL4ES 的 `LIBGL_FB=3` 使用 pbuffer 并把像素交给 X11，Xvfb 的交换分数不可换算为手机屏幕帧率。三条通过路线的 guest GL renderer 都指向 Adreno。测试 APK 的 SHA-256 为 `07ddc0d5c61b9b85afc876aa4f2ab77e27fef3bf4e4508aa378947ab0d6033e9`，`glmark2` 为 `2abdeff526dddba5a8702f965f3791375a076bdfe107560dbba372c29a4ab05b`。[GL4ES 的 X11 模式][gl4es-usage] · [MobileGL 的 X11 显示方式][mg-linux]

复验时先用 `--validate` 核对三个场景的参考色，再用以下参数测量。分数是这三个场景的上游聚合值。

```sh
for end in readpixels swap; do
  glmark2 --size 320x240 --frame-end "$end" \
    --visual-config red=8:green=8:blue=8:alpha=8:buffer=32:depth=24:stencil=8:samples=0 \
    -b build:use-vbo=true:duration=2.0 -b texture:texture-filter=linear:duration=2.0 \
    -b shading:shading=phong:duration=2.0
done
```

### 渲染、同步与实际屏幕

同一 release 包、同一桌面绘制 ELF（SHA-256 `d638fe83739816ee68154c645d81acdd239654c3b183db8e1aebd58c48437acf`）。128×128 RGBA8，每项预热 12 帧、计时 48 帧。第一项每帧变更 scissor 和颜色、画 256 次。第二项每帧上传 256 KiB 的 RGBA8 纹理并绘制。第三项在 256 次绘制中增加 16 次有数据依赖的单像素读回。三项每帧末尾还读一像素确认完成，并在预热、测量末尾各核对整幅 16,384 像素。以下为毫秒，越低越好。

| 桌面 GL 路线 | 256 次绘制 p50 / p95 | 上传 p50 / p95 | 带 16 次同步读回 p50 / p95 |
| --- | ---: | ---: | ---: |
| GL4ES → gfxstream GLES | **2.36 / 2.97** | **2.84 / 4.78** | **9.43 / 15.58** |
| MobileGL 自带跨进程 | 28.88 / 53.59 | 10.35 / 13.39 | 75.84 / 86.06 |
| Mesa VirGL | 6.65 / 8.83 | 4.63 / 7.09 | 53.19 / 59.21 |
| MobileGL 单体 → gfxstream GLES | 253.19 / 362.85 | 9.60 / 14.99 | 259.57 / 272.78 |

前三行取三轮各项分位数的中位数，最后一行是一次完整测量。把相同的 MobileGL 转译器移到宿主，256 次绘制的 p50 从 253.19 ms 降到 28.88 ms。单次大上传的差距显著小于频繁绘制。

使用同源原生 Bionic 程序时，系统 GLES 对应三项的单轮 p50 为 1.73、1.10、9.57 ms。相同设备上的 Android 原生 MobileGL 单进程为 2.22、0.86、10.48 ms。前者用等价的 ESSL 1.00 着色器，后者用桌面 GLSL。两组在应用 UID 的独立诊断进程运行，没有 Linux 容器与 Android 窗口。这组数据定位转译和跨边界成本，帧末强制读回还会放大调度差异。[性能归因要求][perf]

**现代 Core 使用相同输入。** 在同一 release 包里，显式请求桌面 Core 3.3，使用 GLSL 330 和 VAO，保留同样的整幅验算。MobileGlues 设 `enableNoError=1`（关闭错误忽略）、`enableANGLE=2`（强制关闭 ANGLE）。下表记录换序运行的两轮 p50 范围，单位 ms。最后一行仅有一轮。

| Core 3.3 路线 | 256 次绘制 | 256 KiB 上传 | 带 16 次同步读回 |
| --- | ---: | ---: | ---: |
| MobileGlues → gfxstream GLES | **1.56–1.73** | **2.88–3.46** | **6.56–6.95** |
| MobileGL 自带跨进程 → 系统 GLES | 19.24–30.91 | 5.81–10.59 | 70.31–80.52 |
| MobileGL 单体 → gfxstream GLES | 306.34 | 11.56 | 269.49 |

**MobileGL 自带跨进程在分块上传上占优。** 用上游未改动的 `DriverBench` AArch64 ELF 再做两轮，第二轮对调顺序。每项预热 30 帧、计时 40 帧，在离屏 FBO 绘制并以 fence 等待。下表给出两轮各自的中位帧时间范围，单位 ms。它用于分辨负载的差别，数值正确性由前述独立逐像素程序及 compute 用例覆盖。[上游基准及同步实现][mg-driverbench]

| 上游负载 | MobileGlues → gfxstream GLES | MobileGL 自带跨进程 |
| --- | ---: | ---: |
| `mc_state_toggle`，每帧 46 组混合状态切换 | **4.56–5.36** | 10.54–11.88 |
| `scene_mix`，每帧 2,048 次绘制、12 次分块上传及纹理更新 | **63.19–63.80** | 70.27–182.22 |
| `chunk_upload`，每帧 24 次分块上传 | 14.26–17.60 | **10.81–11.71** |

因此，gfxstream 产品路线的性能工作应优先解决多次分块上传，比较每帧提交数、传输字节与等待，按同一顺序和图像结果复核。该 ELF 的 SHA-256 为 `1df69225b102e97e85d87e9076b9fb9b8b5eccb7e489802a10b4b7f0955b814a`。

**MobileGL 的自带跨进程路径已在手机屏幕上验证。** Linux 程序选择 `MOBILEGL_IPC_SURFACE=server`，Android 端通过上游 `mobilegl_server_display_install_android/attach_android` 把真实 SurfaceView 的 ANativeWindow 交给嵌入式 server。640×360、swap interval 1，连续交换 150 帧。客户端每帧没有像素读回。最后对可见 Surface 做一次 32×32 PixelCopy，得到红 512、绿 512、杂色 0，左右采样与预期相符。提交端 p50/p95 为 8.22/11.30 ms。SurfaceFlinger 保留的 127 个有效上屏时间戳给出 126 个相邻间隔，p50/p95 为 8.36/8.69 ms，屏幕周期 8.33 ms。这组数对应简单标记画面。普通 GLX 应用和手机 Surface 的整条显示管线仍须按后文的窗口契约验收。[Android server 模式][mg-android] · [嵌入式显示 API][mg-display]

## 通用桌面 GL 的实现边界

**对应用只提供一组标准 EGL、GLX 和 GL 入口。** 复用 GL4ES 的固定管线模拟和旧 GLSL 处理，复用 MobileGlues 的 Core 调用及 glslang/SPIRV-Cross 着色器转换。真机分别测了这两个前端，产品阶段把它们接入同一套 guest 状态与调度。公开的入口表、每线程 current context、共享组的对象名和删除语义各有一个所有者。按应用请求的 context、着色器版本和真实扩展选择实现。GLVND 按 X screen 选 GLX vendor，简单地把两套 `libGL.so` 并排安装无法实现这个契约。多个 context 的纹理、buffer、program 和 sync 在同一 share group 验证，VAO 等非共享状态留在各自 context。[GL4ES][gl4es] · [MobileGlues 的 EGL 实现][mgl-egl] · [Linux vendor 选择][mg-linux]

- **兼容管线。** GL4ES 负责矩阵栈、立即模式、客户端数组、display list 和旧着色器转换。本机用普通桌面 `glBegin/glVertex2f/glEnd` 绘制红三角，GL4ES 和 VirGL 都读到 RGBA `255,0,0,255`。MobileGL Espryt 读到黑色且 `glGetError()==0`，固定提交的 `glBegin`、`glMatrixMode`、`glGenLists` 都可解析到 stub。MobileGlues 原样编译 GLSL 1.20 也实际报了 `Invalid #version`。这两处需要真正的旧语义实现。[GL4ES 的固定管线][gl4es] · [MobileGL 的旧 API 实现][mg-stubs]
- **Core 管线。** MobileGlues 与 MobileGL 是两个项目。前者直接适配系统 ES 3.x，可复用其 Core 调用映射和着色器转换。固定版的 Linux 库导出 EGL 及 `glXGetProcAddress*`，完整 GLX 窗口、共享语义和桌面扩展由产品驱动补齐。核心热路径继续执行 GLES 批次。后者的 Espryt 可作为高版本着色器、FBO、查询、同步语义的现成参照。Linux 的 MobileGL 单体经 gfxstream 以及 MobileGL 自带 IPC 都运行了 GLSL 430 计算着色器，着色器存储缓冲区（SSBO）的 64 个输出逐字正确，unmap 成功，GL 错误为零。[MobileGlues 项目范围][mg-glues] · [MobileGL 功能与 profile][mg-readme]
- **能力公布。** 分别用 8×8 和零面积 scissor 检查可见与完全裁掉的图元。在这组 `GL_SAMPLES_PASSED` 查询中，GL4ES 返回 0/0，MobileGlues 返回 0/0，MobileGL 两种传输返回 1/0，Mesa VirGL 返回 1024/0。virglrenderer 在缺少精确计数时，把布尔查询的结果乘以默认系数 1024，解释了这里的读数。GL4ES 的此类查询在源码中声明 0 个计数位。依赖可见性时应实现并验证真正的布尔查询，依赖样本数时按格式、采样数和规范允许精度验证计数。同步、MRT、多上下文、depth/stencil 读回和 GLSL 边界也以实际结果为准。错误忽略、忽略 shader 编译失败、仅改版本串均不计入通过。[GL4ES 查询实现][gl4es-queries] · [VirGL 查询转换][vrend-query] · [MobileGlues 未实现入口][mgl-stubs]
- **传输成本。** 用只加计数器的独立构建重放相同 60 帧和末尾图像检查。256 绘制场景中，GL4ES 与 MobileGL 单体经同一个 gfxstream 的 `readFully` 分别是 62 和 63 次，非空 `commitBuffer` 却是 **62 和 14,524 次**，`notifyAvailable` 为 **73 和 50,142 次**。单次大上传的 commit 则为 122 和 123 次。频繁绘制放大了提交和通知次数。计数器记录的是用户态函数调用。保留可延迟的状态变更与批量编码，仅在 GL 规定可见性的边界提交或等待。将整个 Espryt 搬到 guest 再接 gfxstream 已有实测代价。[ASG 实现][asg-io]
- **其他可复用代码。** LTW 的上游目标是 Minecraft 的薄桌面 Core → ES 包装，SimpleFPEWrapper 专做固定管线。可按缺失函数借鉴。Gladio 固定版有跳过 `glFinish` 的选项，同步语义对齐后才可用作性能参照。三者不承担产品传输。物理 GLES 3.2 与此次虚拟 ES 3.1 相差的功能，按 Khronos 接口表贯通 guest encoder、wire、decoder、宿主 dispatch 和 ESSL，再跑 GLES CTS。固定 gfxstream 的版本探测有以 3.1 为上限的路径。改变上报值本身不会增加命令。[LTW][mgl-ltw] · [SimpleFPEWrapper][sfpe] · [Gladio 完成调用][gladio-handler] · [gfxstream 版本选择][gfx-version]

## APK 资源统一挂载到 `/mnt/rosetta`

**每个容器只用一个 Rosetta 系统资源挂载点。** APK 的整个 `assets/uncompressed/` 只读挂到 guest 的 `/mnt/rosetta/`。任意文件都保留相对路径，例如 `assets/uncompressed/xta64/boot` 在 guest 中就是 `/mnt/rosetta/xta64/boot`。runsc 与 engine 使用同一布局。

```text
/mnt/rosetta/                       # APK 的 assets/uncompressed/
├── runtime/
│   ├── lib/                        # 一份 AArch64 glibc、动态加载器及 libgcc_s.so.1
│   ├── licenses/
│   └── SHA256SUMS
├── xta64/
│   ├── boot
│   ├── etc/box64rc
│   ├── licenses/
│   └── SHA256SUMS
├── gfxstream/
│   ├── glibc/
│   │   ├── lib/                    # AArch64 glibc 版图形库
│   │   └── share/vulkan/icd.d/
│   ├── musl/
│   │   ├── lib/                    # 使用 Alpine rootfs 所提供的 musl
│   │   └── share/vulkan/icd.d/
│   ├── licenses/
│   └── SHA256SUMS
└── docker/
    ├── docker-init
    └── licenses/tini
```

**构建与装载使用同一套路径。** Gradle 将原属 xta64 的 glibc、libgcc 和对应许可证移交给 `runtime/`，由 `:core:stageRuntimeAssets` 把各组件产物汇入 `core/assets/files/uncompressed/`。Debug、Release APK 和 standalone 的 Go embed 使用同源文件。APK 中这棵树的文件逐个以 ZIP STORED 保存，执行位沿用树外的 `uncompressed.exec.json`。Android 侧的 Kumquat、renderer 和 Bionic 依赖由 Worker 从宿主原生库装载。[资源汇集][core-build] · [APK 无压缩配置][app-build] · [资源 FD 契约][runtime-assets]

| 使用者 | guest 中的装载契约 |
| --- | --- |
| xta64 | x86_64 的 binfmt 解释器指向 `/mnt/rosetta/xta64/boot`，`BOX64_RCFILE` 指向 `/mnt/rosetta/xta64/etc/box64rc`。`boot` 的 ELF `PT_INTERP` 写为 `/mnt/rosetta/runtime/lib/ld-linux-aarch64.so.1`，`DT_RPATH` 写为 `/mnt/rosetta/runtime/lib`，使空环境重新 `execve` 时也能装入公共运行库。[binfmt 装配][x64-binfmt] · [ELF 装载路径生成][x64-build-elf] · [链接参数][x64-link] |
| GL / EGL / GLES | 两份 AArch64 guest 客户端向同一个 Android renderer 提交命令。原生 glibc 程序和 xta64 的 x86_64 包装入口共用 `gfxstream/glibc/lib/`。原生 Alpine 程序使用 `gfxstream/musl/lib/`，musl 本体由镜像提供。两个目录都按 SONAME 交付图形入口和编码器，私有依赖以 `DT_RUNPATH=$ORIGIN` 从同目录解析。[xta64 包装库装载][xta64] |
| Vulkan | 每份客户端的 `share/vulkan/icd.d/` 存放对应 ICD JSON。`VK_DRIVER_FILES` 指向选定清单，清单中的 `library_path` 指向同一变体的驱动，例如 `/mnt/rosetta/gfxstream/glibc/lib/libvulkan_gfxstream.so`。xta64 的包装入口使用 glibc 目录中的 AArch64 `libvulkan.so.1`。[Vulkan 驱动发现][vk-loader] |

**Sentry 直接绑定资源根。** 源命名空间的 `<dataDir>/assets` 已由 decorfs 提供。容器装配时，对 `/mnt/rosetta` 调用一次 `ensureMountTarget`，再以整个 `r.decorfs.ResourcePath()` 为源调用一次只读 `bindResource`。OCI 冲突检查改为保护 `/mnt/rosetta` 及其父、子路径，`/mnt/data` 等兄弟路径可正常挂载。无可写层的 overlay 镜像预置 `/mnt/rosetta`。新增打包文件随资源根自动可见。Docker 启用 `--init` 时仍从同一源文件单独只读绑定到标准入口 `/sbin/docker-init`。图形会话的 socket 单独由 OCI bind 提供。[现行系统挂载入口][system-runtime] · [只读资源绑定][resource-bind] · [docker-init 源路径][docker-init-source]

## 本工程已经具备的条件

工程源码核对至 Rosetta `1740487a5da1bc055d9799cda348055f02914f80`，gVisor 子模块为 `9592a4c0c311e8ae03704ea6be827cfddfcd941a`。APK 使用普通应用 UID，宿主 ABI 为 `arm64-v8a`，minSdk 26，compileSdk/targetSdk 37，NDK `30.0.16248370`。当前执行框架要求 4 KiB 系统页。符合 GLES 门槛的 16 KiB 页设备、仅支持 32 位应用的旧机都先受执行框架限制。[构建配置][gradle] · [应用 ABI][app-build] · [运行限制][architecture]

| 边界 | 当前代码的实际行为 | 对图形实现的影响 |
| --- | --- | --- |
| OCI rootfs 和 bind | `SourcesForSpec` 把 `dev.gvisor.flag.host-uds` 交给 decorfs。允许 `open` 时可挂目录或已有的宿主 socket。engine 创建 task 时缺省设为 `open`，调用方给出的注解优先。直接 runsc 的 bundle 应显式填写 | 由调用方先创建监听端点，再通过 OCI bind 暴露。该注解作用于本次 rootfs 和 binds，须考虑其中其余可见 socket。[rootfs 装配][rootfs-code] · [bind 类型][mount] · [engine 缺省值][engine] |
| guest 连接宿主 | decorfs 的 `BoundEndpointAt → newSender → NewSCMSender` 打开路径型宿主 UNIX 域套接字（UDS），支持 `SOCK_STREAM` 和 `SOCK_SEQPACKET`。guest 抽象 socket 名没有对应的 decorfs 路径 | vtest 用流式 socket，Kumquat 用有消息边界的 socket。无需为二者发明设备节点、网络转发或专用 RPC。[decorfs socket][decor-socket] · [现有 UDS 测试][decor-test] |
| 宿主向 guest 传 FD | `HostSender.Recv → getSCMRights → fdsToHostFiles → host.NewFD` 经启动时创建的 `HostMount` 导入。普通文件可 mmap，host eventfd 有专用导入分支。导入失败可能只返回前面成功的 FD 并标为截断 | 接收方核对 `MSG_CTRUNC`、FD 数和用途。成功收包、成功 mmap、GPU 正确可见是三项独立观察。[启动][filesystems] · [收取 rights][socket-sys] · [宿主 FD 类型][host-file] |
| guest 向宿主传 FD | `SCMSender` 嵌入 `HostSender`。其 `Send` 遇到非空 rights 返回 `ErrInvalidEndpointState`，对 guest 是 `EINVAL`。内部 `EventFileDescription.HostFD()` 可生成保留计数的宿主 eventfd | 现成 Kumquat 的 transfer 路径会命中这一限制。guest 内部两个进程互传 FD 与穿过宿主 socket 是两条路径。[发送实现][host-socket] · [errno][errno] · [eventfd][eventfd] |
| Sentry 到 executor 的映射 | `subprocess.MapFile` 取 `DataFD`、用 `MAP_SHARED\|MAP_FIXED`。hosted 分支经 `PrepareMapping` 向 executor 交付本地 FD，再执行 mmap | 已有机制适用于普通 memfd。映射控制 D-Bus 只处理 Sentry 与 executor 的 FD 身份。图形提交、完成通知走各自的协议。[MapFile][mapfile] · [hosted 映射][hosted-map] |
| 程序装载 | AArch64 Linux ELF 由 Sentry 装载、shim 执行。x86_64 ELF 经 xta64/Box64 装载，wrapped A64 库仍在 guest 执行 | 先做 AArch64 Linux 驱动。x64 另验实际选中的 libGL、Vulkan loader、ICD 和回调 ABI，覆盖 `execve` 后重新装载。APK 里的 Bionic 驱动由宿主 renderer 打开。[rootfs 契约][rootfs] · [xta64 装载][xta64] |

直接 bind 宿主 `/dev/kgsl-3d0` 或 DRM render node 会在挂载时失败。decorfs 的 bind 源类型检查会拒绝字符设备，Sentry 也没有注册相应 GPU 设备及其 ioctl/mmap 语义。上游 nvproxy 实现的是 NVIDIA 驱动 ABI，复用不到 Adreno/Mali 的厂商协议。现有 `ISentry.connect` 代理 TCP/UDP，`SharedByteStream` 交付顺序输出。图形数据面复用 decorfs 的路径型 UDS。[挂载检查][mount] · [设备注册][filesystems] · [gVisor GPU 代理][nvproxy] · [网络连接][net-connect] · [顺序字节流][byte-stream]

### 宿主 GPU 与 Vulkan 扩展

Redmi 22101317C，API 34，4 KiB 页。SurfaceFlinger 报告 EGL 1.5、Adreno 619、GLES 3.2，驱动 `V@0530.0 / c263890aed`。应用 UID 下的原生 GLES 程序也取得了这个 GPU 与版本。系统 EGL 有 `EGL_KHR_gl_texture_2D_image`、`EGL_KHR_surfaceless_context`、`EGL_ANDROID_native_fence_sync`。`cmd gpu vkjson` 枚举到的 Vulkan **物理设备**版本为 1.1.128。

| 这台 Redmi 的系统驱动报告 | 对选型的决定 |
| --- | --- |
| 有 `VK_ANDROID_external_memory_android_hardware_buffer`、`VK_KHR_external_memory_fd`、`VK_KHR_external_fence_fd`、`VK_EXT_queue_family_foreign`。缺 `VK_EXT_external_memory_dma_buf` 和 `VK_EXT_image_drm_format_modifier` | 原厂驱动缺少 Mesa Venus 在 Android 上列出的两项必要扩展，排除这台机的 Venus 原样路线。其他机型须重新枚举。Venus 自身还对 `vkMapMemory` 所导出的内存作了额外假设。[Venus 要求][venus] |
| `logicOp = false`，缺 `VK_KHR_maintenance5`、`VK_EXT_custom_border_color`、`VK_EXT_provoking_vertex` | 与所选版 Zink 的桌面 GL 2.1 要求已有差距。通用 GL 直接以系统 GLES 为后端。Zink 只用于已有合格 Vulkan ICD 的专项对照。[同版 Zink 要求][zink] |

### VirGL 对照组的正确性

2026-11-26，使用上面的 Redmi、已安装的 debug APK（SHA-256 `ce78fe316a3d04a3349185a2efc69b1455b3740ea8111ccdab65f2fe2ba7a9d3`），经 `runsc run --bundle` 启动真实容器。rootfs 使用 Alpine 3.22 官方 aarch64 包 `mesa-egl`、`mesa-gl`、`mesa-dri-gallium` 25.1.9-r0 和 `mesa-utils` 9.0.0-r6。宿主 renderer 以同应用调试 UID 的 `run-as` 进程运行。Sentry 和 executor 走已安装 APK 的 Worker 路径。[Alpine 构建选项][alpine-mesa] · [项目 runsc 入口][runsc-guide]

| 同一 APK、rootfs、桌面 GL 程序和系统驱动 | 实际结果 |
| --- | --- |
| virglrenderer 1.3.0，采用 Termux 的无 GBM、NDK 编译与平台头处理补丁（0001、0002、0009） | GL 2.1 context 和绿色清屏均成功。首次 `DRAW_VBO` 时宿主链接片元输出 `fsout_c1` 失败，vtest 断开，应用退出 134 |
| 只增加 Termux 0006，关闭 renderer 的双源混合能力（dual-source blending） | 同一个 EGL pbuffer 内，绿色清屏和红色 GLSL 1.20 三角形各 **256/256 像素正确**。发行版原始 `eglinfo -B -p surfaceless` 正常退出，报告 EGL 1.5、桌面兼容 profile 2.1、GLSL 1.20、`virgl (Adreno (TM) 619)`。另列 GLES 3.2。[补丁及其能力影响][dual-src] |

桌面绘制 ELF 的 SHA-256 为 `a43e8b1fe427079271a9ec19af0f5918f4bf67fe8bacd2d2eb2ca4b94c6f03ea`，通过的 host vtest 服务为 `261983e455c91e696155f7cbe6349721bb38575e4a2655ad3481997194900850`。0006 会减少可暴露的功能。依赖双源混合的程序须另验。

复核时由宿主服务在应用私有目录监听。OCI 配置设 `"dev.gvisor.flag.host-uds": "open"`，将该目录只读 bind 到 `/run/graphics`。guest 进程使用以下配置。该 Mesa 构建通过软件窗口系统入口选择 `virpipe`，真实执行方记录在 GL renderer 字符串和宿主 caps 中。

```sh
EGL_PLATFORM=surfaceless LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=virpipe \
  VTEST_SOCKET_NAME=/run/graphics/vtest eglinfo -B -p surfaceless
```

对照组以 `-Dplatforms=egl -Dvenus=false` 构建，vtest 以 `--use-egl-surfaceless --use-gles` 打开系统 GLES。这样可在同一硬件上比较 GL 的三种传输。验收无可用硬件 Vulkan 的机型另列于文末。

### systrap 的协议与共享页验证

在同一台 Redmi 上，用 Rosetta `2603d00cd13c3a6550ed36d1a4a49b01257bc751` 的 Sentry、decorfs 和独立 shim Hosted 执行器装载一个普通 AArch64 Linux ELF。宿主使用 virglrenderer 1.3.0、静态 libepoxy 1.5.10 和 NDK API 26，Meson release 构建选用 EGL、关闭 Venus，采用 Termux 的 0001、0002、0009 三个补丁。Android 端经调试包的 `run-as` 在本次私有缓存目录启动。直接在 ADB shell 的 `/data/local/tmp` 创建路径型 socket 会被这台手机的 SELinux 拒绝，应用私有目录实测可行。[打包源码与补丁][termux-tree]

| 实验 | 观察值 | 已解决的问题 |
| --- | --- | --- |
| 原生客户端与 Linux guest 分别连接同一构建的 vtest server | 两次都协商协议 v3，VirGL caps 返回 `Adreno (TM) 619` | 渲染命令由这台手机的硬件 GLES 后端执行 |
| guest 用 OCI `host-uds=open` 连接只读 bind 目录中的 stream socket | `RESOURCE_CREATE2` 返回 1,024 字节的普通 memfd。guest 通过 `SCM_RIGHTS` 收到，映射后关闭 FD。两次 `SUBMIT_CMD → TRANSFER_GET2 → RESOURCE_BUSY_WAIT` 后，16×16 RGBA8 的绿、红两帧各 256/256 像素吻合 | 这条常用资源路径已走过真实 Linux 系统调用、Sentry 和独立 executor 的映射，关闭 FD 后数据仍可见 |
| 同一 guest 连接另一个 `SOCK_SEQPACKET` 端点，然后发送 eventfd | 普通 `ping/pong` 成功。带一个 eventfd 的 `sendmsg(SCM_RIGHTS)` 返回 `EINVAL` | 反向 FD 是已复现的阻塞，路径、socket 类型和普通双向消息可用 |

这组实验使用直接提交 VirGL 命令的诊断客户端。guest ELF 的 SHA-256 为 `ed03ea5e764e1b16ee6e6b4d7435556dec32e8d548364d9c097cb0c111351596`，vtest 服务为 `301f5c8c2a32282dc51a6b0835ac1fc8a962ff18f82171f5d2ce24e9ad8b9eda`。读回用于逐像素验算。呈现和帧时间另验。

## Vulkan 的三个先决条件

### 一、分别产出 Android renderer 和 Linux ICD

固定 gfxstream 提交的 Android ARM64 CI 已成功构建 `//host:gfxstream_backend_static` 和 `//host:gfxstream_backend`，该作业关闭运行测试。其 Bazel native-window 在 Android 选中 stub。Soong 的 `native_sub_window_android.cpp` 能持有并释放传入的 `ANativeWindow`，但 `moveSubWindow` 不调整尺寸。接入时要实测尺寸变化、Surface 重建和进程退出。[上游 CI 结果][ci-job] · [作业定义][ci-config] · [Bazel 窗口选择][gfx-window] · [Android 实现][gfx-android-window]

Kumquat 是单独构建的 Rust 服务。固定版在项目 Rust 1.100.0 下执行 `cargo check -p kumquat_virtio --target aarch64-linux-android --features gfxstream` 时，Cargo 缺少 Android 平台注入的 `libnativewindow_rs`，`nativewindow::{AhbInfo, HardwareBuffer}` 出现两个 `E0432`。本次 release 图形包已链接并在 Android 上运行 GLES-only 的 Kumquat，该构建遇到 AHB 导出会返回错误。Vulkan 产品构建必须用公开 NDK 实现真实 AHB 分支，核查动态依赖、API 26 符号以及 Worker 内加载。[Rust 引用][ruta-gfx] · [Cargo 清单][ruta-cargo] · [Android 平台依赖][ruta-deps]

guest 应构建 **Linux** Mesa `-Dvulkan-drivers=gfxstream -Dvirtgpu_kumquat=true`，得到 `libvulkan_gfxstream.so` 和生成的 `gfxstream_vk_icd.*.json`。从 `/mnt/rosetta/gfxstream/<libc>/share/vulkan/icd.d/` 选取对应清单，将完整文件路径赋给 `VK_DRIVER_FILES`，并设 `VIRTGPU_KUMQUAT=1`。用发行版 loader 跑 `vulkaninfo --summary` 并记录实际装载库。Mesa 未启用 Kumquat 时会编入 stub。gfxstream 端到端测试则直接打开 `vulkan.ranchu.so` 调用 `vk_icdGetInstanceProcAddr`。首个应用必须走前一种入口。[Mesa ICD 构建][mesa-icd] · [Kumquat 构建选择][mesa-kum-build] · [测试装载方式][gfx-e2e]

### 二、按真实方向验证协议

gfxstream 固定 AOSP Mesa `6e4a7708` 和 Rutabaga `9f22cc99`。实际 Bazel 目标从 AOSP Mesa 的 `magma_gpu_rs` 编译客户端。两份 `virtgpu_kumquat_impl.rs` 的 SHA-256 都是 `e58f0156442f2e36241d10cc123a3e7400dfe7df3b98b91fb003aaa1d2e77801`。下表按这份客户端和匹配 server 编制。[固定依赖][mesa-pin] · [构建图][mesa-bazel] · [实际客户端][kum-client] · [固定 server][kum-server]

| 操作 | 消息与资源 | 本项目处理 |
| --- | --- | --- |
| 建连、上下文、能力集合（capset） | Linux 客户端以 `SOCK_SEQPACKET` 连接，默认 guest 路径为 `/tmp/kumquat-gpu-0`（默认 descriptor）。server 可指定自己的宿主路径 | 在 OCI 中将已有 socket 挂到匹配目的地。若另挂了 `/tmp`，先挂父目录，再挂 socket。裸 socket bind 固定 inode，服务重建后重建挂载或改用固定目录挂载。[客户端路径][kum-path] · [Kumquat 管道][kum-tube] |
| Linux Vulkan 的命令环 | 标准 Linux 构建的 render-control stub 选择 virtio address-space stream（ASG）。它创建可映射的 `HOST3D`、`blobId=0` 环，提交创建命令，等待后映射。server 开启 external blob 时，gfxstream 对这个 ID 使用共享内存 | 先单验建环、命令往返和关闭。普通环只证明命令存储可用。[Linux 传输选择][transport-default] · [创建 ASG][asg] · [host blob 分支][ring-resource] |
| `transfer_to_host` / `transfer_from_host` | 上游在 guest 分配 eventfd，向 host 发送 signaler 时遇到 `EINVAL` | 已在用户态两端验证反转分配方向。server 分配 eventfd，先把 waiter 交给 guest，在原协议的完成点才 signal，guest 仍按原顺序等待。GLES 路线用这一实现完成绘制、读回和退出。Vulkan 的原生 GPU fence 与设备丢失还须分别验证。[transfer 实现][kum-client] · [Linux eventfd][kum-event] · [pipe 调用点][virt-pipe] |
| 提交 fence、销毁和断线 | client 限制同次隐式与显式等待的组合以及多对象隐式 fence。server 可返回完成句柄，资源解除关联时释放引用 | 分别验证已宣告的同步能力、阻塞时对端退出、最后一个 FD/映射释放。eventfd 表示协议完成。需要 GPU 原生等待时使用有相应语义的 fence。[提交与释放][kum-client] · [native fence 规范][egl-fence] |

### 三、证明 guest 可见内存的语义

Android host 在未指定模式时，gfxstream 的外部内存候选只有 `AndroidAHB`。若 `export_blob` 返回 AHardwareBuffer（AHB），Rutabaga 把它表示成多个 FD 和元数据组成的 `AhbInfo`。Kumquat 的 `ResourceCreateBlob` 会将其转成普通 `MagmaGpuHandle`，该转换对 `AhbInfo` 返回 `InvalidMagmaHandle`。这是具体的类型不匹配，只在产物实际导出 AHB 的分支触发。[Android 默认模式][external-mem] · [AHB 导出][ruta-gfx] · [类型转换][ruta-handle] · [server 调用点][kum-server]

guest 的 `VirtGpuKumquatResource::createMapping` 对带有效 Vulkan 标识的分支调用 `GfxStreamVulkanMapper`。它在客户端装载 Vulkan，按 device UUID 和 driver UUID 找设备，再导入外部内存并映射。容器内只有虚拟 ICD 时，那里没有匹配的 Android 原生驱动。其余普通句柄走文件映射。产品让 Android renderer 持有原生驱动、分配和 fence。显示图像留在宿主，guest 通过会话资源 ID 引用。需要 CPU 映射的 buffer 按下述实测边界处理。[guest 映射选择][kum-map] · [UUID 与导入][vk-mapper] · [Android AHB 契约][ahb]

| 必测对象 | 能决定是否继续的结果 |
| --- | --- |
| 普通 memfd、命令环 | 双方写入不同图样并读到对方修改。关闭原 FD 后已有映射仍有效。跨边界通知使用 socket 或受支持的 eventfd，guest futex 与 Android futex 各有等待队列。[guest futex][futex] |
| 真实 `VkDeviceMemory` | 枚举 guest 实际 memory types。持久映射 buffer 上 CPU 写 → GPU 运算 → fence → CPU 校验。coherent 类型无需额外 flush，对暴露的非 coherent 类型按 `nonCoherentAtomSize` 做 flush/invalidate 与子范围校验。保留 device-local 资源和独立上传/读回。仅复制提交瞬间的数据会破坏部分持久映射用法。[Vulkan 同步契约][vk-sync] |
| 共享图像、DMA-BUF、AHB 与 sync_file | 记录谁分配、格式/usage、导出句柄类型、FD 数、所有权转移、谁等待和何时可复用。host 的普通文件 mmap 要求 `S_IFREG`。此类型检查不会实现驱动 ioctl、cache 同步或多平面布局。AHB 用公开 EGL/VK 互操作，按扩展的所有权规则管理 fence。GL/VK 互操作单独验收。[host mmap][host-file] · [AHB][ahb] · [原生 fence][egl-fence] |

若目标机找不到满足 Vulkan 必需内存性质的实现，该设备只发布已经验收的 GL 能力。Zink 的对照须在最终 guest ICD 上运行同版 `zink_check_requirements` 并验证相应 GL profile。

**同机 Vulkan 缓冲区实测（2026-11-27）。** 在应用调试 UID 上，使用 Android 公开 Vulkan/NDK API，对 4 KiB、用途为 transfer source/destination 的 buffer 查询外部属性。`OPAQUE_FD` 报告可导入、可导出且仅限专用分配。实际用 host-visible/coherent 的类型 4 分配并导出。GPU 填充后，经屏障、fence 和 `vkMapMemory` 读回 **1,024/1,024** 个 32 位字正确。所得 FD 的 `st_mode` 为 `0600`，`S_IFMT` 为 0，大小为 12,288 字节，走不通 gVisor 现有的普通文件 mmap 路径。这里验证了 Vulkan 映射。原始 FD 对应的 Linux mmap 没有参与该校验。[Vulkan 外部句柄契约][vk-handle] · [host 文件类型检查][host-file]

**AHB 已经完成 CPU → Vulkan GPU → CPU 实测。** 通过公开 NDK 创建 4 KiB 的 `AHARDWAREBUFFER_FORMAT_BLOB`，CPU 写前 2 KiB，将它导入成独占分配的 Vulkan buffer。经 foreign queue 的 acquire/release、`vkCmdCopyBuffer` 和 fence，CPU 用 `AHardwareBuffer_lock` 读后半段 **512/512** 个字正确。在同一设备的类型 4（device-local、host-visible、host-coherent）上，`vkMapMemory` 也读到 **512/512**。类型 3（device-local）单独通过 AHB lock 校验。这是系统 Vulkan 分配与 GPU 的闭环。[Android AHB 规范][ahb-spec] · [公开 NDK 接口][ahb]

**阻塞已经定位到 guest 接收分配这一步。** `AHardwareBuffer_sendHandleToUnixSocket` 在这台机发出两个 dma-buf，大小分别为 4,096 和 32,768 字节，宿主 `st_mode=0600`、类型位为 0。宿主原始 mmap 均成功，在前者读到写入图样。将两只 FD 各随一条消息发给已安装 Rosetta debug APK 里普通 Linux 客户端，guest 两次都收到 `MSG_CTRUNC`，两次可用 `SCM_RIGHTS` 描述符均为零。APK SHA-256 为 `c1fee0f2570e51c4b78e27d55e0889f30948ecc105b5899c8b1668c35bc8ae9d`。导入在 guest 调用 mmap 之前失败。AHB 的厂商句柄布局保持不透明，产品通过公开接口和经验证的分配契约管理 backing。[rights 导入][socket-sys] · [host 文件类型限制][host-file] · [AHB 契约][ahb-spec]

**Vulkan 首项实施工作是让 guest 映射同一分配。** 保留 Android 持有的 AHB、真实 GPU fence 与缓存可见性，CPU 持久映射的内存必须符合所公布的 coherent 属性。该机缺 `VK_EXT_external_memory_host`，有 2 个堆、6 种内存，而固定 gfxstream 的 `HostAllocation` 要求单堆、单类型。如果需要扩展 Sentry 的通用 GPU backing 映射，按工程架构规则单独提交依据和方案审议。通过 guest 写 → GPU 读写 → guest 读的闭环后才声明 guest Vulkan 可用。[gfxstream 内存模式条件][external-mem] · [现有映射入口][hosted-map]

## 容器、窗口和 Android 进程

```mermaid
flowchart LR
    A["Linux 应用 · AArch64 / x86_64"] --> L["GLX / EGL · 桌面 GL 转 GLES"]
    A --> E["原生 Linux GLES"]
    A --> V["Linux Vulkan loader / gfxstream ICD"]
    L --> G["gfxstream GLES encoder"]
    E --> G
    G --> S["共享环与 Kumquat 路径型 socket"]
    V --> S
    S --> R["Android renderer Worker · 系统 EGL/GLES 或 Vulkan"]
    A --> W["X11 / Wayland 窗口系统"]
    W -->|"drawable、尺寸、可见区域与交换"| R
    UI["App SurfaceView"] -->|"Surface 及其代次"| R
    R -->|"GPU 呈现与 fence"| D["Android BufferQueue / 屏幕"]
```

| 责任方 | 产品接口与生命周期 |
| --- | --- |
| 调用方 / App | 提供应用 rootfs、窗口系统、输入及渲染 socket 的 OCI bind，为图形会话选择与加载方 libc 匹配的驱动入口。在有图形需求时经现有 `ISupervisor.spawn` 建一个具名 renderer Worker，容器关闭时释放。上游插件的 Activity、FGS 和网络 broker 都由本工程现有的 App/Worker 职责承接。[Worker 接口][workers] · [Supervisor AIDL][supervisor] |
| guest GL / WSI | 标准 GLX drawable、EGLSurface 或 Vulkan swapchain 与宿主可显示资源绑定。GL 沿用 gfxstream 的 color-buffer ID、窗口 surface 和 flush，Vulkan 遵循 ICD 的 acquire/present 语义。两者均传资源标识、尺寸、代次与完成顺序。Linux 的 XID 或 `wl_surface` 由窗口系统解释。上游 guest EGL 的 Android native window/gralloc 只适用于相应 ABI。GL4ES 的 XPutImage 只用于研究对照。[guest EGL 与 color buffer][gfx-egl] · [Linux Vulkan WSI][mesa-wsi] |
| renderer / presenter | 同一 Worker 按客户端隔离 context、资源 ID 和引用。保持 Android 设备内存和显示图像所有权。App 在角色接口上交付、替换或撤回 Java `Surface`。renderer 取得 `ANativeWindow`，API 26 起用 EGL window surface 或 Vulkan Android surface 呈现。允许由 GPU 完成一次格式转换或合成。Binder 只运送低频窗口控制。[宿主 FrameBuffer][gfx-fb] · [Android window API][native-window] |
| Sentry / executor | Sentry 只读挂载整个资源根，guest 通过标准 ELF 路径装载图形库，decorfs 按路径提供 UDS。executor 沿用现有映射机制。Supervisor 只管理进程树。x86_64 单独核对 xta64 所装载的库、GL/VK 函数指针、回调、TLS、结构体及对象句柄宽度。[装载契约][xta64] · [映射职责][mapping] |

每个 drawable 区分应用提交、GPU 完成、消费者释放三个时点。按 acquire/release fence 归还 buffer，窗口销毁回调返回前停止向旧 Surface 提交。resize、后台恢复或设备丢失时按 EGL、GLX 或 Vulkan 契约向调用方报告。X11 与 Wayland 都验多窗口、遮挡、输入、重绘、共享 context 和进程退出。API 29 以上采用 `ASurfaceControl` 时单验该路径。对 Vulkan 的 XCB/Wayland WSI，要实际 acquire/present 并检查可见帧。[Surface 生命周期][surface] · [SurfaceControl][surface-control] · [GPU fence][egl-fence]

外部 GPU 状态决定 checkpoint 语义。现有 `SCMSender.beforeSave` 会切断宿主连接，普通宿主 FD 的缺省导入未设 `Savable`。产品在有活动图形会话时于保存开始前拒绝 checkpoint，拒绝和 `--leave-running` 都须保持正在绘制的进程可用。销毁会话后遵循现有保存契约，runsc 与 engine 两种入口都要覆盖。[checkpoint 契约][checkpoint] · [socket 保存钩子][host-socket] · [宿主 inode 保存][host-save]

## 实施与发布验收

| 工作 | 完成条件 |
| --- | --- |
| 客户端与宿主打包 | 固定 gfxstream、AOSP guest、Kumquat、GL4ES 和 MobileGlues 的版本、源码差异与产物指纹。GL4ES 主库使用 MIT，MobileGlues 主库使用 LGPL-2.1，各依赖分别保留来源。普通 Worker 探测实际 GLES context ≥ 3.2、驱动和扩展。关闭 Vulkan、ANGLE 与软件渲染后，合格手机仍须通过 GL 测试。[GL4ES 许可证][gl4es-license] · [MobileGlues 许可证][mgl-license] |
| guest 资源根 | 核对最终 APK 的 `assets/uncompressed/` 文件均为 STORED。分别从 runsc 和 engine 启动，在 guest 的 `/proc/self/mountinfo` 中确认 Rosetta 在 `/mnt` 下只有一条系统资源挂载，目标为 `/mnt/rosetta`、标志为只读。按相对路径比对 APK 和 guest 的文件摘要，抽查 glibc、`xta64/boot`、图形驱动与 `docker/docker-init` 在源命名空间及 guest 中的设备号和 inode 相同，写入返回 `EROFS`。standalone 另验同源 embed。[现有资源挂载验收][resource-mount-tests] |
| 装载路径 | 用 `readelf -lW` 和 `readelf -dW` 核对 `boot` 的解释器与 RPATH，实际运行 x86_64 ELF 并覆盖空环境重新 exec。分别用 glibc 和 Alpine rootfs 启动未修改的 GL 程序，在有硬件 Vulkan 的设备运行 `vulkaninfo`，核对实际装入的产品驱动来自 `/mnt/rosetta/gfxstream/` 下对应的 libc 目录 |
| 一套完整的桌面 GL 驱动 | 保持旧 GLX/EGL context、显式 Core context、profile/version 协商、动态符号及指向当前 context 的 dispatch。按 GL 2.1 兼容、Core 3.3/4.3 和实际扩展跑适用的 Khronos CTS 与 Mesa Piglit。覆盖固定管线、着色器转换、遮挡、同步、共享对象、持久映射与多线程。每项核对像素、数值或规定错误。补齐未满足的必需语义后才能声明整版支持。[Khronos CTS][cts] · [Mesa Piglit][piglit] |
| gfxstream GPU 呈现 | 在未修改的 X11/GLX、EGL/Wayland 应用及 Vulkan WSI 程序中验证真实 Android 屏幕。用颜色、序号和 PixelCopy 作独立抽查，结合 API/资源跟踪核实正常帧的整帧 GPU→CPU→GPU 搬运为零。比较上文 MobileGL 的实屏路径，覆盖前后台、旋转、重建、双客户端及 renderer 崩溃时阻塞线程退出 |
| 硬件 Vulkan | 在 Android 服务中解决 AHB 构建和句柄传递。普通 Linux loader 枚举正确 GPU，`vkMapMemory` 跨 CPU/GPU 可见性和同步闭环通过。先验 compute/transfer，再用未改动的 `vkcube` 跑 swapchain、fence 与重建。发布与否由这三个 Vulkan 条件决定，GL 独立发布 |
| 整程序与真机矩阵 | 固定版本的 GLX `glmark2`、使用兼容管线的桌面应用、现代工作站负载和 Vulkan 应用都通过。现代工作负载采用 Blender 4.x 的固定场景，实际打开、旋转、拾取和重绘，并对照该版本要求的 GPU 扩展。覆盖 AArch64、x86_64、Adreno、Mali，以及一台真实无可用硬件 Vulkan 的 GLES 3.2 设备。已有 ARM64 gVisor、x64 Box64 验收仍按原要求执行。[Blender GPU 要求][blender] · [既有设备验收][validation] |

正式设备验收统一从 `./gradlew device` 接入。以同一 release APK、多核、同分辨率/画质、相同同步语义、刷新率和稳态温度，依次测原生 Android 等价负载、同一转译器的原生执行，以及 Linux AArch64/x64 的完整程序。记录帧时间 p50/p95/p99、真实上屏掉帧、CPU/GPU 时间、上传/读回量、内存与 FD。普通程序有图像错误、未实现的必需调用或持续性能回退时，修对应前端、传输或呈现层。产品架构固定，机型与 API 的支持声明以通过的实测范围为准。[性能标准][perf]

[gradle]: ../../gradle.properties
[app-build]: ../../app/build.gradle.kts
[core-build]: ../../core/build.gradle.kts
[runtime-assets]: ../runtime/assets.md
[system-runtime]: ../../core/pkg/sentry/boot/system_runtime_arm64.go
[x64-binfmt]: ../../core/pkg/sentry/boot/system_formats_arm64.go
[x64-build-elf]: ../../xta64/tools/xta64-build/src/main.rs
[x64-link]: ../../xta64/build_script/box64.rs
[docker-init-source]: ../../core/pkg/engine/engine.go
[resource-bind]: ../../core/pkg/sentry/boot/mounts.go
[resource-mount-tests]: ../../core/pkg/sentry/boot/system_runtime_arm64_test.go
[vk-loader]: https://github.com/KhronosGroup/Vulkan-Loader/blob/main/docs/LoaderDriverInterface.md
[architecture]: ../architecture/overview.md
[rootfs-code]: ../../core/pkg/sentry/boot/rootfs.go
[mount]: ../../core/pkg/sentry/fsimpl/decorfs/mount.go
[engine]: ../../core/pkg/engine/runtime.go
[decor-socket]: ../../core/pkg/sentry/fsimpl/decorfs/vfs_socket.go
[decor-test]: ../../core/pkg/sentry/boot/decorfs_test.go
[filesystems]: ../../core/pkg/sentry/boot/filesystems.go
[socket-sys]: ../../third_party/gvisor/pkg/sentry/syscalls/linux/sys_socket.go
[host-file]: ../../third_party/gvisor/pkg/sentry/fsimpl/host/host.go
[host-socket]: ../../third_party/gvisor/pkg/sentry/socket/unix/transport/host.go
[errno]: ../../third_party/gvisor/pkg/syserr/netstack.go
[eventfd]: ../../third_party/gvisor/pkg/sentry/fsimpl/eventfd/eventfd.go
[mapfile]: ../../core/pkg/sentry/platform/systrap/subprocess.go
[hosted-map]: ../../core/pkg/sentry/platform/systrap/stubhost_arm64.go
[rootfs]: ../runtime/rootfs.md
[xta64]: ../x64/box64.md
[venus]: https://docs.mesa3d.org/drivers/venus.html
[zink]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/docs/drivers/zink.rst
[vtest-client]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gallium/winsys/virgl/vtest/virgl_vtest_socket.c
[vtest-winsys]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gallium/winsys/virgl/vtest/virgl_vtest_winsys.c
[vtest-server]: https://gitlab.freedesktop.org/virgl/virglrenderer/-/blob/virglrenderer-1.3.0/vtest/vtest_renderer.c
[termux-tree]: https://github.com/termux/termux-packages/tree/d5ea51b1d85f1073192fb4b7d927476c063e29fd/packages/virglrenderer-android
[gl4es]: https://github.com/ptitSeb/gl4es/blob/8b1a3da5d2331d0f88b70be25963182d46eed857/README.md
[gfx-gltest]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/tests/end2end/gfxstream_end2end_gl_tests.cpp
[gfx-egl]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/guest/egl/egl.cpp
[ci-job]: https://github.com/google/gfxstream/actions/runs/44638808969/job/135964191897
[ci-config]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/.github/workflows/presubmit.yaml
[gfx-window]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/native_window/BUILD.bazel
[gfx-android-window]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/native_window/native_sub_window_android.cpp
[ruta-gfx]: https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/src/gfxstream.rs
[ruta-cargo]: https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/Cargo.toml
[ruta-deps]: https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/hermetic/android/dependencies.toml
[mesa-icd]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/vulkan/meson.build
[mesa-kum-build]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/platform/kumquat/meson.build
[gfx-e2e]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/tests/end2end/gfxstream_end2end_tests.cpp
[mesa-pin]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/third_party/mesa/mesa.MODULE.bazel
[mesa-bazel]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/third_party/mesa/BUILD.mesa.bazel
[kum-client]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/virtio/magma-gpu-rs/lib/virtgpu_kumquat/virtgpu_kumquat_impl.rs
[kum-server]: https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/kumquat/server/src/kumquat_gpu/mod.rs
[kum-path]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/platform/kumquat/VirtGpuKumquatDevice.cpp
[kum-tube]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/virtio/magma-gpu-rs/lib/util/sys/linux/tube.rs
[transport-default]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/vulkan/stubs/GfxStreamRenderControl.cpp
[asg]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/GoldfishAddressSpace/VirtioGpuAddressSpaceStream.cpp
[ring-resource]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/virtio_gpu_resource.cpp
[kum-event]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/virtio/magma-gpu-rs/lib/util/sys/linux/event.rs
[virt-pipe]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/connection-manager/VirtioGpuPipeStream.cpp
[egl-fence]: https://registry.khronos.org/EGL/extensions/ANDROID/EGL_ANDROID_native_fence_sync.txt
[external-mem]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/vulkan/external_memory.cpp
[ruta-handle]: https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/src/handle.rs
[kum-map]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/platform/kumquat/VirtGpuKumquatBlob.cpp
[vk-mapper]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/platform/kumquat/vulkan-mapper/GfxStreamVulkanMapper.cpp
[ahb]: https://developer.android.com/ndk/reference/group/a-hardware-buffer
[futex]: ../../third_party/gvisor/pkg/sentry/syscalls/linux/sys_futex.go
[vk-sync]: https://docs.vulkan.org/spec/latest/chapters/synchronization.html
[mesa-wsi]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/vulkan/gfxstream_vk_wsi.cpp
[workers]: ../workers/roles.md
[supervisor]: ../../core/src/main/aidl/com/github/rosetta/core/ISupervisor.aidl
[native-window]: https://developer.android.com/ndk/reference/group/a-native-window
[mapping]: ../ipc/mapping-files.md
[surface]: https://developer.android.com/reference/android/view/SurfaceHolder.Callback
[surface-control]: https://developer.android.com/ndk/reference/group/native-activity
[checkpoint]: ../runtime/checkpoint.md
[host-save]: ../../third_party/gvisor/pkg/sentry/fsimpl/host/save_restore.go
[perf]: ../development/performance.md
[validation]: ../development/validation.md
[cts]: https://github.com/KhronosGroup/VK-GL-CTS
[dual-src]: https://github.com/termux/termux-packages/blob/d5ea51b1d85f1073192fb4b7d927476c063e29fd/packages/virglrenderer-android/0006-Disable-feature-feat_dual_src_blend.patch.beforehostbuild
[alpine-mesa]: https://github.com/alpinelinux/aports/blob/dd9d35b82a5100ea5a3440943a74ab3bf71db4e5/main/mesa/APKBUILD
[runsc-guide]: ../guide/running.md
[nvproxy]: https://gvisor.dev/docs/user_guide/gpu/
[net-connect]: ../../core/pkg/sentry/boot/connect.go
[byte-stream]: ../ipc/shared-byte-stream.md
[vk-handle]: https://docs.vulkan.org/refpages/latest/refpages/source/VkExternalMemoryHandleTypeFlagBits.html
[gfx-gl-ext]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/gl/emulation_gl.cpp
[gladio-handler]: https://github.com/brunodev85/winlator-app/blob/a030f552f452158a2db64fdb32b490fa19c0b48d/app/src/main/cpp/gladiorenderer/src/request_handler.c
[gfx-hostconn]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/guest/OpenglSystemCommon/HostConnection.cpp
[mg-client]: https://github.com/MobileGL-Dev/MobileGL/blob/9df3600f878b2059012b4057bcb560daba816f06/MobileGL/MG_Remote/Client/ClientSession.cpp
[mg-rings]: https://github.com/MobileGL-Dev/MobileGL/blob/9df3600f878b2059012b4057bcb560daba816f06/MobileGL/MG_Remote/Transport/SessionRings.h
[mg-shm]: https://github.com/MobileGL-Dev/MobileGL/blob/9df3600f878b2059012b4057bcb560daba816f06/MobileGL/MG_Remote/Transport/ShmSegmentPosix.cpp
[mg-display]: https://github.com/MobileGL-Dev/MobileGL/blob/9df3600f878b2059012b4057bcb560daba816f06/MobileGL/MG_Remote/Server/EmbeddedServer.h
[mg-linux]: https://github.com/MobileGL-Dev/MobileGL/blob/9df3600f878b2059012b4057bcb560daba816f06/userguide/linux.md
[mg-android]: https://github.com/MobileGL-Dev/MobileGL/blob/9df3600f878b2059012b4057bcb560daba816f06/userguide/android-plugin.md
[mg-readme]: https://github.com/MobileGL-Dev/MobileGL/blob/9df3600f878b2059012b4057bcb560daba816f06/README.md
[mg-stubs]: https://github.com/MobileGL-Dev/MobileGL/blob/9df3600f878b2059012b4057bcb560daba816f06/MobileGL/MG_Impl/GLImpl/Exporting/Definitions.cpp
[mg-glues]: https://github.com/MobileGL-Dev/MobileGlues/blob/97558a69157b033b890958b1e49258c5b51a80c6/README.md
[mgl-egl]: https://github.com/MobileGL-Dev/MobileGlues/blob/97558a69157b033b890958b1e49258c5b51a80c6/MobileGlues-cpp/egl/egl.cpp
[mgl-stubs]: https://github.com/MobileGL-Dev/MobileGlues/blob/97558a69157b033b890958b1e49258c5b51a80c6/MobileGlues-cpp/gl/gl_stub.cpp
[mgl-ltw]: https://github.com/MojoLauncher/LTW/blob/3f1f4df6c80c925ea34067b1d943a84acce0184d/README.md
[sfpe]: https://github.com/MobileGL-Dev/SimpleFPEWrapper/tree/e78ea3398a73b372715235aa09d9912aca2f966e
[gl4es-queries]: https://github.com/ptitSeb/gl4es/blob/8b1a3da5d2331d0f88b70be25963182d46eed857/src/gl/queries.c
[gl4es-usage]: https://github.com/ptitSeb/gl4es/blob/8b1a3da5d2331d0f88b70be25963182d46eed857/USAGE.md
[glmark-end]: https://github.com/glmark2/glmark2/blob/2023.01/src/canvas-generic.cpp
[asg-io]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/GoldfishAddressSpace/AddressSpaceStream.cpp
[gfx-version]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/gl/gles_version_detector.cpp
[gfx-fb]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/frame_buffer.cpp
[blender]: https://www.blender.org/download/requirements/
[piglit]: https://piglit.freedesktop.org/
[mg-driverbench]: https://github.com/MobileGL-Dev/MobileGL/blob/9df3600f878b2059012b4057bcb560daba816f06/MobileGL/MG_Benchmark/Driver/DriverBench.c
[mgl-settings]: https://github.com/MobileGL-Dev/MobileGlues/blob/97558a69157b033b890958b1e49258c5b51a80c6/MobileGlues-cpp/config/settings.cpp
[ahb-spec]: https://docs.vulkan.org/refpages/latest/refpages/source/VK_ANDROID_external_memory_android_hardware_buffer.html
[gl4es-license]: https://github.com/ptitSeb/gl4es/blob/8b1a3da5d2331d0f88b70be25963182d46eed857/LICENSE
[mgl-license]: https://github.com/MobileGL-Dev/MobileGlues/blob/97558a69157b033b890958b1e49258c5b51a80c6/LICENSE
[vrend-query]: https://gitlab.freedesktop.org/virgl/virglrenderer/-/blob/virglrenderer-1.3.0/src/vrend/vrend_renderer.c#L11670
