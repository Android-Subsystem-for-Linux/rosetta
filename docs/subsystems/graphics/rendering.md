# 渲染栈（Vulkan / 桌面 OpenGL / EGL / GBM / Box64）

[文档目录](../../README.md) · [显示与图形架构](architecture.md) · [原生桌面与输入法接入](desktop.md) · [硬件视频编解码](../media/codec.md) · [真机性能与开销](../../results/graphics-and-desktop.md) · [术语表](../../guide/glossary.md)

> 对应代码：`guest/graphics/` · `runtime/graphics/rust/server/` · `runtime/graphics/assets/` · `bindings/adrenotools/`

**客体图形包 `/mnt/asl/opt/graphics/` 通过标准 Linux SONAME 提供完整的硬件加速渲染栈，覆盖硬件 Vulkan 1.1–1.4、桌面 OpenGL 双后端、OpenGL ES 3.2/3.1/2.0/1.1、EGL 1.5 与 GBM。** 桌面 OpenGL 默认使用 MobileGlues（GL 4.0）并支持按需切换 Mesa 27.0-devel Zink（GL 4.6），同时为 Box64 x86_64 客体提供独立的符号与库路径隔离；宿主分层呈现与同步契约见[显示与图形架构](architecture.md)。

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
    subgraph Host["宿主 GraphicsService（无头 libgfxstream_backend.so）"]
        GLES_ASG["GLES ASG 共享环<br/>宿主 GLES 转译器"]
        ASG["Vulkan ASG 共享环<br/>宿主 Vulkan 驱动（系统 / Turnip / PanVK / RADV）"]
        AHB["AHardwareBuffer<br/>COMPOSER_OVERLAY 零拷贝导出"]
    end
    GLES --> GLES_ASG --> AHB
    VK --> ASG --> AHB
