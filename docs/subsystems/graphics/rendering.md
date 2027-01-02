# 客体渲染栈（Vulkan / 桌面 OpenGL / EGL / GBM / Box64）

[文档目录](../../README.md) · [显示与图形总体架构](architecture.md) · [桌面集成与代理](desktop-integration.md) · [第三方依赖](../../development/third-party.md) · [GPU 基准](../../results/gpu.md)

> 对应代码：`guest/graphics/` · `runtime/graphics/rust/server/` · `runtime/graphics/kotlin/api/` · `runtime/graphics/kotlin/server/` · `runtime/graphics/assets/` · `bindings/adrenotools/`

**客体图形包 `/mnt/asl/opt/graphics/` 通过标准 Linux 动态库名（SONAME）向容器提供完整的硬件加速渲染栈。** 它覆盖硬件 Vulkan 1.1–1.4、桌面 OpenGL 双后端（默认 MobileGlues GL 4.0，按需切换 Mesa 27.0-devel Zink GL 4.6），以及 OpenGL ES 3.2/3.1/2.0/1.1、EGL 1.5、GBM 和面向 Box64/Box32 的 x86/x64 隔离桥接。容器接入契约、分层呈现与显式同步见[显示与图形总体架构](architecture.md#容器接入与接口契约)。

## 整体架构

容器内的图形应用不需要修改代码：只要像在普通 Linux 上一样链接标准的 `libEGL`、`libGLESv2`、`libGL` 或 `libvulkan`，渲染指令就会自动通过共享内存环发往宿主 `GraphicsService`，由手机物理 GPU 执行并零拷贝导出显示。

```mermaid
flowchart LR
    subgraph Guest["容器客体渲染路径（/mnt/asl/opt/graphics/）"]
        X64["5. Box64/Box32 x86·x64（lib/xta64/ 隔离桥接）"] -.->|"ARM64 库包装"| GLES & MG & ZINK & VK
        GLES["1. GLES 直通（libasl.graphics.egl/gbm + libGLESv2_emulation）"]
        MG["2. 桌面 GL 默认（MobileGlues GL 4.0）"]
        ZINK["3. 桌面 GL/GLES 可选（Mesa Zink GL 4.6 · ASL_GL_BACKEND=zink）"]
        VK["4. Vulkan 1.1–1.4（libasl.graphics.vulkan.so ICD）"]
        MG -->|"GL→GLES"| GLES
        ZINK -->|"GL→VK"| VK
    end
    subgraph Host["宿主 GraphicsService（无头 libgfxstream_backend.so）"]
        GLES_ASG["GLES ASG 共享环 → 宿主原厂 GLES"]
        VK_ASG["Vulkan ASG 共享环 → 系统 / Turnip / PanVK / RADV"]
        AHB["AHardwareBuffer（COMPOSER_OVERLAY 零拷贝导出）"]
    end
    GLES --> GLES_ASG --> AHB
    VK --> VK_ASG --> AHB
```

- **客体包自发现**：`/mnt/asl/opt/graphics/lib/` 在 EROFS 镜像中原生保存标准 SONAME 符号链接，内部私有依赖隔离在 `lib/private/` 下，依靠 `$ORIGIN` `DT_RPATH` 自动查找。完整容器优先共享系统已有的 `libdrm`、`libwayland-client` 与 `libxcb`；最小化容器缺少这些库时，会自动改用随包附带的回退库。
- **不降级为软件渲染**：桌面 OpenGL 默认走 MobileGlues → 宿主原厂 GLES；Zink 与硬件 Vulkan 都要求宿主物理 GPU 通过能力探测，绝不退回到 SwiftShader 或 Lavapipe 软件渲染。
- **x86/x64 桥接隔离**：供 Box64/Box32 使用的 ARM64 图形包装闭包隔离在 `lib/xta64/`，不会污染正常 ARM64 容器的 `LD_LIBRARY_PATH`。

## 核心机制与不变量

### 客体图形 API、GLES 3.2 扩展与 EGL/GBM 设计

客体图形包通过标准 SONAME 暴露全部主流 Linux 图形接口，容器内程序按标准动态链接规则即可自动接入硬件渲染：

| API | 标准 SONAME | 实际实现 | 核心能力与说明 |
| --- | --- | --- | --- |
| Vulkan 1.1–1.4 | `libasl.graphics.vulkan.so`（ICD） | `@mesa` gfxstream Vulkan ICD + Wayland/X11 DRI3 WSI | `asl_icd.aarch64.json` 声明 `api_version = "1.4.0"`，仅在宿主探测通过硬件 Vulkan ≥ 1.1 时启用 |
| 桌面 OpenGL（默认） | `libGL.so{,.1}`、`libOpenGL.so{,.0}` | `3rdparty/mobileglues`（`libmobileglues.so`） | 提供 OpenGL 4.0，经 `mg_egl_dispatch()` 翻译为 GLES 3.2；按后端能力启用持久缓冲、无错上下文与原生多绘制，并缓存着色器、上限和 pack 状态 |
| 桌面 OpenGL（可选） | `libGL.so.1`、`libOpenGL.so.0`、`libGLX.so{,.0}`、`libEGL.so.1`、`libGLESv2.so.2`、`libGLESv1_CM.so{,.1}`、`libgbm.so.1` | 无 LLVM 的 Mesa 27.0-devel Zink（`lib/zink/`） | 设置 `ASL_GL_BACKEND=zink` 且宿主置位 `HOST_CAP_ZINK` 时启用，提供 GL 4.6 Core/Compat、Wayland EGL 与 X11/XCB DRI3 GLX；同进程的 GLES 也会一并走 Zink |
| EGL 1.5 | `libEGL.so{,.1}` | `guest/graphics/egl`（`libasl.graphics.egl.so`） | 支持 `wayland`/`gbm`/`device`/`surfaceless` 平台、EGL 1.5 Sync、惰性 6 槽交换链、`EGL_EXT_buffer_age`、DMA-BUF 导入、原生围栏、`no_error`/`lose_context_on_reset` 以及 `ABGR8888` GBM visual 协商 |
| GBM | `libgbm.so{,.1}` | `guest/graphics/gbm`（`libasl.graphics.gbm.so`） | 提供 4 槽 `gbm_surface`、9 种 AHB 探测格式以及 `EGL_PLATFORM_GBM_KHR` 零拷贝 DMA-BUF 导出 |
| OpenGL ES 3.x / 2.0 / 1.1 | `libGLESv2.so{,.2}`、`libGLESv1_CM.so{,.1}` | `3rdparty/gfxstream` 客体库（`libGLESv2_emulation.so` 软链） | 直通硬件 GLES 3.2（全部 33 项核心入口），动态透传 22 项原生扩展与 ETC2/ASTC 纹理，支持异步 `rcDestroySyncKHRAsync` 与零拷贝 AHB `GL_EXT_buffer_storage` |

宿主按物理 GPU 的真实支持情况，动态透传 4 类共 **22 项** GLES 原生扩展：

| 类别 | 透传扩展 |
| --- | --- |
| **绘制与间接调用** | `GL_EXT_multi_draw_arrays`、`GL_EXT_multi_draw_indirect`、`GL_EXT/OES_draw_elements_base_vertex`（单包 ASG 编码，宿主按需循环回退） |
| **纹理与采样** | `GL_EXT_copy_image`、`GL_OES_sample_shading`、`GL_EXT_texture_border_clamp`、`GL_EXT_texture_norm16`、`GL_EXT_texture_query_lod`、`GL_QCOM_texture_lod_bias`、`GL_OES_EGL_image`、`GL_EXT_unpack_subimage`、`GL_KHR_texture_compression_astc_ldr` |
| **裁剪、混合与查询** | `GL_EXT_clip_control`、`GL_EXT_blend_func_extended`、`GL_EXT_disjoint_timer_query`、`GL_NV_polygon_mode`、`GL_EXT_depth_clamp`、`GL_EXT_sRGB_write_control`、`GL_EXT_multisample_compatibility`、`GL_EXT_clip_cull_distance` |
| **缓冲映射与模式** | `GL_OES_mapbuffer`（含 `glGetBufferPointervOES`）、`GL_KHR_no_error` |

在缓冲管理、交换链与上下文隔离上，EGL/GLES 层遵循三条关键设计：
- **零拷贝 `GL_EXT_buffer_storage`**：启动时先通过原生 EGL 硬件一致性探针校验；通过后在 ES 3.1+ 上按单缓冲页对齐分配 `AHardwareBuffer(BLOB)`，配合 `glBufferStorageExternalEXT` 暴露给容器（上限 64 个缓冲、总计 256 MiB，可通过 `GFXSTREAM_DISABLE_EXTERNAL_BUFFER_STORAGE=1` 关闭）。MobileGlues 探测到该扩展后会自动开启 `GL_ARB_buffer_storage`。
- **交换链与 DMA-BUF 协商**：
  - Wayland 交换链最多惰性扩展到 6 槽（`MAX_SWAPCHAIN_SLOTS = 6`），足以覆盖 Tier 1 120 Hz 下 SurfaceFlinger 约 2 个 VSYNC 的异步 `OnComplete` 管线，并配合 `wp_linux_drm_syncobj_v1` 与 `EGL_EXT_buffer_age` 支持增量重绘。
  - GBM 4 槽默认返回 `ABGR8888`/`XBGR8888` 的 `EGL_NATIVE_VISUAL_ID`，可直达 Tier 1 `AslLayer-0`。
  - `eglQueryDmaBufFormatsEXT` 暴露 9 种 AHB 格式（含 `NV12` 与 `P010`），`eglQueryDmaBufModifiersEXT` 仅返回 `[DRM_FORMAT_MOD_LINEAR]`（其中 YUV 标记为 `external_only`）；3D swapchain 仍保持 `DRM_FORMAT_MOD_INVALID`（原因见[显示架构决策](architecture.md#能力边界与架构决策)）。
- **按客体共享组隔离宿主 EGL 上下文**：当宿主同时支持 `EGL_KHR_image_base`、`EGL_KHR_gl_texture_2D_image`、`EGL_KHR_fence_sync` 与 `EGL_KHR_wait_sync` 时，gfxstream 会为容器里的每个 `ShareGroup` 创建独立的宿主原生共享组，从而解除 Adreno 单共享组 32 个上下文的硬上限；跨组图像与围栏通过原生 `EGLImage`/`EGLSyncKHR` 互操作。如果宿主缺少这 4 项扩展，则退回全局共享组；原厂 `eglCreateContext` 失败时如实返回 `EGL_BAD_ALLOC`。

### 硬件 Vulkan 与 WSI

为了让容器用上手机原生 Vulkan 驱动（或社区开源驱动），同时防止静默退回到低速软件实现，宿主 `probe::probe_hardware_vulkan()`（`runtime/graphics/rust/server/src/probe/vulkan.rs`）会在启动时通过 `ash` 探测物理 GPU，并直接拒绝 `VK_PHYSICAL_DEVICE_TYPE_CPU` 与各类软件驱动。整条链路分三步落地：

1. **驱动解析与隔离加载**：
   - **默认系统驱动（`system`）**：直接调用 `ash::Entry::load()`，完全不加载 `libadrenotools.so`。
   - **指定内置或自定义驱动**：当 `dev.asl.graphics.vulkan-driver` 设为 `builtin:{id}`、`custom:{hex16}` 或宿主 `.so` 绝对路径时，由 `VulkanDriverStore.resolveForLaunch` 解析目标路径。
     - 对于内置驱动，`VulkanDriverSplitProbe` 会检查 `nativeLibraryDir` 和已安装的 Split APK（包括 Play AAB 的 `.config.<abi>` 命名），确认纯原生驱动分包完整且满足 `deviceApiLevel >= minApi`。命中时优先使用 `nativeLibraryDir`，否则返回 `$splitApkPath!/lib/arm64-v8a/<lib>` 直接内存映射（不解压到磁盘）；缺少分包则直接报错。
     - 驱动体积与版本号由构建期的 `VulkanDriverSizeManifest` 与 `VulkanDriverVersionManifest` 自动生成；GPU 型号由 `HostGpuProbe` 通过轻量 GLES20 探测并按 `Build.FINGERPRINT` 缓存，在 `:main` 进程中全程不触碰 `libvulkan.so`。
   - **隔离加载与防回退校验**：通过打过补丁的 `//bindings/adrenotools`（`libadrenotools_apk_zip_path.patch` 配合 Rust `zip` crate 解析 `ZIP_STORED` 条目区间）打开隔离的 `libvulkan.so` 句柄，并绑定到 `ash` 与 `asl_gfxstream_set_vulkan_loader()`。加载完成后会核对 `/proc/self/maps` 中的 `(dev_major, dev_minor, ino)` 以及 APK 条目映射偏移区间，防止驱动静默退回系统版本；任何一步校验失败都会直接报错。
2. **硬件准入与零拷贝路径**：
   - **准入门槛**：物理设备必须是 `INTEGRATED_GPU` 或 `DISCRETE_GPU`，Vulkan API ≥ **1.1**，且具备 `VK_QUEUE_GRAPHICS_BIT`。
   - **强制零拷贝**：设备至少要支持一种零拷贝外部内存扩展——优先检测 Android AHB 的 5 项扩展，不支持时再检测 Linux `DmaBuf` 扩展；如果两者都不可用，直接判定不达标，不支持降级为非零拷贝路径。
   - **版本兼容与开启**：在 Android 10–12 上加载 Vulkan 1.3+ 注入 ICD 时，`3rdparty/gfxstream` 会保留物理设备的 `apiVersion`，并在 `pApplicationInfo == nullptr` 时自动合成 1.1+ 实例版本信息。探测通过后，宿主通过 `ANDROID_EMU_VK_SELECT_GPU` 固定设备索引，开启 `RENDERER_FLAG_USE_VK | RENDERER_FLAG_USE_EXTERNAL_BLOB`，并向容器暴露 `CAPSET_GFXSTREAM_VULKAN`（3）与 `HOST_CAP_VULKAN`。
3. **客体 ICD 与宿主后端契约**：
   - **容器侧 ICD（`libasl.graphics.vulkan.so`，位于 `3rdparty/mesa`）**：负责硬件能力硬校验，以及显式同步零拷贝 Wayland WSI（`WSI_WL_BUFFER_NATIVE` + `wp_linux_drm_syncobj_v1` + `vk_drm_syncobj`）和零拷贝 X11/XCB DRI3 WSI（开启 `HAVE_X11_DRM`，并按 `fstat` 设备主次号匹配非 PCI 的 `virtio-gpu` 节点，保持 `same_gpu = true` 直扫原生图像）。同时，它将 `vkFlush/InvalidateMappedMemoryRanges` 联动到 `DMA_BUF_IOCTL_SYNC`，对普通对象启用异步重置（`*AsyncGOOGLE`），外部 `SYNC_FD` 围栏则保持同步。
   - **宿主侧后端（`3rdparty/gfxstream`）**：启用 `NativeTextureDecompression = true`（ETC2/ASTC 纹理直通）、单线程异步 `glBufferData`，以及非 `VIRGL_BIND_LINEAR` 资源的惰性线性暂存分配。此外还保障了 `GLEScontext` 析构零 `EGL mtrack` 泄漏以及 Vulkan 1.1 下的 `vkQueueSubmit2` 降级（树内接缝主题与基线查法见[上游子模块分支](../../development/forks.md#当前分支基线总览)）。

在驱动分发与校验方面，系统同时支持官方预编译驱动分包与用户自定义导入：
- **内置开源驱动分包**：4 份预编译开源 Vulkan 驱动按 GPU 家族拆分为 3 个独立纯原生分包（`feature_deps = []`、`android:hasCode="false"`、`include_in_monolithic = False`；许可隔离见[第三方依赖](../../development/third-party.md)，精确版本与摘要统一声明在 [`remote_deps.MODULE.bazel`](../../../bazel/overlays/remote_deps.MODULE.bazel) 与 [`MODULE.bazel.lock`](../../../MODULE.bazel.lock)）。运行时直接从 Split APK 的 `lib/arm64-v8a/` 中以 16 KiB 对齐条目 `mmap` 加载，全程不写入磁盘。
- **自定义驱动导入（`VulkanDriverStore.importFromFile`）**：支持导入 `.adpkg.zip`/`.zip` 压缩包或裸 `.so` 文件。压缩包限制 ≤ 16 个文件、流式解压上限 128 MiB，并由 `ZipArchiveInspector.assertNoSymlinks`（基于 Rust `zip`）禁止任何符号链接；ELF 二进制由 `Elf64Inspector`（位于 `libasl.foundation.jni.so`，基于 Rust `goblin` 0.8 且启用 `#![deny(unsafe_code)]`）强检 AArch64 `ET_DYN` ELF64、16 KiB `PT_LOAD` 对齐以及 `vk_icdGetInstanceProcAddr` 或 `HMI` 符号导出。

| 内置 ID | 目标 GPU 家族 | 主库与 `DT_SONAME` | 导出符号 | 真实最低 API | 可选分包 |
| --- | --- | --- | --- | --- | --- |
| `builtin:turnip` | Adreno 6xx / 7xx / 8xx | `libvulkan_freedreno.so`（同文件名） | `HMI` | API 30+（`@LIBC_R`） | `graphics_turnip` |
| `builtin:panvk` | Arm Mali v6–v14 Bifrost / Valhall / CSF | `libvulkan_panfrost.so`（同文件名） | `vk_icdGetInstanceProcAddr`、`HMI` | API 29+（`LIBC_P`） | `graphics_panvk` |
| `builtin:panvk-bifrost` | Arm Mali Bifrost JM G76 / G72 / G52（含 Kirin） | `libvulkan_panfrost_bifrost.so`（`libvulkan_panfrost.so`） | `vk_icdGetInstanceProcAddr`、`HMI` | API 29+（`LIBC_P`） | `graphics_panvk` |
| `builtin:radv-xclipse` | Samsung Exynos Xclipse 920–960 | `libvulkan_radeon.so`（同文件名） | `vk_icdGetInstanceProcAddr`、`HMI` | API 30+（`@LIBC_R`） | `graphics_radv` |

`builtin:turnip` 与 `builtin:radv-xclipse` 依赖 15 项 `@LIBC_R` C11 线程符号，真实 bionic ELF 最低要求都是 API 30。`VulkanDriverCatalog` 与 UI 会按此版本下限精确校验，既能提前拦截 API 29 上的 `dlopen` 失败，又兼容 Android 12/13 设备。

### 桌面 OpenGL 双路径（MobileGlues 与 Zink）

容器里的桌面 OpenGL 应用默认走 MobileGlues（翻译为 GLES 3.2 直通），兼顾性能和兼容性；如果应用需要 OpenGL 4.1–4.6 或 X11 GLX，可以通过环境变量显式切换到 Mesa Zink（走 Vulkan 后端）：

| 客体路径 | 选择方式 | 链路 |
| --- | --- | --- |
| **GLES 直通**（默认） | 不设置 `ASL_GL_BACKEND` | GLES → gfxstream GLES 编码（`virtio-gpu-asg`）→ 宿主 GLES 转译器 → 原厂 GLES |
| **MobileGlues**（默认桌面 GL） | 不设置 `ASL_GL_BACKEND` | 桌面 GL 4.0 → MobileGlues 翻译为 GLES 3.2 → GLES 直通 |
| **Zink**（桌面 GL 与 GLES） | `-e ASL_GL_BACKEND=zink` | GL 4.6（Core/Compat）/ GLES 3.2 → Mesa Zink → gfxstream Vulkan（ASG）→ 宿主 Vulkan 驱动 |

- **Zink 准入条件（`HOST_CAP_ZINK`）**：
  - `ASL_GL_BACKEND` 只接受 `zink`；传入其他值，或者宿主未置位 `HOST_CAP_ZINK`，都会直接报错。
  - 宿主通过 `pixel::validate_zink_capable` 检查 Vulkan 能力：需要 Vulkan ≥ 1.1，且支持 `logicOp`、`VK_EXT_transform_feedback`、`VK_EXT/KHR_robustness2`（`nullDescriptor`），以及 `VK_KHR_timeline_semaphore`、`VK_EXT_scalar_block_layout` 与 `VK_KHR_create_renderpass2`（或驱动本身达到 Vulkan ≥ 1.2）。
  - 因为 Zink 需要把 GL 展开为 Vulkan 命令再转发，GLES 场景下速度不如直通，因此仅建议对需要 GL 4.1+ 或 GLX 的应用显式开启。在没有 Wayland/X11 显示服务器的纯离屏容器中使用时，需显式设置 `EGL_PLATFORM=surfaceless`。
- **MobileGlues 符号隔离与惰性激活**：
  - 编译时加上 `-DMG_NO_PUBLIC_EGL` 避免与 `libasl.graphics.egl.so` 符号冲突。MobileGlues 仅在应用显式调用 `eglBindAPI(EGL_OPENGL_API)`、请求 `EGL_OPENGL_BIT` 或调用 `glXGetProcAddress` 时才会激活；那些只是被动依赖 `DT_NEEDED: libGL.so.1` 的纯 GLES 或 Vulkan 程序保持零开销。
  - `lib/private/libGLESv3_CM.so` 保留为指向 `libGLESv2_emulation.so` 的符号链接，供 MobileGlues 动态加载底层 GLES 入口。
  - 只读 `config.json` 放在 `/mnt/asl/opt/graphics/share/mobileglues`，可写着色器缓存默认上限 32 MiB，按每 16 条或 5 s 追加并在超限时原子压缩写入 `glsl_cache.v2` 至 `${XDG_CACHE_HOME:-$HOME/.cache}/mobileglues`。经过 SPIRV-Cross 转换后，还会自动还原 Qt 6 `qsb` 使用的 `_23`、`_m0` 等保留名 uniform 标识符。

### Box64 x86_64 图形栈隔离

在容器内运行 x86/x64 图形程序时，Box64/Box32 需要把程序调用的图形库桥接到 ARM64 硬件加速库，同时不能干扰原生 ARM64 程序的库查找路径：

- **专用隔离目录**：`/mnt/asl/opt/graphics/lib/xta64/` 专门存放供 Box64/Box32 `dlopen` 包装层使用的 ARM64 Vulkan、Wayland、X11、XCB 与 VA-API 运行库闭包。该目录由 `/mnt/asl/opt/xta64/boot` 的 `DT_RPATH`（`/mnt/asl/opt/glibc/lib:/mnt/asl/opt/graphics/lib/xta64`）自动发现，不会污染 ARM64 `LD_LIBRARY_PATH`；相关配置位于 `/mnt/asl/opt/xta64/etc/box64rc`。
- **原生库桥接**：Box64 直接将 x86_64 应用调用的 `libEGL`、`libGLESv2`、`libGL`、`libvulkan` 与 `libwayland-client` 桥接到 `/mnt/asl/opt/graphics/lib/` 下的 ARM64 硬件库，避免误加载容器里的软件 Mesa（`llvmpipe`/`lavapipe`）。

## 能力边界与产物审计

下面汇总几条渲染格式的硬边界，以及 CI 对客体和宿主图形产物的自动审计规则：

- **非 blob `B8G8R8A8`/`B8G8R8X8` 的 Vulkan 边界**：`wlroots`/`phoc` 通过旧式非 blob 接口 `RESOURCE_CREATE_3D` 分配的 `XRGB8888`/`ARGB8888` `ColorBuffer`，在宿主侧会映射为标准 NDK `R8G8B8A8_UNORM` AHB 并直扫 Tier 1 Overlay。这类缓冲不支持通过 `VkImportColorBufferGOOGLE` 导入 Vulkan，一旦触发会立刻报错；Vulkan WSI 与跨 API 的 Vulkan 消费者必须走 `RESOURCE_CREATE_BLOB` 或使用 `ABGR8888`/`XBGR8888` 格式。
- **全桌面 Zink 与混合模式的 HWC 直扫边界**：`wlroots` 系合成器（如 `phoc`）如果在整个桌面全局开启 `ASL_GL_BACKEND=zink`，会通过 `libgbm_zink.so` 申请 `XRGB8888` 扫描输出，并在 `ColorBufferVk` 中分配非 NDK 的 `HAL_PIXEL_FORMAT_BGRA_8888`（格式 `5`）AHB。为了避免部分设备 HWC 出现红蓝通道互换，`SurfaceControlPresenter` 按契约拒绝将格式 `5` 直接交给硬件 Overlay，而是路由到 `AslFallback`。因此桌面场景推荐使用混合模式：合成器保持运行在原生 `libasl.graphics.{egl,gbm}.so` 上直达 Tier 1 HWC `AslLayer-0`（`DEVICE`），只对确实需要 OpenGL 4.1+ 或 GLX 的 3D 应用按进程单独设置 `ASL_GL_BACKEND=zink`。
- **客体包与宿主库门禁**：全仓统一质量门（详见[质量门禁与审计](../../development/quality.md)与[构建指南](../../development/building.md)）对客体与宿主图形产物强制校验以下不变量：
  - **客体库（`guest/graphics/pack_bundle.py`）**：
    - 全部为 AArch64 ELF64，GLIBC 符号上限 ≤ `2.38`，禁止 `DF_STATIC_TLS`，仅允许 `DT_RPATH` 且具备准确 `DT_SONAME`。
    - 严格符号隔离：`libmobileglues.so` 不得导出 `egl*`，`libasl.graphics.egl.so` 不得导出 `gl*`，`libasl.graphics.vulkan.so` 只允许导出 `vk_icd*`。
    - `libEGL_emulation.so` 与 `libGLESv{1_CM,2}_emulation.so` 使用 `-Wl,-Bsymbolic-functions` 链接，门禁禁止内部 `egl*`/`gl*` 产生可介入的 `R_AARCH64_JUMP_SLOT` 重定位；运行时仅以 `RTLD_NOW | RTLD_LOCAL`（不带 `RTLD_DEEPBIND`）加载，以兼容 `mozjemalloc`/`PartitionAlloc` 等进程全局分配器。
    - Zink 库禁止引入动态 C11 线程符号，且 `libgallium_zink.so` 必须带有 `NT_GNU_BUILD_ID`。客体 VA-API 驱动独立归属 `guest/codec/` 单独审计。
  - **宿主库与可选驱动分包（`android_elf_audit` + `apk_audit_test`）**：`split_graphics` 携带的 7 个宿主库，以及 `base` 共享的 `libyuv.so`，全部满足 16 KiB `PT_LOAD` 对齐和 API 29 符号闭包；分属 `graphics_{turnip,panvk,radv}` 的 4 份预编译开源 Vulkan 驱动同样通过私有 `vendor_native_stub` 逐一核验 16 KiB 对齐、不含 `DF_STATIC_TLS`、正确导出 `HMI` 或 `vk_icdGetInstanceProcAddr`，并满足 `ZIP_STORED` 16 KiB 数据偏移直接内存映射要求。

图形基准与真机实测见[GPU 基准](../../results/gpu.md)与[桌面实测](../../results/desktop.md)，构建与单测入口见[测试与工具索引](../../testing/overview.md)。
