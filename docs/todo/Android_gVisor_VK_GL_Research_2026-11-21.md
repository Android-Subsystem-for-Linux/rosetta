# Android gVisor 硬件 Vulkan 接入待办

> 当前状态：纯 Wayland 零拷贝 GLES / 桌面 OpenGL（MobileGlues）、`wlroots-rosetta`、`DisplayRole` 与 `DisplayActivity` 均已落地（见 [winsys](../graphics/winsys.md) 与 [实测结果](../results/winsys.md)）。本文档仅保留尚未实现的 **硬件 Vulkan** 调研事实、约束、可选路线与验收条件，供后续择期落地。

## 宿主硬件能力与选型边界

Redmi 22101317C（Android 14 / API 34，Qualcomm Adreno 619，4 KiB 页）通过 `cmd gpu vkjson` 枚举到的 Vulkan 物理设备版本为 **1.1.128**，共 2 个堆、6 种内存类型（含 Type 0 `DEVICE_LOCAL`、Type 1 `DEVICE_LOCAL|HOST_VISIBLE|HOST_CACHED` 非一致、Type 2 `DEVICE_LOCAL|HOST_VISIBLE|HOST_COHERENT|HOST_CACHED`、Type 4 `DEVICE_LOCAL|HOST_VISIBLE|HOST_COHERENT`）。

| 实机驱动报告 | 对 Vulkan 路线的影响 |
| --- | --- |
| 具备 `VK_ANDROID_external_memory_android_hardware_buffer`、`VK_KHR_external_memory_fd`、`VK_KHR_external_fence_fd`、`VK_EXT_queue_family_foreign`；缺 `VK_EXT_external_memory_dma_buf`、`VK_EXT_image_drm_format_modifier`、`VK_EXT_external_memory_host` | 排除该机型的原样 Mesa Venus 路线（且固定 gfxstream 的 `HostAllocation` 要求单堆单类型，不可用）；Android 宿主侧仅能以 `AndroidAHB` 作为外部内存载体。[Venus 要求][venus] · [gfxstream 内存模式][external-mem] |
| `logicOp = false`，缺 `VK_KHR_maintenance5`、`VK_EXT_custom_border_color`、`VK_EXT_provoking_vertex` | 与 Zink 的桌面 GL 2.1 要求仍有差距；通用桌面 GL 继续以系统 GLES 为后端，Zink 仅作后续专项对照。[Zink 要求][zink] |
| 物理设备版本 1.1.128 | 仅能支持 Vulkan 1.1 工作负载（例如 DXVK 1.10.3）；需要 Vulkan 1.3 的现代工作负载（如 DXVK 2.x）受限于设备硬件驱动版本。 |

设备缺少可用硬件 Vulkan（≥ 1.1 且支持 AHB 外部内存）时，继续保留已落地的硬件 GLES/GL，Vulkan loader 应看到零个可用硬件设备或返回对应初始化错误，不得影响 GL 会话。

## 零改 Mesa 与零改 gfxstream 的两条路线

**为什么不能直接安装发行版预编译包运行 Kumquat：** 检查 Ubuntu 24.04 (`noble`) 的 `mesa-vulkan-drivers`（`25.2.8`），其中的 `libvulkan_gfxstream.so` 编入的是 `Using stub implementation of kumquat`。Mesa 上游 `meson.options` 默认 `virtgpu_kumquat = false`，发行版产物只访问 Linux 内核 `/dev/dri/renderD128`（KVM virtio-gpu）。

在保持 **`3rdparty/gfxstream` 与上游 Mesa 源码均零补丁** 的约束下，后续实施有两条可行路线：