```

## 客体图形 API 与库映射

客体目录 `/mnt/asl/opt/graphics/lib/` 在 EROFS 镜像中原生存储标准 SONAME 符号链接，内部私有实现库隔离在 `lib/private/` 下，并由 `$ORIGIN` `DT_RPATH` 自发现：

| API | 标准 SONAME | 实际实现 | 核心能力与说明 |
| --- | --- | --- | --- |
| Vulkan 1.1–1.4 | `libasl.graphics.vulkan.so`（ICD） | `@mesa` gfxstream Vulkan ICD + Wayland / X11 DRI3 WSI | `asl_icd.aarch64.json` 声明 `api_version = "1.4.0"`，仅在宿主探测到硬件 Vulkan ≥ 1.1 时启用 |
| 桌面 OpenGL（默认） | `libGL.so{,.1}`、`libOpenGL.so{,.0}` | `3rdparty/mobileglues`（`libmobileglues.so`） | 提供 OpenGL 4.0，经 `mg_egl_dispatch()` 翻译为 GLES 3.2 走宿主原厂驱动；按后端能力启用持久缓冲、无错上下文与原生多绘制，并缓存着色器/上限/pack 状态消除热路径冗余查询 |
| 桌面 OpenGL（显式启用） | `libGL.so.1`、`libOpenGL.so.0`、`libGLX.so{,.0}`、`libEGL.so.1`、`libGLESv2.so.2`、`libGLESv1_CM.so{,.1}`、`libgbm.so.1` | 无 LLVM Mesa 27.0-devel Zink（`lib/zink/`） | 设置 `ASL_GL_BACKEND=zink` 且宿主置位 `HOST_CAP_ZINK` 时启用，提供 OpenGL 4.6 Core/Compat、Wayland EGL 与 X11/XCB DRI3 GLX；同进程 GLES 一并走 Zink |
| EGL 1.5 | `libEGL.so{,.1}` | `guest/graphics/egl`（`libasl.graphics.egl.so`） | 支持 `wayland` / `gbm` / `device` / `surfaceless` 平台、EGL 1.5 Sync、惰性 6 槽交换链、`EGL_EXT_buffer_age`、DMA-BUF 导入、原生围栏、`EGL_KHR_create_context_no_error`、`EGL_LOSE_CONTEXT_ON_RESET` 与 `ABGR8888` GBM visual ID 协商 |
| GBM | `libgbm.so{,.1}` | `guest/graphics/gbm`（`libasl.graphics.gbm.so`） | 4 槽 `gbm_surface`、9 种 AHB 探测格式、`EGL_PLATFORM_GBM_KHR` 零拷贝 DMA-BUF 导出 |
| OpenGL ES 3.x / 2.0 / 1.1 | `libGLESv2.so{,.2}`、`libGLESv1_CM.so{,.1}` | `3rdparty/gfxstream` 客体库（`libGLESv2_emulation.so` 软链） | 直通硬件 GLES 3.2（含全部 33 项核心入口）、动态透传宿主原生扩展与硬件 ETC2/ASTC 纹理、异步 `rcDestroySyncKHRAsync` 与零拷贝 AHB `GL_EXT_buffer_storage` |

### GLES 3.2 扩展透传与零拷贝 `GL_EXT_buffer_storage`

宿主按真实能力动态透传以下 4 类共 **22 项** GLES 原生扩展：

| 类别 | 透传扩展 |
| --- | --- |
| **绘制与间接调用** | `GL_EXT_multi_draw_arrays`、`GL_EXT_multi_draw_indirect`、`GL_EXT/OES_draw_elements_base_vertex`（单包 ASG 编码，宿主循环回退） |
| **纹理与采样** | `GL_EXT_copy_image`、`GL_OES_sample_shading`、`GL_EXT_texture_border_clamp`、`GL_EXT_texture_norm16`、`GL_EXT_texture_query_lod`、`GL_QCOM_texture_lod_bias`、`GL_OES_EGL_image`、`GL_EXT_unpack_subimage`、`GL_KHR_texture_compression_astc_ldr` |
| **裁剪、混合与查询** | `GL_EXT_clip_control`、`GL_EXT_blend_func_extended`、`GL_EXT_disjoint_timer_query`、`GL_NV_polygon_mode`、`GL_EXT_depth_clamp`、`GL_EXT_sRGB_write_control`、`GL_EXT_multisample_compatibility`、`GL_EXT_clip_cull_distance` |
| **缓冲映射与上下文模式** | `GL_OES_mapbuffer`（含 `glGetBufferPointervOES`）、`GL_KHR_no_error` |

**跨进程零拷贝 `GL_EXT_buffer_storage`**：启动时经独立原生 EGL 硬件一致性探针校验通过后，在 ES 3.1+ 上按单缓冲页对齐 `AHardwareBuffer(BLOB)` + `glBufferStorageExternalEXT` 暴露。配额上限为 64 个缓冲、总计 256 MiB，可通过 `GFXSTREAM_DISABLE_EXTERNAL_BUFFER_STORAGE=1` 关闭；不支持该特性的设备静默不暴露。MobileGlues 据此自动启用 `GL_ARB_buffer_storage`。

## 硬件 Vulkan 与 WSI

宿主 `probe::probe_hardware_vulkan()`（`runtime/graphics/rust/server/src/probe/vulkan.rs`）在 `GraphicsService` 启动时基于 `ash` 动态装载并探测硬件 GPU，拒绝一切 `VK_PHYSICAL_DEVICE_TYPE_CPU` 与软件驱动：

1. **默认路径**：调用 `ash::Entry::load()` 加载系统 `libvulkan.so`，不加载 `libadrenotools.so`。
2. **自定义与内置宿主 Vulkan 驱动（`dev.asl.graphics.vulkan-driver`）**：`GraphicsArguments.vulkanDriverSpec`（默认取全局配置 `system`）支持四类取值：`system`、`builtin:<id>`（`turnip` / `panvk` / `panvk-bifrost` / `radv-xclipse`）、`custom:<hex16>` 或宿主 `.so` 绝对路径。`GraphicsService` 启动前由 `VulkanDriverStore.default().resolveForLaunch(...)` 解析为真实路径（内置驱动按需经 `ZstdBundles.ensureReady(...)` 解包并校验 `deviceApiLevel >= minApi`）；解析失败、文件缺失、损坏或探测失败均直接报错，零静默回退：
   - 定位 `libmain_hook.so` 目录（兼容 `nativeLibraryDir` 与 `extractNativeLibs="false"` 下的 `<apkPath>!/lib/arm64-v8a`），经 `//bindings/adrenotools`（`asl_adrenotools::open_libvulkan()`）按需 `dlopen("libadrenotools.so")` 打开隔离 `libvulkan.so` 句柄并绑定至 `ash::Entry::from_static_fn`。
   - 枚举设备后核对 `/proc/self/maps` 确已映射目标文件的 `(dev_major, dev_minor, ino)`，杜绝静默回退到系统驱动。
   - 经 `asl_gfxstream_set_vulkan_loader()` 将同一句柄注入 `libgfxstream_backend.so` 复用。

