# 渲染栈（Vulkan / 桌面 OpenGL / EGL / GBM / Box64）

[文档目录](../../README.md) · [显示与图形架构](architecture.md) · [原生桌面与输入法接入](desktop.md) · [硬件视频编解码](../media/codec.md) · [真机性能与开销](../../results/graphics-and-desktop.md) · [术语表](../../guide/glossary.md)

> 对应代码：`guest/graphics/` · `runtime/display/rust/server/` · `bindings/adrenotools/`

**客体图形包 `/mnt/asl/opt/graphics/` 通过标准 Linux 动态库 SONAME 提供完整的硬件加速渲染栈，包括硬件 Vulkan 1.1–1.4、桌面 OpenGL 双后端（默认 MobileGlues GL 4.0 与按需启用的 Mesa 27.0-devel Zink GL 4.6）、OpenGL ES 3.2/3.1/2.0/1.1、EGL 1.5 与 GBM。** 同时为 Box64 x86_64 客体提供独立的符号与库路径隔离；宿主分层呈现与同步契约见[显示与图形架构](architecture.md)。

```mermaid
flowchart LR
    subgraph Guest["容器客体渲染路径（/mnt/asl/opt/graphics/）"]
        X64["5. Box64/Box32 x86·x64 应用<br/>lib/xta64/ 隔离桥接"] -.->|"ARM64 库 wrapping"| GLES & MG & ZINK & VK
        GLES["1. GLES 应用（默认）<br/>libasl.graphics.{egl,gbm}.so · libGLESv2_emulation.so"]
        MG["2. 桌面 GL 应用（默认）<br/>MobileGlues GL 4.0"]
        ZINK["3. 桌面 GL / GLES（ASL_GL_BACKEND=zink）<br/>Mesa Zink GL 4.6"]
        VK["4. Vulkan 1.1–1.4 应用<br/>libasl.graphics.vulkan.so（Mesa ICD）"]
        MG -->|"GL→GLES"| GLES
        ZINK -->|"GL→VK"| VK
    end
    subgraph Host["宿主 DisplayRole（无头 libgfxstream_backend.so）"]
        GLES_ASG["GLES ASG 共享环<br/>宿主 GLES 转译器"]
        ASG["Vulkan ASG 共享环<br/>宿主 Vulkan 驱动（系统 / Turnip）"]
        AHB["AHardwareBuffer<br/>COMPOSER_OVERLAY 零拷贝导出"]
    end
    GLES --> GLES_ASG --> AHB
    VK --> ASG --> AHB
```

## 客体图形 API 与库映射

客体目录 `/mnt/asl/opt/graphics/lib/` 在 EROFS 镜像中原生存储标准 SONAME 符号链接，内部私有实现库隔离在 `lib/private/` 下，并由 `$ORIGIN` `DT_RPATH` 自发现：