| 维度 | 路线 1：零补丁自编原版 Mesa（`-Dvirtgpu_kumquat=true`） | 路线 2：直接复用发行版 `mesa-vulkan-drivers` |
| --- | --- | --- |
| Mesa / gfxstream 源码修改 | 0 行（仅开启上游原生 Meson 开关，产出 `libvulkan_gfxstream.so` 打包至 `/mnt/asl/graphics/`） | 0 行，且免编 Mesa |
| 传输通道 | 复用现有 Kumquat Unix Socket（`/tmp/kumquat-gpu-0`） | 在 `3rdparty/gvisor` 实现虚拟 `/dev/dri/renderD128`（`drmGetDevices2` 所需 `/sys/dev/char/226:128`、`DRM_IOCTL_VIRTGPU_*`、GEM `mmap`、`PRIME_HANDLE_TO_FD`）桥接到宿主 Kumquat |
| Wayland WSI 呈现 | `wlroots-rosetta` 接入 wlroots 内置 `wlr_linux_dmabuf_v1`（广告 `ABGR8888`/`XBGR8888` + `DRM_FORMAT_MOD_LINEAR`）；原版 Mesa 走标准 `zwp_linux_dmabuf_v1` 传 `dma-buf` FD，`wlroots-rosetta` 首次创建缓冲时经 `DisplayControl` `SCM_RIGHTS` 向宿主按 `(st_dev, st_ino)` O(1) 反查 `color_buffer_id` 并缓存 | 同路线 1 |
| 呈现同步与非一致内存 | 客体配置标准 Vulkan Implicit Layer（`libVkLayer_rosetta.so`，经 `implicit_layer.d` 加载）：① `vkQueuePresentKHR` 前等待渲染完成再交由原版 Mesa `wl_surface_commit`；② 屏蔽/重定向非一致 `HOST_VISIBLE` 内存类型至 `HOST_COHERENT`（Vulkan 规范保证必有）并在层内将 `vkFlush/InvalidateMappedMemoryRanges` 直接返回 `VK_SUCCESS`，避免原版 Mesa 对宿主未 `vkMapMemory` 的 `VkDeviceMemory` 调用驱动 flush | 同路线 1 |

> 注：若后续需要在非一致 `HOST_VISIBLE | HOST_CACHED` 内存（例如某些仅提供非一致缓存类型的 Mali GPU）上保留 CPU 缓存读回性能，则需由 gVisor 透传 `DMA_BUF_IOCTL_SYNC`，并在映射层或宿主/驱动侧触发 cache clean/invalidate。

## 落地所需的三个技术先决条件

### 一、Android 宿主 AHB 导出、Kumquat 与零拷贝 GL-VK 互操作

1. **AHB → `dma-buf` FD 转换（公开 NDK API 26）**：
   - 未修改 `3rdparty/gfxstream` 在 Android 上只返回 `STREAM_HANDLE_TYPE_PLATFORM_AHB`（`AHardwareBuffer*`）；原版 `magma_gpu` / `rutabaga_gfx` 的 Android 构建依赖内部 `libnativewindow_rs`，且 `ResourceCreateBlob` 无法把 `AhbInfo` 转成 `MagmaHandle`。[Android 默认模式][external-mem] · [AHB 导出][ruta-gfx] · [类型转换][ruta-handle]
   - 宿主须用公开 NDK 的 `AHardwareBuffer_describe` + `AHardwareBuffer_sendHandleToUnixSocket`（经本进程 `socketpair(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC)` 收回 `SCM_RIGHTS` 并按 `fstatfs == DMA_BUF_MAGIC` 选出 `dma-buf` FD）完成转换。
   - **引用计数不对称（须特别注意）**：非 ColorBuffer 的 `VkDeviceMemory` 导出（`format == AHARDWAREBUFFER_FORMAT_BLOB / 0x21`）由 `vkGetMemoryAndroidHardwareBufferANDROID` 转移一份新引用，提取 FD 后须调用一次 `AHardwareBuffer_release`；图像 `ColorBuffer`（`vk_common_operations.cpp`）返回的是借用指针，不可释放。
2. **绕开客体 `GfxStreamVulkanMapper`**：
   - 客体 `VirtGpuKumquatResource::createMapping` 在 `vulkan_info.device_id.device_uuid[0] != 0` 时会尝试 `dlopen("libvulkan.so.1")` 调用本地驱动导入外部内存；容器内并无 Android 原生 Vulkan 驱动。宿主 Kumquat 返回 `MAGMA_GPU_HANDLE_TYPE_MEM_DMABUF` / `MEM_SHM` 时须将 `vulkan_info` 置零，使客体回落到直接 `mmap(2)`。[guest 映射选择][kum-map] · [UUID 与导入][vk-mapper]