#### 内置开源 Vulkan 驱动与自定义导入校验

`split_graphics` 在 `runtime/graphics/assets/` 以 `zstd_tar`（`level = 19`、`long_log = 25`）构建三份 `ZIP_STORED` 资产（合计 `11.23 MiB` / `11,771,272` B；MIT 许可证随 `assets/licenses/graphics/mesa-MIT-LICENSE.txt` 分发，RADV Xclipse 另随 `assets/licenses/graphics/radv-xclipse-NOTICE.txt` 附带第三方许可声明），由 `TurnipZstdBundle`、`PanvkZstdBundle` 与 `RadvZstdBundle` 按需解压，未选中时零解压开销：

| 内置 ID | 资产包（压缩 / 原始） | 主库与 `DT_SONAME` | 导出符号 | 最低 API | 说明 |
| --- | --- | --- | --- | --- | --- |
| `builtin:turnip` | `turnip.tar.zst`（`1.99 MiB` / `2,089,197` B；`14,312,904` B） | `libvulkan_freedreno.so`（同文件名） | `HMI` | API 30+ | `faux123/turnip-faux123-driver` `v1.3.1`（Mesa `26.3.0-devel` `git-32dfa03f0d` + 回移补丁，统一覆盖 Adreno 6xx/7xx/8xx）；依赖 bionic `@LIBC_R` |
| `builtin:panvk` | `panvk.tar.zst`（`5.23 MiB` / `5,487,608` B；`31,221,680` B） | `libvulkan_panfrost.so`（同文件名） | `vk_icdGetInstanceProcAddr`、`HMI` | API 29+ | `zenithblue-oss/panvk-kbase-android` `panvk-kbase-v27.0.0`（Mesa `27.0.0-devel` `521d5e60aa`，Arm Mali v6–v14 Bifrost/Valhall/CSF `mali_kbase`）；最高 bionic `LIBC_P` |
| `builtin:panvk-bifrost` | `panvk.tar.zst`（与 `panvk` 固实合包；`27,937,304` B） | `libvulkan_panfrost_bifrost.so`（`DT_SONAME=libvulkan_panfrost.so`） | `vk_icdGetInstanceProcAddr`、`HMI` | API 29+ | `soulexit/panvk-bifrost-soulexit` `v1.0.004`（Mesa `27.0.0-devel` `c99ebca8a1`，Arm Mali Bifrost JM G76/G72/G52，含华为 Kirin 适配）；最高 bionic `LIBC_P` |
| `builtin:radv-xclipse` | `radv.tar.zst`（`4.00 MiB` / `4,194,467` B；`19,600,008` B） | `vulkan.radeon.so`（`DT_SONAME=libvulkan_radeon.so`） | `vk_icdGetInstanceProcAddr`、`HMI` | API 30+ | `JimVulkan/radv-xclipse` `v1.9.5`（Mesa `27.0.0-devel` `1fb017b`，Samsung Exynos Xclipse 920/530/940/540/950/550/960 `sgpu`）；依赖 bionic `@LIBC_R` |

> **选型与真实 API 下限说明**：
> - **Turnip 统一选型**：单一 `builtin:turnip` 合并覆盖 Adreno 6xx/7xx/8xx（较原双二进制合包将 `turnip.tar.zst` 压缩体积由 `3.71 MiB` 降至 `1.99 MiB`、解压占用减半）；选用 `faux123 v1.3.1`（Mesa `26.3.0-devel` + 回移补丁）而非 `StevenMXZ` 的 Mesa 27 发行版，原因是前者许可证为干净的 MIT（涵盖 Mesa 与全部补丁），后者仓库为 GPL-3.0 且向 `.so` 编入未标注 MIT SPDX 的补丁，无法直接按 MIT 再分发。
> - **真实 `minApi` 核准**：`builtin:turnip` 与 `builtin:radv-xclipse` 实际仅导入 Android 11（API 30）新增的 15 项 bionic C11 线程符号（`call_once`、`cnd_*`、`mtx_*`、`thrd_*` `@LIBC_R`，其中 `thrd_sleep` 由 RADV 使用）；尽管 RADV 上游 `meta.json` 声明 `minApi = 34`，`VulkanDriverCatalog` 与 UI 均按真实 ELF 下限 `minApi = 30` 校验（兼顾 Android 12/13 的 Galaxy S22 等机型，并阻止 API 29 设备触发 `dlopen` 失败）。两份 PanVK 驱动均止步于 API 29 `LIBC_P`。