| API | 标准 SONAME | 实际实现 | 核心能力与说明 |
| --- | --- | --- | --- |
| Vulkan 1.1–1.4 | `libasl.graphics.vulkan.so`（ICD） | `@mesa` gfxstream Vulkan ICD + Wayland / X11 DRI3 WSI | 由 `asl_icd.aarch64.json` 声明 `api_version = "1.4.0"`，仅在宿主探测到真实硬件 Vulkan ≥ 1.1 时启用 |
| 桌面 OpenGL（默认） | `libGL.so{,.1}` / `libOpenGL.so{,.0}` | `3rdparty/mobileglues`（`rosetta` fork，`libmobileglues.so`） | 提供 OpenGL 4.0（经 `mg_egl_dispatch()` 路由），GL 命令翻译为 GLES 3.2 后经 gfxstream 转发到宿主原厂 GLES 驱动；按后端能力自动启用 `GL_ARB_buffer_storage`（映射为 `GL_EXT_buffer_storage` 零拷贝持久缓冲）与 `EGL_KHR_create_context_no_error`，命中原生多绘制（`MultiBaseVertex` / `MultiIndirect`）并缓存着色器/程序/上限与 pack 状态以消除热路径冗余同步查询 |
| 桌面 OpenGL（显式启用） | `libGL.so.1` / `libOpenGL.so.0` / `libGLX.so{,.0}` / `libEGL.so.1` / `libGLESv2.so.2` / `libGLESv1_CM.so{,.1}` / `libgbm.so.1` | 无 LLVM 编译的 Mesa 27.0-devel Zink（`lib/zink/private/` 实际二进制 + `lib/zink/` SONAME 软链） | 容器设置 `ASL_GL_BACKEND=zink` 且宿主置位 `HOST_CAP_ZINK` 时启用，提供 OpenGL 4.6 Core/Compat、Wayland EGL 与 X11/XCB DRI3 GLX；同进程 GLES 也随 Mesa EGL 走 Zink |
| EGL 1.5 | `libEGL.so{,.1}` | `guest/graphics/egl`（`libasl.graphics.egl.so`） | `wayland`/`gbm`/`device`/`surfaceless` 平台、EGL 1.5 核心 Sync、惰性 6 槽 Wayland 交换链、`EGL_EXT_buffer_age`、DMA-BUF 导入、`EGL_ANDROID_native_fence_sync`、`EGL_KHR_create_context_no_error`（不支持时按规范返回 `EGL_BAD_ATTRIBUTE`）、`EGL_LOSE_CONTEXT_ON_RESET` 与 `ABGR8888`/`XBGR8888` GBM visual ID 协商 |
| GBM | `libgbm.so{,.1}` | `guest/graphics/gbm`（`libasl.graphics.gbm.so`） | 4-slot `gbm_surface`、9 种 AHB 探测格式、`EGL_PLATFORM_GBM_KHR` 零拷贝 DMA-BUF 导出 |
| OpenGL ES 3.x / 2.0 / 1.1 | `libGLESv2.so{,.2}`、`libGLESv1_CM.so{,.1}` | `3rdparty/gfxstream` 客体库（`libGLESv2_emulation.so` 直接软链） | 端到端直通硬件 GLES 3.2（含全部 33 项 ES 3.2 核心入口）、按宿主能力透传原生扩展与硬件 ETC2/ASTC 压缩纹理、异步 `rcDestroySyncKHRAsync` 及按需零拷贝 AHB `GL_EXT_buffer_storage`（细目见下文） |

### GLES 3.2 扩展透传与零拷贝 `GL_EXT_buffer_storage`

- **原生扩展透传（按宿主支持动态开启）**：覆盖 `GL_EXT_multi_draw_arrays`、`GL_EXT_multi_draw_indirect`、`GL_EXT/OES_draw_elements_base_vertex`（单包 ASG 编码 + 宿主循环回退）、`GL_EXT_copy_image`、`GL_OES_sample_shading`、`GL_EXT_clip_control`、`GL_EXT_blend_func_extended`、`GL_EXT_disjoint_timer_query`、`GL_NV_polygon_mode`、`GL_EXT_depth_clamp`、`GL_EXT_sRGB_write_control`、`GL_EXT_multisample_compatibility`、`GL_EXT_clip_cull_distance`、`GL_EXT_texture_border_clamp`、`GL_EXT_texture_norm16`、`GL_EXT_texture_query_lod`、`GL_QCOM_texture_lod_bias`、`GL_OES_EGL_image`、`GL_EXT_unpack_subimage`、`GL_OES_mapbuffer`（含 `glGetBufferPointervOES`）、`GL_KHR_no_error` 与 `GL_KHR_texture_compression_astc_ldr`。
- **跨进程零拷贝 `GL_EXT_buffer_storage`**：启动时经独立原生 EGL 硬件一致性探针校验通过后，在 ES 3.1+ 上按单缓冲页对齐 `AHardwareBuffer(BLOB)` + `glBufferStorageExternalEXT` 暴露（配额上限 64 个 / 256 MiB，可通过 `ASL_DISABLE_EXTERNAL_BUFFER_STORAGE=1` 关闭，不支持设备静默不暴露）。

## 硬件 Vulkan 与 WSI