3. **宿主 GL-VK 零拷贝 `ColorBuffer` 互操作**：
   - 固定版 `3rdparty/gfxstream` 在 Android 上未实现 `VulkanNativeSwapchain`，仍由 `DisplayGl` + `CompositorGl` 上屏；而 `ColorBufferGl::importMemory` 未接入 AHB，默认 `ColorBuffer::flushFromVk()` 会触发 CPU 读回或失败。[跨 API 的颜色缓冲同步][gfx-color-sync]
   - 需在 `winsys/native/android/` 通过树外 `-Wl,--wrap` 拦截 `ColorBuffer::flushFromVk()` 与 `ColorBuffer::~ColorBuffer()`，首次呈现时导出 AHB，经 `EGL_ANDROID_get_native_client_buffer` + `EGL_ANDROID_image_native_buffer` + `GL_OES_EGL_image`（`glEGLImageTargetTexture2DOES`）零拷贝绑定到 `ColorBufferGl::m_tex` 并缓存 `EGLImageKHR`（注意必须调用无锁的 `FrameBuffer::getFB()->getEmulationGl()->createSharedTrivialContext`，不能调会重入 `FrameBuffer::m_lock` 死锁的 `FrameBuffer::createSharedTrivialContext`）。

### 二、gVisor `dma-buf` 接收、精确映射与即时回收

1. **已定位的实机阻塞（2026-11-27，Redmi 22101317C）**：
   - 公开 NDK `AHardwareBuffer_sendHandleToUnixSocket` 发出两个 `dma-buf` FD（4,096 B 与 32,768 B），宿主 `st_mode = 0600`、`S_IFMT = 0`，宿主直接 `mmap(2)` 成功。
   - 随 `SCM_RIGHTS` 发给当前 gVisor 容器时，`host.NewFD` 只认 `S_IFREG` 与 `eventfd`，客体两次均收到 `MSG_CTRUNC` 且可用描述符数为 0。[rights 导入][socket-sys] · [host 文件类型限制][host-file]
2. **所需改动**：
   - `3rdparty/gvisor/pkg/sentry/fsimpl/host/`：在 `host.NewFD` 中**早于** `isHostEventFdDevice` 调用 `fstatfs` 匹配 `DMA_BUF_MAGIC`（`0x444d4142`）；以 `SpecialFile: true` 打开，通过 `fsutil.MmapPreciseFile` + `vfs.GenericProxyDeviceConfigureMMap` 映射；支持 `dma_buf_llseek`（`SEEK_SET`/`SEEK_END` 偏移 0）；按需放行 `DMA_BUF_IOCTL_SYNC`（校验 `DMA_BUF_SYNC_VALID_FLAGS_MASK`）；在 `filesystem.PrepareSave` 中存在打开的 dma-buf 时拒绝 checkpoint。[宿主 inode 保存][host-save]
   - `core/pkg/hosted/files/table.go`：为实现 `NoIdleCache() bool` 的 `dma-buf` 映射文件禁用空闲 LRU 缓存，在 `munmap` 后立即退休并释放宿主 `dma-buf` FD，防止长期扣留内核 dmabuf/ION 物理页。[hosted 映射][hosted-map]

### 三、已验证的同机基础实验与 Vulkan 验收清单

**同机宿主侧基础实测（2026-11-27，Adreno 619，应用 UID）：**
- **Vulkan `OPAQUE_FD` buffer**：4 KiB transfer src/dst buffer，在 `HOST_VISIBLE | HOST_COHERENT` 的 Type 4 分配并导出，GPU 填充经屏障与 fence 后 `vkMapMemory` 读回 **1,024/1,024** 个 32 位字正确（FD `st_mode=0600`、`S_IFMT=0`、大小 12,288 B）。
- **`AHARDWAREBUFFER_FORMAT_BLOB` CPU→GPU→CPU**：4 KiB AHB，CPU 写前 2 KiB，导入为专用 Vulkan buffer，经 foreign queue acquire/release、`vkCmdCopyBuffer` 与 fence，CPU 通过 `AHardwareBuffer_lock` 与 Type 4 `vkMapMemory` 均读回后半段 **512/512** 字正确。

**后续 Vulkan 落地验收条件（须全部在真机通过后才对外开放 Vulkan）：**
1. **驱动枚举**：普通 Linux Vulkan loader（`VK_DRIVER_FILES`）装载原版 `libvulkan_gfxstream.so`，`vulkaninfo --summary` 枚举出宿主真实硬件 GPU（如 `Adreno (TM) 619`）。
2. **内存与计算闭环**：持久映射的 `HOST_VISIBLE | HOST_COHERENT`（以及若开放非一致内存时的 `HOST_CACHED` + `vkFlush/InvalidateMappedMemoryRanges`）通过 CPU 写 → GPU transfer / Compute Shader 计算 → fence → CPU 校验，且 `munmap` 后宿主 `dma-buf` FD 立即回收无泄漏。
3. **零拷贝 Wayland 呈现**：未修改的 `vkcube-wayland` 在 `labwc` + `DisplayActivity` 上正常渲染、缩放与重建 swapchain，宿主 `ColorBuffer::flushFromVk` 走 `EGL_NATIVE_BUFFER_ANDROID` 零读回路径（每帧 CPU 像素读回为 0 次）。
4. **安全降级与检查点**：无可用硬件 Vulkan 的设备仍完整保留硬件 GLES/GL；打开 `dma-buf` 期间 checkpoint 被干净拒绝且进程不中断。