自定义导入（`VulkanDriverStore.importFromFile`）接收 `.adpkg.zip` / `.zip`（最多 16 个扁平文件、流式解压上限 128 MiB）或裸 `.so`，调用 `//framework/foundation/kotlin` 的 `Elf64Inspector`（底层为 `libasl.foundation.jni.so` 中基于 Rust `goblin` 0.8 的 `#![deny(unsafe_code)]` 解析器）强制校验：AArch64 little-endian `ET_DYN` ELF64、16 KB `PT_LOAD` 段对齐（在 16 KB 页系统下强制拒绝未对齐库），以及至少导出 `vk_icdGetInstanceProcAddr` 或 `HMI` 之一（兼顾 ICD 与 Android Vulkan HAL 模块）。
3. **硬件准入与能力导出**：
   - 物理设备须为 `INTEGRATED_GPU` 或 `DISCRETE_GPU`、API ≥ **1.1** 且具备 `VK_QUEUE_GRAPHICS_BIT` 队列。
   - 须至少支持一种零拷贝外部内存路径：优先探测 Android AHB 全部 5 项扩展（`VK_ANDROID_external_memory_android_hardware_buffer`、`VK_KHR_dedicated_allocation`、`VK_KHR_get_memory_requirements2`、`VK_KHR_external_memory`、`VK_EXT_queue_family_foreign`），缺失时继续探测 Linux `DmaBuf` 零拷贝扩展（运行期 `AndroidAhb` → `DmaBuf`，零非零拷贝回退）。
   - 在 Android 10–12（`libvulkan.so` 报告 1.1）加载 1.3+ 注入 ICD 时，`3rdparty/gfxstream` 保留物理设备 `apiVersion` 并在 `pApplicationInfo == nullptr` 时合成 1.1+ 实例版本信息，避免 `vkGetPhysicalDevice*2` 空指针解引用。
   - 探测通过后通过 `ANDROID_EMU_VK_SELECT_GPU` 固定设备索引，开启 `RENDERER_FLAG_USE_VK | RENDERER_FLAG_USE_EXTERNAL_BLOB`，并在 Kumquat 暴露 `CAPSET_GFXSTREAM_VULKAN`（3）与 `HOST_CAP_VULKAN`。