宿主 `probe::probe_hardware_vulkan()`（`runtime/display/rust/server/src/probe/vulkan.rs`，基于 `ash` 动态装载，不手写裸 Vulkan FFI 符号绑定）在 `DisplayRole` 启动时探测硬件物理设备（拒绝一切 `VK_PHYSICAL_DEVICE_TYPE_CPU` 与软件驱动名称）：

1. **默认路径**：调用 `ash::Entry::load()` 加载系统 `libvulkan.so`，完全不加载 `libadrenotools.so`；
2. **自定义宿主 Vulkan 驱动（`dev.asl.display.vulkan-driver`）**：容器额外声明 `dev.asl.display.vulkan-driver=<宿主 .so 绝对路径>`（如 Mesa Turnip `vulkan.ad07xx.so`）时，按三步加载并核验（文件缺失、损坏或探测失败均直接报错）：
   - 定位 `libmain_hook.so` 目录（兼容传统 `nativeLibraryDir` 与 `extractNativeLibs="false"` 下的 `<apkPath>!/lib/arm64-v8a`），经 `//bindings/adrenotools`（`asl_adrenotools::open_libvulkan()`）按需 `dlopen("libadrenotools.so")` 打开隔离 `libvulkan.so` 句柄并由 `ash::Entry::from_static_fn` 绑定；
   - 枚举设备后核对 `/proc/self/maps` 确已映射目标驱动文件的 `(dev_major, dev_minor, ino)`，杜绝上游 `libadrenotools` 静默回退到系统驱动；
   - 经 `asl_gfxstream_set_vulkan_loader()` 将同一句柄注入 `libgfxstream_backend.so` 复用。
3. **硬件准入与导出**：要求物理设备类型为 `INTEGRATED_GPU` 或 `DISCRETE_GPU`，API 版本 ≥ **1.1**，存在 `VK_QUEUE_GRAPHICS_BIT` 队列，且支持全部 5 项 Android AHB 零拷贝扩展（`VK_ANDROID_external_memory_android_hardware_buffer`、`VK_KHR_dedicated_allocation`、`VK_KHR_get_memory_requirements2`、`VK_KHR_external_memory`、`VK_EXT_queue_family_foreign`）；探测通过后以 `ANDROID_EMU_VK_SELECT_GPU` 固定物理设备索引，开启 `RENDERER_FLAG_USE_VK | RENDERER_FLAG_USE_EXTERNAL_BLOB`，并在 Kumquat 暴露 `CAPSET_GFXSTREAM_VULKAN`（3）与 `HOST_CAP_VULKAN`。