## 现有图形栈私有机制清单（启动本任务时逐项核对清理/替换）

以下列出当前显示与 3D 图形栈中所有**非标准 / Rosetta 私有**的协议、库、环境变量与符号劫持。重启硬件 Vulkan 与 `dma-buf` 落地时，优先按本表逐项评估能否替换为上游标准机制并彻底删除旧代码（不保留双轨兼容）：

| # | 私有项 | 代码与产物位置 | 当前用途 | 清理 / 标准化方向 |
|---|---|---|---|---|
| 1 | **私有 Wayland 协议 `zwp_rosetta_gfxstream_v1`** | `winsys/protocol/rosetta-gfxstream-unstable-v1.xml`、`winsys/gfxstream/src/wayland.rs`、`winsys/wlroots/src/gfxstream_proto.rs`、`winsys/CMakeLists.txt`、`winsys/native/pack-bundle.cmake.in` | 把宿主 32 位 `color_buffer_id` 与完成 `eventfd` 包装成 `wl_buffer`（仅限我们自己的 EGL 与 wlroots 后端内部通信） | **优先删除**：打通 gVisor `dma-buf` 与 `wlr_linux_dmabuf_v1` 后，客户端统一改走标准 `zwp_linux_dmabuf_v1`（及标准显式/隐式同步）；GLES/EGL 侧同步切过去后，删除 XML、双端实现与打包产物 |
| 2 | **私有 EGL 平台层、3 槽位窗口层与 2 KB 转发 DSO 链** | `winsys/platform/`（`libwinsys-platform.so`）、`winsys/gfxstream/`（`libwinsys-window.so`）、`winsys/native/pack-bundle.cmake.in`（12 个转发 DSO + `libEGL.so` 链接脚本）、`winsys/wlroots/src/interpose.rs`（`ROSETTA_GRAPHICS_LIB` → `LD_LIBRARY_PATH`） | 在无 `/dev/dri/renderD128` 与标准 Mesa EGL 驱动时，通过 `LD_LIBRARY_PATH=/mnt/asl/graphics/lib` 接管应用的 `libEGL`/`libGLESv2`/`libGL`/`libOpenGL` | 第一阶段先删 `libwinsys-window.so` 里对 `zwp_rosetta_gfxstream_v1` 的依赖；若选路线 2（虚拟 `/dev/dri/renderD128`）并接入原版 Mesa EGL/GLES/Zink，可进一步评估整体淘汰私有平台层与转发库 |
| 3 | **私有桌面 GL 转译前端 `3rdparty/mobileglues`（`rosetta` fork）** | `3rdparty/mobileglues`、`winsys/config.json`、`winsys/native/sources.cmake`、`rosetta-desktop-session`（`MG_DIR_PATH`） | 将桌面 OpenGL / GLSL 转译为 Android 普遍支持的 GLES 3.2 | 仅在目标设备硬件 Vulkan + Mesa Zink 完整可用且覆盖实机驱动后评估移除；中低端/老 Vulkan 驱动缺失扩展的设备短期仍需保留作为 GLES 后端前端 |
| 4 | **私有 `LD_PRELOAD` 合成器劫持层 `libwlroots-rosetta.so`** | `winsys/wlroots/`（`exports.map` 7 个 `wlr_*` 符号、`src/interpose.rs`、`backend.rs`、`renderer.rs`、`render_pass.rs`、`output.rs`、`seat_bridge.rs`） | 以 `LD_PRELOAD` 劫持原版 `labwc`（强绑定 `wlroots 0.17.1` ABI），跳过 DRM/udev/libseat/客体 GLES；缺 `read_pixels`（`wlr-screencopy`）、多屏、Gamma/VRR | 落地 Vulkan 时先接入标准 `wlr_linux_dmabuf_v1` 并删除 `gfxstream_proto.rs`；长期若升级发行版（`wlroots 0.18+`）或走虚拟 DRM/KMS 路线，评估是否移除 `LD_PRELOAD` 符号劫持 |
| 5 | **非标准 Kumquat 软链与私有启动环境变量** | `displaysys/src/main/assets/mnt/files/graphics/bin/rosetta-desktop-session`（`/tmp/kumquat-gpu-0` 软链、`VIRTGPU_KUMQUAT=1`、`GFXSTREAM_TRANSPORT`、`GFXSTREAM_TESTDATA_PATH`、`ROSETTA_GRAPHICS_LIB`、`WLR_BACKENDS=rosetta`、`WLR_RENDERER=rosetta`、`MG_DIR_PATH`） | 告诉客体库走 Kumquat Unix Socket、加载私有图形目录并启用 Rosetta wlroots 后端 | 若选路线 2（gVisor 虚拟 `/dev/dri/renderD128`），可去除 `/tmp/kumquat-gpu-0` 软链与 `VIRTGPU_KUMQUAT` / `GFXSTREAM_TRANSPORT` 等非标准开关，让发行版原版 Mesa 直接探测 DRM 节点 |
| 6 | **宿主 `libgfxstream_backend.so` 链接期 `--wrap` 劫持与 `rosetta_gfxstream_*` 私有 C ABI** | `winsys/native/android/link.cmake.in`（`-Wl,--wrap=createSubWindow / destroySubWindow / moveSubWindow / _ZN9gfxstream4host2gl23shouldEnableCoreProfileEv`）、`winsys/native/android/android_window_bridge.{h,cpp}`、`winsys/src/bionic26.rs` | 保持 `3rdparty/gfxstream` 只读的前提下桥接 Android `ANativeWindow`、2D ColorBuffer、Core Profile 开关与 API 26 `aligned_alloc` | 升级 `3rdparty/gfxstream` 基线或落地 Vulkan 互操作前，先核对上游是否已补齐 Android `ANativeWindow` / `VulkanNativeSwapchain` / `ColorBufferGl` AHB 互操作，优先**减少而非继续堆叠** `--wrap` 符号拦截（包括上文拟增的 `ColorBuffer::flushFromVk` `--wrap`） |
| 7 | **私有控制面 Protobuf 通道 `rosetta.display`** | `proto/src/main/proto/rosetta/display/display.proto`、`/mnt/asl/display/sock/{control,input}`、`displaysys/src/`、`winsys/wlroots/src/control.rs` | 客体合成器与 Android `DisplayRole` 之间的 2D `memfd` 上传、`PresentScene` 图层合成、VSYNC、分辨率变更、剪贴板、IME 与指针锁定 | 属 Android 宿主边界协议，保留为宿主桥接层；落地 `dma-buf` 时核对是否精简 2D/3D 缓冲管理消息，避免与 `dma-buf` 重复造轮子 |
| 8 | **本待办中拟新增的临时私有项：`libVkLayer_rosetta.so`** | 上文第 28 行规划（尚未编写） | 拟用私有 Vulkan Implicit Layer 在 `vkQueuePresentKHR` 前强等完成并屏蔽非一致 `HOST_VISIBLE` 内存 | **动工前先复核是否真需要**：若 gVisor 透传 `DMA_BUF_IOCTL_SYNC` 且同步原语（`sync_file` / `linux-drm-syncobj-v1`）能由标准路径覆盖，尽量不要引入新的私有 Vulkan Layer |

[venus]: https://docs.mesa3d.org/drivers/venus.html
[zink]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/docs/drivers/zink.rst
[external-mem]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/vulkan/external_memory.cpp
[ruta-gfx]: https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/src/gfxstream.rs
[ruta-handle]: https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/src/handle.rs
[kum-map]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/platform/kumquat/VirtGpuKumquatBlob.cpp
[vk-mapper]: https://android.googlesource.com/platform/external/mesa3d/+/6e4a77089e1db6cb6269ec694de3a1a131f96689/src/gfxstream/guest/platform/kumquat/vulkan-mapper/GfxStreamVulkanMapper.cpp
[gfx-color-sync]: https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/color_buffer.cpp#L447-L550
[socket-sys]: ../../3rdparty/gvisor/pkg/sentry/syscalls/linux/sys_socket.go
[host-file]: ../../3rdparty/gvisor/pkg/sentry/fsimpl/host/host.go
[host-save]: ../../3rdparty/gvisor/pkg/sentry/fsimpl/host/save_restore.go
[hosted-map]: ../../core/pkg/sentry/platform/systrap/stubhost_arm64.go