客体 `libasl.graphics.vulkan.so` 通过 `3rdparty/mesa`（`rosetta` fork，详见 [mesa 补丁](../../development/forks.md#3rdpartymesa)）落实五项契约：

- **硬件能力硬校验**：强制核对 `CAPSET_GFXSTREAM_VULKAN`，无硬件 Vulkan 时直接返回不可用。
- **显式同步零拷贝 WSI**：Wayland WSI 启用 `WSI_WL_BUFFER_NATIVE`（`zwp_linux_dmabuf_v1`）与 `wp_linux_drm_syncobj_v1` + `vk_drm_syncobj`，消除 `wait_before_present` CPU 停顿；同时开启 X11/XCB DRI3 WSI（`VK_KHR_xcb_surface` / `VK_KHR_xlib_surface`）支撑 `Xwayland` 下的 Vulkan 应用。
- **非一致内存缓存一致性**：`vkFlushMappedMemoryRanges` 与 `vkInvalidateMappedMemoryRanges` 对导出 DMA-BUF FD 调用 `DMA_BUF_IOCTL_SYNC`，保证 `HOST_VISIBLE | HOST_CACHED` 读写一致。
- **异步对象重置与外部围栏保序**：经 `vulkanCapset::hasAsyncResets` 对普通 `vkReset{Fences,CommandPool,DescriptorPool,Event}` 启用无回包 `*AsyncGOOGLE` 编码与 `AddressSpaceStream` Type-1 冲刷；外部 `SYNC_FD` 围栏保持同步重置，避免与跨通道 `GFXSTREAM_CREATE_EXPORT_SYNC_VK` 竞态。
- **最小容器自足回退**：客体库声明标准 `DT_NEEDED`（`libdrm.so.2`、`libz.so.1`、`libwayland-client.so.0`、`libxcb*.so`）并在 `lib/private/` 与 `lib/xta64/` 提供单份回退库；完整容器优先共享系统库，最小容器自动回落随包库。

宿主端由 `3rdparty/gfxstream`（`rosetta` fork，逐提交清单见 [gfxstream 补丁](../../development/forks.md#3rdpartygfxstream)）提供后端执行与零拷贝导出：

- **GLES 3.2 与跨 API AHB 互操作**：承接 GLES 3.2 转译、上表全部原生扩展与 `GL_EXT_buffer_storage` 透传、Android AHB→EGLImage 互操作，以及无头 `COMPOSER_OVERLAY` AHB 导出。
- **隔离共享组与资源优化**：按客体共享组隔离宿主原生 EGL 上下文，启用 `NativeTextureDecompression = true` 直通硬件 ETC2/ASTC、单线程 `GLSharedGroup` 异步 `glBufferData`、256 KiB 跨行纹理打包与 `AsyncUnmapBufferEnabled`；非 `VIRGL_BIND_LINEAR` 纯 GPU 渲染目标采用惰性线性暂存分配，`GLEScontext` 析构同步释放 `m_blitState.eglImageTex` 与 `resolveFbo`，确保宿主 `EGL mtrack` 零泄漏。
- **ASG 共享环与 Vulkan 兼容**：承接统一 ASG 环与原生 `sync_file` Out-Fence，并包含 GL+VK 共存内存 flush 保护、Vulkan 1.1 `vkQueueSubmit2` 降级、外部 `libvulkan.so` 句柄注入与未绑定 AHB 的 deferred stride 补全。

**非 blob `B8G8R8A8`/`B8G8R8X8` 的 Vulkan 边界**：`wlroots` / `phoc` 通过非 blob `RESOURCE_CREATE_3D` 分配的 `XRGB8888` / `ARGB8888` `ColorBuffer` 在 Android 宿主侧跳过 `ColorBufferVk`，直接分配标准 NDK `R8G8B8A8_UNORM` AHB（由 `ColorBufferGl` 处理 CPU 字节序转换）以直通 Tier 1 硬件叠加层。该类非 blob 缓冲不支持经 `VkImportColorBufferGOOGLE` 导入 Vulkan，触发时宿主直接快失败；纯 Vulkan WSI 与跨 API Vulkan 消费者走 `RESOURCE_CREATE_BLOB` 或 `ABGR8888` / `XBGR8888`。

## 桌面 OpenGL 双路径（MobileGlues 与 Zink）

默认所有 GL/GLES 均经 gfxstream 转发到宿主原厂 GLES 驱动；Zink 仅在容器显式选择时启用，不允许软件光栅回退：

| 客体路径 | 选择方式 | 链路 |
| --- | --- | --- |
| **GLES 直通**（默认） | 不设置 `ASL_GL_BACKEND` | GLES → gfxstream GLES 编码（`virtio-gpu-asg`）→ 宿主 GLES 转译器 → 原厂 GLES |
| **MobileGlues**（默认桌面 GL） | 不设置 `ASL_GL_BACKEND` | 桌面 GL 4.0 → MobileGlues 翻译为 GLES 3.2 → GLES 直通 |
| **Zink**（桌面 GL 与 GLES） | `-e ASL_GL_BACKEND=zink` | GL 4.6 / GLES 3.1 → Mesa Zink → gfxstream Vulkan（ASG）→ 宿主 Vulkan 驱动 |

### Zink 准入与能力校验

`ASL_GL_BACKEND` 仅接受 `zink`；传入其他值或宿主未置位 `HOST_CAP_ZINK` 时，容器启动或 `docker exec` 直接报错。Zink 需将 GL 调用展开为 Vulkan 后再逐条编码转发，GLES 场景明显慢于 GLES 直通，因此仅作需要 GL 4.1+ 应用的显式选项。

`HOST_CAP_ZINK` 由 `pixel::validate_zink_capable` 判定，须同时满足：

- Vulkan API ≥ 1.1，且支持 `VkPhysicalDeviceFeatures.logicOp` 与 `VK_EXT_transform_feedback`；
- 支持 `VK_EXT/KHR_robustness2`（`nullDescriptor`）；
- 支持 `VK_KHR_timeline_semaphore`（`timelineSemaphore`）、`VK_EXT_scalar_block_layout`（`scalarBlockLayout`）与 `VK_KHR_create_renderpass2`，或驱动版本达到 Vulkan ≥ 1.2。

例如 Adreno 619 原厂 Vulkan `1.1.128` 不满足上述条件，换装 Turnip（`dev.asl.graphics.vulkan-driver`）后满足。

### MobileGlues 符号隔离、惰性激活与着色器转换

- **无冲突符号隔离**：`libmobileglues.so` 以 `-DMG_NO_PUBLIC_EGL` 编译，避免与 `libasl.graphics.egl.so` 发生 `egl*` 符号冲突；`libasl.graphics.egl.so` 在收到 `eglBindAPI(EGL_OPENGL_API)` 时路由至 `mg_egl_dispatch()`。
- **配置与持久化缓存**：只读 `config.json` 默认从 `/mnt/asl/opt/graphics/share/mobileglues` 发现；可写 GLSL 着色器缓存默认 32 MiB（可在 `config.json` 设为 `0` 关闭），按 4 条/1 s 以 `.new.<pid>` 原子落盘至 `${XDG_CACHE_HOME:-$HOME/.cache}/mobileglues`，`asl-desktop-session` 启动时同步创建目录并导出 `MG_DIR_PATH`。
- **按需惰性激活**：`libasl.graphics.egl.so` 与 `libmobileglues.so` 仅在应用显式调用 `eglBindAPI(EGL_OPENGL_API)`、请求 `EGL_OPENGL_BIT` 配置或调用 `glXGetProcAddress` 时初始化 MobileGlues。被动经 `DT_NEEDED: libGL.so.1` 链接它的纯 GLES/Vulkan 程序（如经 GStreamer 间接依赖 `libGL.so.1` 的 GTK4 应用）保持零 MobileGlues 开销。
- **Qt 6 GLSL 标识符还原**：MobileGlues 经 glslang → SPIR-V → SPIRV-Cross 转换着色器。SPIRV-Cross 会把 `_23`、`_m0` 等保留名改写为 `_RESERVED_IDENTIFIER_FIXUP_*`，而 Qt 6 `qsb` 生成的 GLSL 正用此类名字声明 uniform 块并按名查询 `glGetUniformLocation("_23.opacity")`；转换后会先将冲突临时变量改名为 `_mg_spv*`，再还原原源码中出现的保留名，确保 QtQuick 纹理与文字正常显示。

### 宿主 GLES 上下文容量与按客体共享组隔离

当宿主 EGL 驱动同时支持 `EGL_KHR_image_base`、`EGL_KHR_gl_texture_2D_image`、`EGL_KHR_fence_sync` 与 `EGL_KHR_wait_sync` 时，gfxstream 宿主 EGL 转译器按客体共享组隔离宿主原生共享组：仅共享同一个客体 `ShareGroup` 的上下文共用一个宿主原生 EGL 共享组，互不共享的客体应用各自隔离为独立原生共享组上下文。

- **解除单共享组 32 上下文硬上限**：Adreno 619 原厂驱动单共享组最多容纳 32 个上下文，但独立共享组上限超过 120 个。隔离后在 Adreno 619 上通过 `graphics` 回归门禁 `context_capacity` 48/48 并发独立上下文验证，Plasma Mobile 同时运行 `kwin_wayland`、`plasmashell`、`dolphin`、`kalk`、`qmlkonsole` 与 `kwrite` 时零 `EGL_BAD_ALLOC`、零软件回退。
- **跨共享组图像与同步**：`ColorBuffer` 的 AHB `EGLImage` 与 `eglCreateImageKHR(EGL_GL_TEXTURE_2D_KHR)` 均通过宿主原生 `EGLImage` 跨组互操作；跨组 `EGLSyncKHR` 及 `egl{Set,Wait}ImageFenceANDROID` 转为宿主原生 `EGLSyncKHR` 围栏；`GLsync` 与离屏 PBuffer RBO 延迟回收队列均按 `ShareGroup` 隔离。
- **显式失败与回退**：宿主驱动缺少上述 4 项扩展时自动回落到单全局共享组路径；若原厂 `eglCreateContext` 失败，转译器如实向客体返回 `EGL_BAD_ALLOC` 并在日志中记录错误码与存活上下文数。

## EGL / GBM / GLES 关键设计

- **惰性 6 槽 Wayland 交换链与 `EGL_EXT_buffer_age`**：`libasl.graphics.egl.so` 按需分配最多 6 槽交换链（`MAX_SWAPCHAIN_SLOTS = 6`）。低帧率与 Tier 2 仅分配 2–4 槽，Tier 1 120 Hz 不限帧模式按需扩展至 6 槽以覆盖 SurfaceFlinger 约 2 个 VSYNC 的异步 `OnComplete` 管线；配合 `wp_linux_drm_syncobj_v1` 硬件 release fence 与按帧序号维护的 `EGL_EXT_buffer_age`（`frame_seq - last_submitted + 1`），支撑 GTK4 与 KWin 增量重绘和精确 `damage_buffer` 裁剪。
- **4 槽 GBM 交换链与 `ABGR8888` 协商**：`libasl.graphics.gbm.so` 保持 4 槽 `gbm_surface` 并维护 `EGL_EXT_buffer_age`。GBM 8-bit 配置默认返回 `ABGR8888` / `XBGR8888` `EGL_NATIVE_VISUAL_ID`，使 KWin 6 直接输出原生 NDK `R8G8B8A8_UNORM` / `R8G8B8X8_UNORM` AHB 直达 Tier 1 `AslLayer-0`。
- **`$ORIGIN` 自发现与配置过滤**：`libasl.graphics.egl.so` 经 `dladdr` + `$ORIGIN` 相对路径定位私有依赖，不硬编码绝对路径；`eglChooseConfig` 透传宿主排序结果并按 GBM visual 与窗口支持过滤（兼容 Adreno 默认 `depth=24, stencil=8` 配置），使未修改的 `glmark2` 与 `glmark2-es2-wayland` 零额外参数运行。
- **全格式 DMA-BUF 协商**：`eglQueryDmaBufFormatsEXT` 暴露 9 种 AHB 支持格式（含 `NV12` 与 `P010`），`eglQueryDmaBufModifiersEXT` 仅返回 `[DRM_FORMAT_MOD_LINEAR]`（YUV 标记 `external_only`）；而 3D Wayland swapchain 导出保持 `DRM_FORMAT_MOD_INVALID` 以保留宿主 GPU 硬件压缩，决策依据见[显示与图形架构](architecture.md#为什么全屏-3d-不强行切换-drm_format_mod_linear-走合成器-kms-direct-scanout)。

## Box64 x86_64 图形栈隔离

运行 x86_64 容器（`guest/xta64/` + `@box64_src`）时，ARM64 图形运行闭包与容器内 ARM64 `LD_LIBRARY_PATH` 严格隔离：

- **专用隔离目录**：`/mnt/asl/opt/graphics/lib/xta64/` 存放专供 Box64 `dlopen` 包装层使用的 **ARM64** Vulkan、Wayland、X11、XCB 与 VA-API 运行库闭包，由 `/mnt/asl/opt/xta64/boot` 自身的 `DT_RPATH`（`/mnt/asl/opt/glibc/lib:/mnt/asl/opt/graphics/lib/xta64`）自发现解析，不污染 ARM64 容器的 `LD_LIBRARY_PATH`。Box64 配置文件位于 `/mnt/asl/opt/xta64/etc/box64rc`。
- **原生库桥接**：Box64 原生库封装层直接将 x86_64 应用的 `libEGL`、`libGLESv2`、`libGL`、`libvulkan` 与 `libwayland-client` 调用桥接到 `/mnt/asl/opt/graphics/lib/` 下的 ARM64 硬件运行库，复用全部硬件零拷贝路径并避免误载入容器内软件 Mesa（`llvmpipe` / `lavapipe`）。

## 构建与产物审计

全部客体图形组件（`guest/graphics/`、`3rdparty/gfxstream` 客体库、无 LLVM `@mesa` Vulkan ICD 与 Zink、`3rdparty/mobileglues`）与宿主图形库（`runtime/graphics/rust/{server,client}`）均由仓库根 Bazel 构建统一产出并受门禁审计。客体 VA-API 驱动 `libasl.codec.vaapi.so` 独立归属 `guest/codec/`，由 `//guest/codec:asl_vaapi_so_audited` 单独审计。

```sh
bazel build //guest/graphics:payload //guest/codec:payload                            # 客体图形与独立 VA-API 编解码包
bazel build //runtime/graphics/rust/server:libgfxstream_backend_so //runtime/graphics/rust/server:libasl_graphics_so
bazel test //guest/graphics/... //guest/codec/... //runtime/graphics/...              # 单测、Clippy、符号与 16 KB 对齐审计
```

- **客体包校核（`guest/graphics/pack_bundle.py` 与 `//guest/codec:asl_vaapi_so_audited`）**：基于固定 Debian ARM64 sysroot（`@linux_arm64_gnu_sysroot`）构建，强制校验四类不变量：
  - **二进制与装载兼容**：AArch64 ELF64、GLIBC 符号上限 ≤ `2.38`、无 `DF_STATIC_TLS`（保证 `dlopen` 与 Box64 动态装载）、只用 `DT_RPATH` 禁用 `DT_RUNPATH`；核验 `DT_SONAME` 与约定一致（`libasl.graphics.egl.so`、`libasl.graphics.vulkan.so` 与 `libasl.codec.vaapi.so` 同文件名，`libasl.graphics.gbm.so` 保持 `libgbm.so.1`）。
  - **符号隔离与必需导出**：校验 `libmobileglues.so`（零 `egl*`、含 `mg_egl_dispatch`/`glX*`）、`libasl.graphics.egl.so`（零 `gl*`、含 `eglCreateImageKHR`/`eglQueryDmaBufFormatsEXT`/`eglQueryDevicesEXT`）、`libasl.graphics.gbm.so`（含 `gbm_create_device`/`gbm_bo_create_with_modifiers`/`gbm_bo_get_fd`）、`libGLESv2_emulation.so`（含 ES 3.2 与扩展必需导出）、`libasl.graphics.vulkan.so`（仅导出 `vk_icd*`）、`libGL_zink.so` / `libEGL_zink.so`（各 3 个必需入口）与 `libasl.codec.vaapi.so`（`__vaDriverInit_1_*`）。
  - **Zink 专项**：`role == "zink"` 的库零动态 C11 线程符号（`mtx_*` / `cnd_*` / `thrd_*` / `tss_*`，避免与 glibc `<threads.h>` 返回码冲突）；`libgallium_zink.so` 必带 `NT_GNU_BUILD_ID` 供着色器磁盘缓存作键。
- **宿主库与内置驱动审计（`android_elf_audit` + `apk_audit_test`）**：图形域共审计 8 个自研/依赖宿主原生库，其中 7 个随 `split_graphics` 分发（`libgfxstream_backend.so`、`libasl.graphics.so`、`libasl.graphics.client.so`、`liblinkernsbypass.so`、`libadrenotools.so`、`libhook_impl.so`、`libmain_hook.so`），另 1 个 `libyuv.so` 留在 `base` 与 `codec` / `camera` 共享。全部 8 个库的 `PT_LOAD` 段均满足 16 KB 页对齐（`p_align >= 0x4000`），动态导入符号落在 Android API 29 stub 或同包声明库内，且整包 APK 内无重复符号定义。此外，`runtime/graphics/assets` 对打包进 `turnip.tar.zst` / `panvk.tar.zst` / `radv.tar.zst` 的 4 份预编译开源 Vulkan 驱动同样执行 `android_elf_audit`（通过不进 APK 的私有 `vendor_native_stub` 补齐 `libhardware.so` `hw_get_module`、LL-NDK `AHardwareBuffer_getNativeHandle`、`libsync.so` `sync_wait` 与 Turnip / RADV 共用的 15 项 `@LIBC_R` C11 线程符号，已移除 `libcutils_stub_so` 与多余的 `sync_merge` 桩，两份 PanVK 仅依赖 `libnativewindow_stub_so`），逐一校验 16 KB 对齐、无 `DF_STATIC_TLS` / `R_AARCH64_TLS_TPREL64` 以及 `HMI` / `vk_icdGetInstanceProcAddr` 导出。
