# 客体渲染栈（Vulkan / 桌面 OpenGL / EGL / GBM / Box64）

[文档目录](../../README.md) · [显示与图形总体架构](architecture.md) · [桌面集成与代理](desktop-integration.md) · [第三方依赖](../../development/third-party.md) · [GPU 基准](../../results/gpu.md)

> 对应代码：`guest/graphics/` · `runtime/graphics/rust/server/` · `runtime/graphics/kotlin/api/` · `runtime/graphics/kotlin/server/` · `runtime/graphics/assets/` · `bindings/adrenotools/`

**客体图形包 `/mnt/asl/opt/graphics/` 通过标准 Linux SONAME 提供完整的硬件加速渲染栈，覆盖硬件 Vulkan 1.1–1.4、桌面 OpenGL 双后端（默认 MobileGlues GL 4.0 / 按需 Mesa 27.0-devel Zink GL 4.6）、OpenGL ES 3.2/3.1/2.0/1.1、EGL 1.5、GBM 以及 Box64/Box32 x86/x64 隔离桥接。** 容器接入契约、分层呈现与显式同步见[显示与图形总体架构](architecture.md#容器接入与接口契约)。

## 整体架构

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

- **客体包自发现**：`/mnt/asl/opt/graphics/lib/` 在 EROFS 中原生保存标准 SONAME 符号链接，内部私有依赖隔离在 `lib/private/`，经 `$ORIGIN` `DT_RPATH` 自发现；完整容器优先共享系统库（`libdrm`/`libwayland-client`/`libxcb`），最小容器自动回落随包回退库。
- **零软件回退**：桌面 OpenGL 默认走 MobileGlues → 宿主原厂 GLES；Zink 与硬件 Vulkan 均要求宿主物理 GPU 通过能力探测，不回落至 SwiftShader 或 Lavapipe。
- **x86/x64 隔离**：ARM64 图形包装闭包隔离在 `lib/xta64/`，不污染 ARM64 容器的 `LD_LIBRARY_PATH`。

## 核心机制与不变量

### 客体图形 API、GLES 3.2 扩展与 EGL/GBM 设计

| API | 标准 SONAME | 实际实现 | 核心能力与说明 |
| --- | --- | --- | --- |
| Vulkan 1.1–1.4 | `libasl.graphics.vulkan.so`（ICD） | `@mesa` gfxstream Vulkan ICD + Wayland/X11 DRI3 WSI | `asl_icd.aarch64.json` 声明 `api_version = "1.4.0"`，仅宿主探测通过硬件 Vulkan ≥ 1.1 时启用 |
| 桌面 OpenGL（默认） | `libGL.so{,.1}`、`libOpenGL.so{,.0}` | `3rdparty/mobileglues`（`libmobileglues.so`） | OpenGL 4.0，经 `mg_egl_dispatch()` 翻译为 GLES 3.2；按后端能力启用持久缓冲、无错上下文与原生多绘制，缓存着色器/上限/pack 状态 |
| 桌面 OpenGL（可选） | `libGL.so.1`、`libOpenGL.so.0`、`libGLX.so{,.0}`、`libEGL.so.1`、`libGLESv2.so.2`、`libGLESv1_CM.so{,.1}`、`libgbm.so.1` | 无 LLVM Mesa 27.0-devel Zink（`lib/zink/`） | 设置 `ASL_GL_BACKEND=zink` 且宿主置位 `HOST_CAP_ZINK` 时启用，提供 GL 4.6 Core/Compat、Wayland EGL 与 X11/XCB DRI3 GLX；同进程 GLES 一并走 Zink |
| EGL 1.5 | `libEGL.so{,.1}` | `guest/graphics/egl`（`libasl.graphics.egl.so`） | 支持 `wayland`/`gbm`/`device`/`surfaceless`、EGL 1.5 Sync、惰性 6 槽交换链、`EGL_EXT_buffer_age`、DMA-BUF 导入、原生围栏、`no_error`/`lose_context_on_reset` 与 `ABGR8888` GBM visual 协商 |
| GBM | `libgbm.so{,.1}` | `guest/graphics/gbm`（`libasl.graphics.gbm.so`） | 4 槽 `gbm_surface`、9 种 AHB 探测格式、`EGL_PLATFORM_GBM_KHR` 零拷贝 DMA-BUF 导出 |
| OpenGL ES 3.x / 2.0 / 1.1 | `libGLESv2.so{,.2}`、`libGLESv1_CM.so{,.1}` | `3rdparty/gfxstream` 客体库（`libGLESv2_emulation.so` 软链） | 直通硬件 GLES 3.2（全部 33 项核心入口）、动态透传 22 项原生扩展与 ETC2/ASTC 纹理、异步 `rcDestroySyncKHRAsync` 与零拷贝 AHB `GL_EXT_buffer_storage` |

宿主按真实能力动态透传 4 类共 **22 项** GLES 原生扩展：

| 类别 | 透传扩展 |
| --- | --- |
| **绘制与间接调用** | `GL_EXT_multi_draw_arrays`、`GL_EXT_multi_draw_indirect`、`GL_EXT/OES_draw_elements_base_vertex`（单包 ASG 编码，宿主循环回退） |
| **纹理与采样** | `GL_EXT_copy_image`、`GL_OES_sample_shading`、`GL_EXT_texture_border_clamp`、`GL_EXT_texture_norm16`、`GL_EXT_texture_query_lod`、`GL_QCOM_texture_lod_bias`、`GL_OES_EGL_image`、`GL_EXT_unpack_subimage`、`GL_KHR_texture_compression_astc_ldr` |
| **裁剪、混合与查询** | `GL_EXT_clip_control`、`GL_EXT_blend_func_extended`、`GL_EXT_disjoint_timer_query`、`GL_NV_polygon_mode`、`GL_EXT_depth_clamp`、`GL_EXT_sRGB_write_control`、`GL_EXT_multisample_compatibility`、`GL_EXT_clip_cull_distance` |
| **缓冲映射与模式** | `GL_OES_mapbuffer`（含 `glGetBufferPointervOES`）、`GL_KHR_no_error` |

- **零拷贝 `GL_EXT_buffer_storage`**：启动时经原生 EGL 硬件一致性探针校验后，在 ES 3.1+ 按单缓冲页对齐 `AHardwareBuffer(BLOB)` + `glBufferStorageExternalEXT` 暴露（上限 64 个缓冲 / 256 MiB，可通过 `GFXSTREAM_DISABLE_EXTERNAL_BUFFER_STORAGE=1` 关闭），MobileGlues 据此自动启用 `GL_ARB_buffer_storage`。
- **交换链与 DMA-BUF 协商**：Wayland 交换链惰性扩展至最多 6 槽（`MAX_SWAPCHAIN_SLOTS = 6`），覆盖 Tier 1 120 Hz 下 SurfaceFlinger 约 2 VSYNC 异步 `OnComplete` 管线，配合 `wp_linux_drm_syncobj_v1` 与 `EGL_EXT_buffer_age` 支撑增量重绘；GBM 4 槽默认返回 `ABGR8888`/`XBGR8888` `EGL_NATIVE_VISUAL_ID` 直达 Tier 1 `AslLayer-0`。`eglQueryDmaBufFormatsEXT` 暴露 9 种 AHB 格式（含 `NV12`/`P010`），`eglQueryDmaBufModifiersEXT` 仅返回 `[DRM_FORMAT_MOD_LINEAR]`（YUV 标 `external_only`），3D swapchain 保持 `DRM_FORMAT_MOD_INVALID`（依据见[显示架构决策](architecture.md#能力边界与架构决策)）。
- **按客体共享组隔离宿主 EGL 上下文**：当宿主支持 `EGL_KHR_image_base`、`EGL_KHR_gl_texture_2D_image`、`EGL_KHR_fence_sync` 与 `EGL_KHR_wait_sync` 时，gfxstream 为每个客体 `ShareGroup` 隔离独立宿主原生共享组（解除 Adreno 单共享组 32 上下文硬上限），跨组图像与围栏走原生 `EGLImage`/`EGLSyncKHR` 互操作；缺失 4 项扩展时回落全局共享组，原厂 `eglCreateContext` 失败如实返回 `EGL_BAD_ALLOC`。

### 硬件 Vulkan 与 WSI

宿主 `probe::probe_hardware_vulkan()`（`runtime/graphics/rust/server/src/probe/vulkan.rs`）启动时基于 `ash` 探测硬件 GPU 并拒绝 `VK_PHYSICAL_DEVICE_TYPE_CPU` 与软件驱动：

1. **驱动解析与隔离加载**：默认 `system` 直接调用 `ash::Entry::load()`（零加载 `libadrenotools.so`）。若 `dev.asl.graphics.vulkan-driver` 为 `builtin:{id}`、`custom:{hex16}` 或宿主 `.so` 绝对路径，由 `VulkanDriverStore.resolveForLaunch` 解析（内置驱动经 `VulkanDriverSplitProbe` 直接检查 `nativeLibraryDir` 与已装 Split APK（含 Play AAB `.config.<abi>` 命名）确认纯原生驱动分包完整且 `deviceApiLevel >= minApi`，优先使用 `nativeLibraryDir`，否则返回 `$splitApkPath!/lib/arm64-v8a/<lib>` 零落盘直映路径，未装分包直接报错；驱动尺寸与版本由构建期 `VulkanDriverSizeManifest`/`VulkanDriverVersionManifest` 生成，GPU 型号由 `HostGpuProbe` 经轻量 GLES20 探测并按 `Build.FINGERPRINT` 缓存，不在 `:main` 触碰 `libvulkan.so`），经打补丁的 `//bindings/adrenotools`（`libadrenotools_apk_zip_path.patch` + Rust `zip` crate 解析 `ZIP_STORED` 条目区间）打开隔离 `libvulkan.so` 句柄并绑定 `ash` 与 `asl_gfxstream_set_vulkan_loader()`，同时核对 `/proc/self/maps` 中的 `(dev_major, dev_minor, ino)` 以及 APK 条目映射偏移区间杜绝静默回落系统驱动；失败直接报错。
2. **硬件准入与零拷贝路径**：要求设备类型为 `INTEGRATED_GPU` 或 `DISCRETE_GPU`、API ≥ **1.1**、具备 `VK_QUEUE_GRAPHICS_BIT`，且至少支持一种零拷贝外部内存（优先 Android AHB 5 项扩展，缺失时探测 Linux `DmaBuf` 扩展，零非零拷贝回退）。在 Android 10–12 加载 1.3+ 注入 ICD 时，`3rdparty/gfxstream` 保留物理设备 `apiVersion` 并在 `pApplicationInfo == nullptr` 时合成 1.1+ 实例版本信息。通过后以 `ANDROID_EMU_VK_SELECT_GPU` 固定设备索引，开启 `RENDERER_FLAG_USE_VK | RENDERER_FLAG_USE_EXTERNAL_BLOB` 并暴露 `CAPSET_GFXSTREAM_VULKAN`（3）与 `HOST_CAP_VULKAN`。
3. **客体 ICD 与宿主后端契约**：客体 `libasl.graphics.vulkan.so`（`3rdparty/mesa`）落实硬件能力硬校验、显式同步零拷贝 Wayland WSI（`WSI_WL_BUFFER_NATIVE` + `wp_linux_drm_syncobj_v1` + `vk_drm_syncobj`）与零拷贝 X11/XCB DRI3 WSI（开启 `HAVE_X11_DRM`，并按 `fstat` 设备主次号匹配非 PCI `virtio-gpu` 节点保持 `same_gpu = true` 直扫原生图像）、`vkFlush/InvalidateMappedMemoryRanges` 联动 `DMA_BUF_IOCTL_SYNC` 以及普通对象异步重置（`*AsyncGOOGLE`，外部 `SYNC_FD` 围栏保持同步）。宿主 `3rdparty/gfxstream` 启用 `NativeTextureDecompression = true`（ETC2/ASTC 直通）、单线程异步 `glBufferData`、非 `VIRGL_BIND_LINEAR` 惰性线性暂存分配、`GLEScontext` 析构零 `EGL mtrack` 泄漏与 Vulkan 1.1 `vkQueueSubmit2` 降级（树内接缝主题与基线查法见[上游子模块分支](../../development/forks.md#当前分支基线总览)）。

4 份预编译开源 Vulkan 驱动按驱动家族拆分为 3 个独立纯原生分包（`feature_deps = []`、`android:hasCode="false"`、`include_in_monolithic = False`，许可隔离见[第三方依赖](../../development/third-party.md)，精确版本与摘要单一声明于 [`remote_deps.MODULE.bazel`](../../../bazel/overlays/remote_deps.MODULE.bazel) 与 [`MODULE.bazel.lock`](../../../MODULE.bazel.lock)），运行时直接从 Split APK `lib/arm64-v8a/` 16 KiB 对齐条目 mmap 加载，全程零落盘；自定义导入（`VulkanDriverStore.importFromFile`）支持 `.adpkg.zip`/`.zip`（≤ 16 文件、流式上限 128 MiB，经 `ZipArchiveInspector.assertNoSymlinks` 基于 Rust `zip` 校验零符号链接）或裸 `.so`，经 `Elf64Inspector`（`libasl.foundation.jni.so`，Rust `goblin` 0.8 `#![deny(unsafe_code)]`）强检 AArch64 `ET_DYN` ELF64、16 KiB `PT_LOAD` 对齐及 `vk_icdGetInstanceProcAddr`/`HMI` 导出：

| 内置 ID | 目标 GPU 家族 | 主库与 `DT_SONAME` | 导出符号 | 真实最低 API | 可选分包 |
| --- | --- | --- | --- | --- | --- |
| `builtin:turnip` | Adreno 6xx / 7xx / 8xx | `libvulkan_freedreno.so`（同文件名） | `HMI` | API 30+（`@LIBC_R`） | `graphics_turnip` |
| `builtin:panvk` | Arm Mali v6–v14 Bifrost / Valhall / CSF | `libvulkan_panfrost.so`（同文件名） | `vk_icdGetInstanceProcAddr`、`HMI` | API 29+（`LIBC_P`） | `graphics_panvk` |
| `builtin:panvk-bifrost` | Arm Mali Bifrost JM G76 / G72 / G52（含 Kirin） | `libvulkan_panfrost_bifrost.so`（`libvulkan_panfrost.so`） | `vk_icdGetInstanceProcAddr`、`HMI` | API 29+（`LIBC_P`） | `graphics_panvk` |
| `builtin:radv-xclipse` | Samsung Exynos Xclipse 920–960 | `libvulkan_radeon.so`（同文件名） | `vk_icdGetInstanceProcAddr`、`HMI` | API 30+（`@LIBC_R`） | `graphics_radv` |

`builtin:turnip` 与 `builtin:radv-xclipse` 的真实 bionic ELF 符号下限均为 API 30（15 项 `@LIBC_R` C11 线程符号），`VulkanDriverCatalog` 与 UI 按此精确校验，阻止 API 29 触发 `dlopen` 失败并兼容 Android 12/13 设备。

### 桌面 OpenGL 双路径（MobileGlues 与 Zink）

| 客体路径 | 选择方式 | 链路 |
| --- | --- | --- |
| **GLES 直通**（默认） | 不设置 `ASL_GL_BACKEND` | GLES → gfxstream GLES 编码（`virtio-gpu-asg`）→ 宿主 GLES 转译器 → 原厂 GLES |
| **MobileGlues**（默认桌面 GL） | 不设置 `ASL_GL_BACKEND` | 桌面 GL 4.0 → MobileGlues 翻译为 GLES 3.2 → GLES 直通 |
| **Zink**（桌面 GL 与 GLES） | `-e ASL_GL_BACKEND=zink` | GL 4.6（Core/Compat）/ GLES 3.2 → Mesa Zink → gfxstream Vulkan（ASG）→ 宿主 Vulkan 驱动 |

- **Zink 准入（`HOST_CAP_ZINK`）**：`ASL_GL_BACKEND` 仅接受 `zink`，其他值或宿主未置位 `HOST_CAP_ZINK` 直接报错。`pixel::validate_zink_capable` 要求：Vulkan ≥ 1.1 且支持 `logicOp`、`VK_EXT_transform_feedback`、`VK_EXT/KHR_robustness2`（`nullDescriptor`），以及 `VK_KHR_timeline_semaphore`、`VK_EXT_scalar_block_layout`、`VK_KHR_create_renderpass2`（或驱动达 Vulkan ≥ 1.2）。Zink 展开 GL 为 Vulkan 转发，GLES 场景慢于直通，仅作需要 GL 4.1+ 或 GLX 应用的显式选项；无 Wayland/X11 显示服务器的纯离屏容器需显式设置 `EGL_PLATFORM=surfaceless`。
- **MobileGlues 符号隔离与惰性激活**：以 `-DMG_NO_PUBLIC_EGL` 编译避免与 `libasl.graphics.egl.so` 冲突，仅在应用显式调用 `eglBindAPI(EGL_OPENGL_API)`、请求 `EGL_OPENGL_BIT` 或 `glXGetProcAddress` 时激活，被动 `DT_NEEDED: libGL.so.1` 的纯 GLES/Vulkan 程序保持零开销；`lib/private/libGLESv3_CM.so` 保持指向 `libGLESv2_emulation.so` 的符号链接供 MobileGlues 动态加载底层 GLES 入口。只读 `config.json` 位于 `/mnt/asl/opt/graphics/share/mobileglues`，可写着色器缓存默认 32 MiB（按 4 条/1 s 原子落盘至 `${XDG_CACHE_HOME:-$HOME/.cache}/mobileglues`）。SPIRV-Cross 转换后自动还原 Qt 6 `qsb` 使用的 `_23`/`_m0` 等保留名 uniform 标识符。

### Box64 x86_64 图形栈隔离

- **专用隔离目录**：`/mnt/asl/opt/graphics/lib/xta64/` 存放专供 Box64/Box32 `dlopen` 包装层使用的 ARM64 Vulkan、Wayland、X11、XCB 与 VA-API 运行库闭包，由 `/mnt/asl/opt/xta64/boot` 的 `DT_RPATH`（`/mnt/asl/opt/glibc/lib:/mnt/asl/opt/graphics/lib/xta64`）自发现，不污染 ARM64 `LD_LIBRARY_PATH`；配置位于 `/mnt/asl/opt/xta64/etc/box64rc`。
- **原生库桥接**：Box64 直接将 x86_64 应用的 `libEGL`/`libGLESv2`/`libGL`/`libvulkan`/`libwayland-client` 桥接至 `/mnt/asl/opt/graphics/lib/` 下的 ARM64 硬件库，避免误载容器内软件 Mesa（`llvmpipe`/`lavapipe`）。

## 能力边界与产物审计

- **非 blob `B8G8R8A8`/`B8G8R8X8` 的 Vulkan 边界**：`wlroots`/`phoc` 通过非 blob `RESOURCE_CREATE_3D` 分配的 `XRGB8888`/`ARGB8888` `ColorBuffer` 在宿主直接走标准 NDK `R8G8B8A8_UNORM` AHB 直扫 Tier 1 Overlay，不支持经 `VkImportColorBufferGOOGLE` 导入 Vulkan（触发即快失败）；Vulkan WSI 与跨 API Vulkan 消费者走 `RESOURCE_CREATE_BLOB` 或 `ABGR8888`/`XBGR8888`。
- **全桌面 Zink 与混合模式的 HWC 直扫边界**：`wlroots` 系合成器（如 `phoc`）在全桌面启用 `ASL_GL_BACKEND=zink` 时，经 `libgbm_zink.so` 申请 `XRGB8888` 扫描输出并通过 `ColorBufferVk` 分配非 NDK 的 `HAL_PIXEL_FORMAT_BGRA_8888`（格式 `5`）AHB；`SurfaceControlPresenter` 按契约拒绝将格式 `5` 直交硬件 Overlay（规避部分 HWC R/B 通道互换）并路由至 `AslFallback`。桌面场景推荐使用混合模式：合成器运行在原生 `libasl.graphics.{egl,gbm}.so` 上直达 Tier 1 HWC `AslLayer-0`（`DEVICE`），仅对需要 OpenGL 4.1+ 或 GLX 的 3D 应用按进程设置 `ASL_GL_BACKEND=zink`。
- **客体包与宿主库门禁**：全仓统一质量门（详见[质量门禁与审计](../../development/quality.md)与[构建指南](../../development/building.md)）对客体与宿主图形产物强制校验以下不变量：
  - **客体库（`guest/graphics/pack_bundle.py`）**：AArch64 ELF64、GLIBC 上限 ≤ `2.38`、零 `DF_STATIC_TLS`、仅用 `DT_RPATH`、准确 `DT_SONAME` 与符号隔离（`libmobileglues.so` 零 `egl*`、`libasl.graphics.egl.so` 零 `gl*`、`libasl.graphics.vulkan.so` 仅导出 `vk_icd*`）；`libEGL_emulation.so` 与 `libGLESv{1_CM,2}_emulation.so` 以 `-Wl,-Bsymbolic-functions` 链接并在门禁中禁止内部 `egl*`/`gl*` 产生可介入 `R_AARCH64_JUMP_SLOT` 重定位，运行时仅以 `RTLD_NOW | RTLD_LOCAL`（无 `RTLD_DEEPBIND`）加载以兼容 `mozjemalloc`/`PartitionAlloc` 等进程全局分配器；Zink 库零动态 C11 线程符号且 `libgallium_zink.so` 必带 `NT_GNU_BUILD_ID`。客体 VA-API 驱动独立归属 `guest/codec/` 单独审计。
  - **宿主库与可选驱动分包（`android_elf_audit` + `apk_audit_test`）**：`split_graphics` 携带的 7 个宿主库与 `base` 共享的 `libyuv.so` 全部满足 16 KiB `PT_LOAD` 对齐与 API 29 符号闭包；分属 `graphics_{turnip,panvk,radv}` 的 4 份预编译开源 Vulkan 驱动同样经私有 `vendor_native_stub` 逐一通过 16 KiB 对齐、无 `DF_STATIC_TLS` 与 `HMI`/`vk_icdGetInstanceProcAddr` 导出审计，并满足 `ZIP_STORED` 16 KiB 数据偏移直映要求。

图形基准与真机实测见[GPU 基准](../../results/gpu.md)与[桌面实测](../../results/desktop.md)，构建与单测入口见[测试与工具索引](../../testing/overview.md)。