客体 `libasl.graphics.vulkan.so` 通过 `3rdparty/mesa`（`rosetta` fork，详见 [mesa 补丁](../../development/forks.md#3rdpartymesa)）落地五项关键契约：

- **硬件能力硬校验**：强制核对 `CAPSET_GFXSTREAM_VULKAN`，无硬件 Vulkan 时直接返回不可用；
- **全链路显式同步零拷贝 WSI**：Wayland WSI 启用 `WSI_WL_BUFFER_NATIVE`（`zwp_linux_dmabuf_v1`）与 `wp_linux_drm_syncobj_v1` + `vk_drm_syncobj`（无 `wait_before_present` CPU 停顿）；同时编译开启 X11/XCB DRI3 WSI（`VK_KHR_xcb_surface` / `VK_KHR_xlib_surface`），支持 `Xwayland` 下的 Vulkan 应用；
- **非一致内存缓存一致性**：`vkFlushMappedMemoryRanges` / `vkInvalidateMappedMemoryRanges` 对导出 DMA-BUF FD 调用 `DMA_BUF_IOCTL_SYNC`，保证 `HOST_VISIBLE | HOST_CACHED` 读写一致；
- **异步对象重置与外部围栏保序**：通过 `vulkanCapset::hasAsyncResets` 对普通 `vkReset{Fences,CommandPool,DescriptorPool,Event}` 启用无回包 `*AsyncGOOGLE` 编码与 `AddressSpaceStream` Type-1 及时冲刷，同时对外部 `SYNC_FD` 围栏保留同步重置，避免与跨通道 `GFXSTREAM_CREATE_EXPORT_SYNC_VK` 竞态；
- **最小容器自足回退**：`libasl.graphics.vulkan.so` 与 Mesa Zink/gfxstream 客体库声明标准 `DT_NEEDED`（`libdrm.so.2`、`libz.so.1`、`libwayland-client.so.0` 与 `libxcb*.so`），并在 `lib/private/` 与 `lib/xta64/` 随包提供单份回退库——完整容器经 glibc SONAME 去重优先共享系统库，无系统库的最小容器自动回落到随包库。

宿主端通过 `3rdparty/gfxstream`（`rosetta` fork，逐提交清单见 [gfxstream 补丁](../../development/forks.md#3rdpartygfxstream)）承接四类关键能力：

- **GLES 3.2 与跨 API AHB 互操作**：端到端 GLES 3.2 编解码/宿主转译、18 项原生扩展与 `GL_EXT_buffer_storage` 透传、Android AHB→EGLImage 零拷贝跨 API 互操作，以及无头 `COMPOSER_OVERLAY` AHB 导出（非 blob `B8G8R8A8`/`B8G8R8X8` 统一走标准 NDK `R8G8B8A8_UNORM` AHB 并由 `ColorBufferGl` 处理 CPU 字节序转换）；
- **隔离共享组与压缩纹理**：按客体共享组隔离宿主原生 EGL 共享组与跨组 `EGLImage`/`EGLSyncKHR` 同步，启用 `NativeTextureDecompression = true` 直通硬件 ETC2/ASTC；
- **ASG 共享环与同步**：2 MiB / 256 KiB ASG 环、对称宿→客 `eventfd` 唤醒与 GL/VK 原生 `sync_file` Out-Fence；
- **Vulkan 兼容适配**：GL+VK 共存内存 flush 保护、Vulkan 1.1 `vkQueueSubmit2` 降级、外部预打开 `libvulkan.so` 注入（`setVulkanLibraryHandle`）以及未绑定 AHB 的 deferred stride 补全（兼容 Turnip）。

**非 blob `B8G8R8A8`/`B8G8R8X8` 的 Vulkan 边界**：`wlroots`/`phoc` 通过非 blob `RESOURCE_CREATE_3D` 分配的 `XRGB8888`/`ARGB8888` `ColorBuffer` 在 Android GLES 宿主侧跳过 `ColorBufferVk`、直接分配标准 NDK `R8G8B8A8_UNORM` AHB，从而直通 Android HWC Tier 1 硬件叠加层（零 `AslFallback`）；该类非 blob `B8G8R8A8` 缓冲不支持再通过 `VkImportColorBufferGOOGLE` 导入 Vulkan（触发时宿主直接快失败；纯 Vulkan WSI 与跨 API Vulkan 消费者走 `RESOURCE_CREATE_BLOB` 或 `ABGR8888`/`XBGR8888`）。

## 桌面 OpenGL 双路径（MobileGlues 与 Zink）

默认所有 GL/GLES 都经 gfxstream 转发到宿主原厂 GLES 驱动；Zink 只在容器显式选择时启用，不允许软件光栅回退：

| 客体路径 | 选择方式 | 链路 |
| --- | --- | --- |
| **GLES 直通**（GLES 程序，默认） | 不设置 `ASL_GL_BACKEND` | GLES → gfxstream GLES 编码（`virtio-gpu-asg`）→ 宿主 GLES 转译器 → 原厂 GLES |
| **MobileGlues**（桌面 GL 程序，默认） | 不设置 `ASL_GL_BACKEND` | 桌面 GL 4.0 → MobileGlues 翻译为 GLES 3.2（`libasl.graphics.egl.so` `eglBindAPI(EGL_OPENGL_API)` 路由至 `mg_egl_dispatch()`）→ GLES 直通 |
| **Zink**（桌面 GL 与 GLES） | `-e ASL_GL_BACKEND=zink` | GL 4.6 / GLES 3.1 → Mesa Zink → gfxstream Vulkan（ASG）→ 宿主 Vulkan 驱动 |

`ASL_GL_BACKEND` 只接受 `zink`，其他值与宿主未置位 `HOST_CAP_ZINK` 时的 `zink` 都在容器启动或 `docker exec` 时报错。`HOST_CAP_ZINK` 由 `pixel::validate_zink_capable` 判定：Vulkan ≥ 1.1；`VK_EXT/KHR_robustness2(nullDescriptor)`；`VK_KHR_timeline_semaphore(timelineSemaphore)`（或 Vulkan ≥ 1.2）；`VK_EXT_scalar_block_layout(scalarBlockLayout)`（或 Vulkan ≥ 1.2）；`VK_KHR_create_renderpass2`（或 Vulkan ≥ 1.2）；`VK_EXT_transform_feedback`；`VkPhysicalDeviceFeatures.logicOp`。Adreno 619 原厂 Vulkan `1.1.128` 不满足；换装 Turnip（`dev.asl.display.vulkan-driver`）后满足。Zink 的 GL 调用要先展开为 Vulkan 再逐条编码转发，GLES 场景明显慢于 GLES 直通，因此只作为需要 GL 4.1+ 的程序的显式选项。

`libmobileglues.so` 以 `-DMG_NO_PUBLIC_EGL` 编译，避免与 `libasl.graphics.egl.so` 发生 `egl*` 符号冲突；只读 `config.json` 默认从 `/mnt/asl/opt/graphics/share/mobileglues` 发现，可写持久化 GLSL 着色器缓存（默认 32 MiB，可在 `config.json` 中显式设为 `0` 关闭，4 条/1 s 按进程 PID 原子 `.new.<pid>` 落盘）自动落盘到 `${XDG_CACHE_HOME:-$HOME/.cache}/mobileglues`（`asl-desktop-session` 同步创建并导出 `MG_DIR_PATH`）。在 `libasl.graphics.egl.so` 与 `libmobileglues.so` 两侧均按需惰性激活：仅当应用显式调用 `eglBindAPI(EGL_OPENGL_API)`、请求 `EGL_OPENGL_BIT` 配置或调用 `glXGetProcAddress` 时才初始化 MobileGlues，被动通过 `DT_NEEDED: libGL.so.1` 链接它的纯 GLES/Vulkan 程序（如经 GStreamer 间接链接 `libGL.so.1` 的 GTK4 应用）保持零 MobileGlues 开销并直走 GLES 通路。

MobileGlues 的 GLSL 转换经 glslang → SPIR-V → SPIRV-Cross。SPIRV-Cross 会把 `_23`、`_m0` 这类它自己保留的名字改写为 `_RESERVED_IDENTIFIER_FIXUP_*`，而 Qt 6 `qsb` 生成的 GLSL 正是用这类名字声明 uniform 块实例并按名 `glGetUniformLocation("_23.opacity")` 查询；转换后把出现在原始源码里的此类名字还原（同名的 SPIRV-Cross 临时变量先改到不冲突的 `_mg_spv*`），否则 QtQuick 的不透明度与颜色 uniform 全部取不到、纹理与文字绘制结果为全透明。

### 宿主 GLES 上下文容量与按客体共享组隔离

当宿主 EGL 驱动同时支持 `EGL_KHR_image_base`、`EGL_KHR_gl_texture_2D_image`、`EGL_KHR_fence_sync` 与 `EGL_KHR_wait_sync` 时，gfxstream 宿主 EGL 转译器按客体共享组隔离宿主原生共享组：仅共享同一个客体 `ShareGroup` 的上下文才共用一个宿主原生 EGL 共享组，互不共享的客体应用（如桌面合成器、Shell 与各个 Qt/GTK 窗口）各自创建独立原生共享组，不再挂在单一全局 `m_globalSharedContext` 下。

- **解除单共享组 32 上下文硬上限**：Adreno 619 原厂驱动单个共享组最多容纳 32 个上下文，但独立共享组上限在 120 个以上。隔离后在 Adreno 619 上通过 `graphics` 回归门禁 `context_capacity` 48/48 并发独立上下文验证，且 Plasma Mobile 同时运行 `kwin_wayland`、`plasmashell`、`dolphin`、`kalk`、`qmlkonsole` 与 `kwrite` 时零 `EGL_BAD_ALLOC`、零软件回退；
- **跨共享组图像与同步**：`ColorBuffer` 的 AHB `EGLImage` 与 `eglCreateImageKHR(EGL_GL_TEXTURE_2D_KHR)` 均通过宿主原生 `EGLImage` 在不同原生共享组间直接互操作；跨组 `EGLSyncKHR`、`eglSetImageFenceANDROID`/`eglWaitImageFenceANDROID` 转为宿主原生 `EGLSyncKHR` 围栏；`GLsync` 与离屏 PBuffer RBO 延迟回收队列均按 `ShareGroup` 隔离；
- **显式失败与回退**：当宿主驱动缺少上述 4 项扩展时，自动回落到单全局共享组路径；若原厂 `eglCreateContext` 仍失败，转译器如实向客体返回 `EGL_BAD_ALLOC` 并在日志中给出错误码与当前存活原生上下文数。

## EGL / GBM / GLES 关键设计

- **惰性 6 槽 Wayland 交换链与 `EGL_EXT_buffer_age`**：`libasl.graphics.egl.so` 按需分配最多 6 槽交换链（`MAX_SWAPCHAIN_SLOTS = 6`；低帧率与 Tier 2 仅分配 2–4 槽，Tier 1 120 Hz 不限帧模式按需扩展至 6 槽覆盖 SurfaceFlinger ~2 个 VSYNC 异步 `OnComplete` 管线），配合 `wp_linux_drm_syncobj_v1` 硬件 release fence 与按帧序号维护的 `EGL_EXT_buffer_age`（`frame_seq - last_submitted + 1`），支撑 GTK4/KWin 增量重绘与精确 `damage_buffer` 裁剪；
- **4 槽 GBM 交换链与 `ABGR8888` 协商**：`libasl.graphics.gbm.so`（`gbm_surface`）保持 4 槽并同样维护 `EGL_EXT_buffer_age`；GBM 8-bit 配置默认返回 `ABGR8888`/`XBGR8888` `EGL_NATIVE_VISUAL_ID`，使 KWin 6 等现代合成器直接输出原生 NDK `R8G8B8A8_UNORM`/`R8G8B8X8_UNORM` AHB 直达 Tier 1 `AslLayer-0`；
- **`$ORIGIN` 自发现与标准配置评分**：`libasl.graphics.egl.so` 通过 `dladdr` + `$ORIGIN` 相对路径定位私有依赖，不硬编码绝对路径；`eglChooseConfig` 在筛选离屏/窗口配置时按 EGL 1.5 规范排序并兼容 Adreno 默认 `depth=24, stencil=8` 配置，使未修改的原版 `glmark2` / `glmark2-es2-wayland` 零额外参数开箱运行；
- **全格式 DMA-BUF 协商**：`eglQueryDmaBufFormatsEXT` / `eglQueryDmaBufModifiersEXT` 暴露 9 种 AHB 支持格式（含 `NV12` 与 `P010`），供 `labwc`、`mpv` 与 `Xwayland` glamor 零拷贝导入 3D 与硬件视频解码纹理；3D `ColorBuffer` 保持 `DRM_FORMAT_MOD_INVALID` 以保留宿主 GPU 硬件 UBWC 压缩（不强切 `DRM_FORMAT_MOD_LINEAR`）。

## Box64 x86_64 图形栈隔离

运行 x86_64 容器（`guest/xta64/` + `@box64_src`）时，ARM64 图形运行闭包与容器内 ARM64 `LD_LIBRARY_PATH` 严格隔离：

- `/mnt/asl/opt/graphics/lib/xta64/` 存放专供 Box64 `dlopen` 包装层使用的 **ARM64** Vulkan/Wayland/X11/XCB/VA-API 运行库闭包（`libvulkan.so.1`、`libX11.so.6`、`libxcb*.so`、`libva*.so` 等），由 `/mnt/asl/opt/xta64/boot` 自身的 `DT_RPATH`（`/mnt/asl/opt/glibc/lib:/mnt/asl/opt/graphics/lib/xta64`）自发现解析，不污染 ARM64 容器的 `LD_LIBRARY_PATH`（Box64 配置文件单独位于 `/mnt/asl/opt/xta64/etc/box64rc`）；
- Box64 原生库封装层直接将 x86_64 应用的 `libEGL`/`libGLESv2`/`libGL`/`libvulkan`/`libwayland-client` 调用桥接到 `/mnt/asl/opt/graphics/lib/` 下的 ARM64 硬件运行库，既复用全部硬件 GLES / MobileGlues / Zink / Vulkan 零拷贝路径，又避免 x86_64 应用误载入容器内软件 Mesa (`llvmpipe`/`lavapipe`)。

## 构建与产物审计

全部客体图形组件（`guest/graphics/`、`3rdparty/gfxstream` 客体库、无 LLVM `@mesa` Vulkan ICD 与 Zink、`3rdparty/mobileglues`）与宿主显示库（`runtime/display/rust/{server,client}`）由仓库根单一 Bazel 构建统一产出并受门禁审计（客体 VA-API 驱动 `libasl.codec.vaapi.so` 独立归属 `guest/codec/` 并在 `//guest/codec:asl_vaapi_so_audited` 单独审计）：

```sh
bazel build //guest/graphics:payload //guest/codec:payload                            # 客体图形与独立 VA-API 编解码包
bazel build //runtime/display/rust/server:libgfxstream_backend_so //runtime/display/rust/server:asl_display_so
bazel test //guest/graphics/... //guest/codec/... //runtime/display/...              # 单测、Clippy、符号与 16 KB 对齐审计
```

- **客体包校核（`guest/graphics/pack_bundle.py` 与 `//guest/codec:asl_vaapi_so_audited`）**：基于固定 Debian ARM64 sysroot（`@linux_arm64_gnu_sysroot`）构建，强制校验四类不变量：
  - **二进制与装载兼容**：AArch64 ELF64、GLIBC 符号上限 ≤ `2.38`、无 `DF_STATIC_TLS`（保证 `dlopen` 与 Box64 动态装载）、只用 `DT_RPATH`（禁用 `DT_RUNPATH`），并强制校验 `DT_SONAME`（`libasl.graphics.egl.so`、`libasl.graphics.vulkan.so` 与文件名一致，`libasl.graphics.gbm.so` 保持 `libgbm.so.1`；`guest/codec` 的 `libasl.codec.vaapi.so` 链接时设置 `-soname,libasl.codec.vaapi.so`）；
  - **符号隔离**：`libmobileglues.so` 零 `egl*` 符号、`libasl.graphics.egl.so` 零 `gl*` 符号、`libasl.graphics.vulkan.so` 仅导出 `vk_icd*`、`guest/codec` 的 `libasl.codec.vaapi.so` 导出 `__vaDriverInit_1_*`；
  - **Zink 专项**：零动态 C11 线程符号（`mtx_*`/`cnd_*`/`thrd_*`/`tss_*`——Mesa 自带仿真与 glibc `<threads.h>` 返回码不同，`libgbm`/`libGL`/`dri_gbm` 按上游 `gbm-symbols.txt`/`libgl-symbols.txt` 裁剪只导出公开 ABI），且 `libgallium_zink.so` 必带 `NT_GNU_BUILD_ID`（供着色器磁盘缓存作键）；
  - **零重复静态嵌入**：`libdrm.so.2` 与 `libz.so.1` 为全包唯一提供方。
- **宿主库审计（`android_elf_audit` + `apk_audit_test`）**：强制校验显示域全部 8 个宿主库（`libgfxstream_backend.so`、`libyuv.so`、`libasl.display.so`、`libasl.display.client.so`、`liblinkernsbypass.so`、`libadrenotools.so`、`libhook_impl.so`、`libmain_hook.so`）全部 `PT_LOAD` 段满足 16 KB 页对齐（`p_align >= 0x4000`）、动态导入符号全部落在 Android API 29 stub 或同包声明库内，且共享库符号在整包 APK 中无重复定义。
