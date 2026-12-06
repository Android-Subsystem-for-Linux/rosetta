# winsys 的 Linux 纯 Wayland 窗口接入

**宿主 `DisplayRole` 在 Android 进程内直接提供标准 Wayland Server（`WAYLAND_DISPLAY=wayland-0`，位于 `/mnt/asl/run/xdg/wayland-0 -> ../wayland/wayland-0`）与 API 26–37 单一硬件合成管线；客体仅交付标准 `libEGL`/`libGLESv2`/`libgbm`/`libGL` 运行库与硬件 Vulkan ICD（`libasl-vulkan.so`），不再打包自交付合成器或私有控制协议。** 容器开启 `dev.rosetta.display=true` 后，单一 Wayland 2D/3D（GLES、桌面 GL、Vulkan）应用、容器内未修改的第三方 Wayland 合成器/桌面（如 `labwc`、`weston`、`sway`、`kwin_wayland`、`mutter`）、标准 `Xwayland` 以及无窗口 Vulkan Compute 应用均可通过标准 Wayland 与 DMA-BUF 路径开箱运行。硬件 Vulkan 仅在宿主探测到真实硬件 Vulkan GPU（API ≥ 1.1）时开放，不做软件回退。

```mermaid
flowchart LR
    subgraph Guest["Linux ARM64 容器"]
        App["单 Wayland 应用 / 第三方桌面（labwc 等）/ Xwayland / Vulkan Compute"]
        EGL["libasl-egl.so + libasl-gbm.so<br/>libasl-gles.so + libmobileglues.so"]
        VK["libasl-vulkan.so + asl_icd.aarch64.json<br/>（Mesa gfxstream ICD + Wayland WSI）"]
        GfxG["只读 gfxstream 客体库"]
        App --> EGL --> GfxG
        App --> VK
    end
    subgraph Sentry["gVisor Sentry（runtime/core/sentry）"]
        VirtGPU["/dev/dri/renderD128<br/>virtgpu GEM / Blob / DMA-BUF sync / sync_file"]
        SCM["decorfs SCMSender<br/>dmabuf / sync_file / tmpfs memfd / pipe"]
        GfxG --> VirtGPU
        VK --> VirtGPU
        App -->|"AF_UNIX / SCM_RIGHTS"| SCM
    end
    subgraph Host["Android DisplayRole（runtime/display）"]
        WL["纯 Rust 标准 Wayland Server<br/>wayland-0 · calloop 异步 fence"]
        KQ["KumquatServer<br/>(st_dev, st_ino) → cb_handle · AHB→EGLImage 零拷贝"]
        Comp["VsyncPresenter（API 26 AChoreographer）<br/>CompositorGl 单 Pass / 全屏直出 post()"]
        VirtGPU --> KQ
        SCM --> WL
        WL --> KQ
        WL --> Comp
    end
    Comp --> Surface["ANativeWindow / DisplayActivity"]
```

## 架构分层与职责

| 职责 | 实现 |
| --- | --- |
| 宿主标准 Wayland Server、Vulkan 后端与硬件合成 | `runtime/display/native/`（纯 Rust `wayland-server` + `wayland-protocols*` + `calloop` + `kbvm`，无宿主 C `libwayland`）在按容器派生的 `DisplayRole` Worker（`display:<containerId>`）内监听 `<filesDir>/d/<hex16>/s/wayland-0` 并运行原版 `magma-gpu` Kumquat 服务（`<filesDir>/d/<hex16>/gpu`）。启动时同步执行硬件 EGL/GLES（≥ 3.2）与硬件 Vulkan 探测（仅接受 `INTEGRATED_GPU`/`DISCRETE_GPU`、API ≥ 1.1、图形队列及 `VK_ANDROID_external_memory_android_hardware_buffer` 所需扩展，拒绝 SwiftShader/Lavapipe）；探测通过后开启 `RENDERER_FLAG_USE_VK | RENDERER_FLAG_USE_EXTERNAL_BLOB` 并对外暴露 `CAPSET_GFXSTREAM_VULKAN`（3）。`stream_renderer.rs` 通过 `AHardwareBuffer_sendHandleToUnixSocket` + `DMA_BUF_IOCTL_SYNC` + `lseek(SEEK_END)` 提取真实内核 `dma-buf` FD（规避 Android 14 SELinux 对 `fstatfs` 的拦截，并在高通多 FD 句柄中选出主缓冲 FD）登记到 `(st_dev, st_ino) → cb_handle` 反查表。仓外补丁 [gfxstream_android_vulkan.patch](../../bazel/overlays/gfxstream_android_vulkan.patch) 启用 Android 原生 `libEGL.so` AHB→EGLImage 零拷贝跨 API 互操作（`ColorBufferGl::importAndroidHardwareBuffer` + `eglSetImageInfoANDROID`）、修复 GL+VK 共存下的 `BufferVk` `vulkanOnly` 与未映射内存 flush 保护，并在宿主仅为 Vulkan 1.1（缺 `vkQueueSubmit2`）时将 `VkSubmitInfo2` 降级到 `vkQueueSubmit`。3D 帧在 `calloop` 事件循环内异步等待写 fence 就绪后再提交给 API 26 `ALooper` + `AChoreographer` `VsyncPresenter`，全屏不透明单层直出 `fb->post()`，多层与视口缩放走 `CompositorGl` 单 Pass 合成。 |
| 跨边界 `SCM_RIGHTS` 与 `virtgpu` | `runtime/core/sentry/pkg/sentry/fsimpl/decorfs/scm_sender.go` 通过 `3rdparty/gvisor` 通用 `transport.HostRightsExporter` / `RightsPreparer` 钩子导出四类客体 FD：`virtgpu` `dmabufFD`（底层宿主 `gemBacking` `memfd` 或内核 `dma-buf` FD + 关联的 `DMA_BUF_IOCTL_IMPORT_SYNC_FILE` 写 `hostFence`）、`syncFileFD`（底层宿主 `eventfd`/`sync_file`）、`tmpfs` 常规文件/客体 `memfd`（经 `tmpfs.PrepareHostMemFD` 惰性提升为宿主 `memfd`，`wl_shm` 零 UDS 拷贝直读）以及客体虚拟 pipe（通过有界后台桥接为真实宿主 pipe 供剪贴板使用）。`runtime/core/sentry/pkg/sentry/extensions/virtgpu/` 完整支持 `DRM_IOCTL_VIRTGPU_RESOURCE_CREATE_BLOB`（含内嵌 `GFXSTREAM_RESOURCE_CREATE_3D` 命令提交）、`DMA_BUF_IOCTL_SYNC` 透传到内核 `dma-buf` FD、多 capset 查询（`CAPSET_GFXSTREAM_GLES` / `CAPSET_GFXSTREAM_VULKAN`）与惰性上下文管理；`hosted/files` 与 `systrap` 支持对内核 `dma-buf` FD 做 `mmap` 与非零偏移页对齐映射。 |
| 客体 EGL / GBM / GLES / GL 与 Vulkan ICD 栈 | 客体图形包 `/mnt/asl/opt/graphics/lib/` 仅通过隐藏 `.metadata` 物化标准 SONAME 符号链接：`libEGL.so{,.1}` → `private/libasl-egl.so`、`libGLESv2.so{,.2}` → `private/libasl-gles.so`、`libGLESv1_CM.so{,.1}` → `private/libGLESv1_CM_emulation.so`、`libgbm.so{,.1}` → `private/libasl-gbm.so`、`libGL.so{,.1}` 与 `libOpenGL.so{,.0}` → `private/libmobileglues.so`。`libasl-egl.so`（`guest/graphics/egl`）实现 `EGL_KHR/EXT_platform_wayland`、`EGL_EXT_platform_device`、`EGL_MESA_platform_gbm`、`EGL_MESA_platform_surfaceless`、`EGL_EXT_device_*`、`EGL_EXT_image_dma_buf_import{,_modifiers}`，并按 `eglBindAPI` 将桌面 `EGL_OPENGL_API` 路由到 `libmobileglues.so` 导出的 `mg_egl_dispatch()`（`-DMG_NO_PUBLIC_EGL` 避免符号冲突）。硬件 Vulkan ICD（`/mnt/asl/opt/graphics/lib/private/libasl-vulkan.so` + `/mnt/asl/opt/graphics/share/vulkan/icd.d/asl_icd.aarch64.json`）由固定提交的 `@mesa` gfxstream Vulkan ICD 与 Mesa Wayland WSI 交叉编译而成，经仓外补丁 [mesa_guest_vulkan.patch](../../bazel/overlays/mesa_guest_vulkan.patch) 落地三项关键语义：① **M1** 强校验 `CAPSET_GFXSTREAM_VULKAN` 能力位，宿主无硬件 Vulkan 时 cleanly 返回失败；② **S1** 启用零拷贝 `zwp_linux_dmabuf_v1`（`WSI_WL_BUFFER_NATIVE`）与全链路 `wp_linux_drm_syncobj_v1` + `vk_drm_syncobj` 显式 timeline 同步（移除 `wait_before_present` CPU 停顿，通过导出 fence + `DRM_IOCTL_VIRTGPU_EXECBUFFER` 异步物化 acquire timeline 点，在宿主 `calloop` 上非阻塞等待就绪后再合成）；③ **M2** 在 `vkFlushMappedMemoryRanges` / `vkInvalidateMappedMemoryRanges` 上对导出 `dma-buf` FD 执行 `DMA_BUF_IOCTL_SYNC`，使非一致 `HOST_VISIBLE | HOST_CACHED` 内存缓存严格一致。`libasl-vulkan.so` 采用标准 `DT_NEEDED: libwayland-client.so.0`，同时在 `lib/private/` 随包提供 Debian ARM64 `libwayland-client.so.0` 与 `libffi.so.8`（经 `$ORIGIN` `DT_RPATH` 回退）：Wayland 应用经 glibc SONAME 去重自动共享容器内 `libwayland-client.so.0`，无 Wayland 库的最小 Vulkan Compute 容器则自动回退到随包库。 |
| Android 侧输入与原生显示页 | `runtime/display/android` 提供 `DisplayRole`、`DisplayInputBridge`（触控板/直触/10 点多点/实体键鼠/`requestPointerCapture` 相对锁定）、`DisplayInputConnection`（中/英/Emoji 预编辑与提交）与 `DisplayClipboardSync`，通过 UniFFI 直接喂给宿主 `wl_seat` / `zwp_text_input_v3` / `wl_data_device`。`app/` 提供 Jetpack Compose 全屏实色 [DisplayActivity](../../app/src/main/java/com/github/rosetta/app/DisplayActivity.kt) 与远控套件（悬浮球、底置远控中心、虚拟鼠标垫、扩展键栏、快捷组合键面板、设置页、手势反馈与 `DisplayViewport` 1.0×–4.0× 宿主 GPU 缩放平移）；`3rdparty/arcane` 仅在本地环境（`isRosettaBridgeAvailable() && envId === '0'`）展示 Display/Audio 开关、列表入口与详情页实时状态卡片（就绪状态与活跃窗口数）。 |

## 容器接入与三种运行形态

容器声明 `--label dev.rosetta.display=true`（可同时配 `--label dev.rosetta.audio=true`）启动后，引擎自动：

- 在宿主创建 `<filesDir>/d/<hex16>`（`gpu` 供 Sentry `virtgpu` 连接，`s/` 只读 bind 至 `/mnt/asl/run/wayland` 并由 `DisplayRole` 暴露 `wayland-0`）；
- 在 `/mnt/asl/run/xdg` 挂载容器用户可写的 `tmpfs`（`mode=0700`），由 Sentry 预建 `wayland-0 -> ../wayland/wayland-0` 符号链接并持有 `wayland-0.lock` 独占 `flock`；
- 为初始进程与 `docker exec` 自动注入默认环境变量（显式覆盖优先）：`WAYLAND_DISPLAY=wayland-0`、`XDG_RUNTIME_DIR=/mnt/asl/run/xdg`、`GFXSTREAM_TRANSPORT=virtio-gpu-pipe`、`GFXSTREAM_TESTDATA_PATH=/mnt/asl/opt/graphics/lib/private`、`MG_DIR_PATH=/mnt/asl/opt/graphics/share/mobileglues`、`LD_LIBRARY_PATH` 追加 `/mnt/asl/opt/graphics/lib`；当宿主 Kumquat 宣告 `CAPSET_GFXSTREAM_VULKAN` 时，再按条件注入 `VK_DRIVER_FILES=/mnt/asl/opt/graphics/share/vulkan/icd.d/asl_icd.aarch64.json`；
- 启用虚拟 DRM 渲染节点 `/dev/dri/renderD128`（字符设备 `226:128` 与只读 `/sys/dev/char/226:128` 拓扑）。

客体无需任何特殊补丁或手动环境变量，直接支持四类形态：

1. **单 Wayland 2D/3D 应用直连**：直接执行 `foot`、`glmark2-es2-wayland`、`glmark2-wayland`、`vkcube-wayland` 等程序（或用 `/mnt/asl/opt/graphics/bin/asl-desktop-session <cmd>` 自动设置 `GDK_BACKEND`/`QT_QPA_PLATFORM`/`SDL_VIDEODRIVER` 与 `dbus-run-session`）；
2. **容器内未修改第三方 Wayland 合成器/桌面**：通过发行版包管理器安装 `labwc`、`weston`、`sway`、`kwin_wayland` 或 `mutter`，以其原生 Wayland 嵌套后端直连宿主 `wayland-0`（例如 `WLR_BACKENDS=wayland WLR_RENDERER=gles2 WLR_WL_OUTPUTS=1 labwc`），内部可并发运行 `swaybg`、`waybar`、2D 应用、GLES/桌面 GL 应用以及硬件 Vulkan 应用（DMA-BUF 零拷贝跨 API 合成）；
3. **标准 `Xwayland`**：直接启动 `Xwayland`（默认 glamor 硬件加速或 `-shm`）或在 `labwc` 等桌面中启用内置 rootless `Xwayland`，运行传统 X11 应用；
4. **独立无窗口 Vulkan / Compute 应用**：容器只需标准 Vulkan loader（`libvulkan1`），无需安装 `libwayland-client0` 即可执行 `vulkaninfo` 与 Vulkan Compute / Transfer 工作负载。

## 构建与校验

全部客体图形组件（`guest/graphics/{egl,gbm,gles}`、`3rdparty/gfxstream` 7 个客体库、`@mesa` gfxstream Vulkan ICD 与 Wayland WSI、`3rdparty/mobileglues`）与宿主显示服务（`runtime/display`）由仓库根 Bazel（`MODULE.bazel`）统一交叉编译；宿主 `DisplayRole` 无任何 C `libwayland`、`wlroots`、`labwc`、`libxml2` 或 `display.proto` 依赖（`@expat`、`@wayland` 与 `@wayland_protocols` 仅作为编译期 `wayland-scanner` 协议代码生成工具用于构建客体 Vulkan Wayland WSI）：

```sh
bazel build //guest/graphics:assets_tree                                                   # 交叉编译并校验 Linux ARM64 客体图形包
bazel build --config=android_debug //runtime/display:libgfxstream_backend.so //runtime/display:librosetta_display.so
bazel test //guest/graphics/... //runtime/display/...                                      # 宿主单测、Clippy、16KB 对齐与 API 26 符号审计
```

- **客体包校核（`guest/graphics/pack_bundle.py`）**：使用固定 Debian ARM64 sysroot（`@winsys_guest_sysroot` 含 `glibc 2.37`、`libc++ 18`、`libwayland-client0`/`libwayland-dev` 与 `libffi8`，全部私有运行库与回退 `libwayland-client.so.0`/`libffi.so.8` 隔离在 `lib/private/`）与 NDK 工具链编译；强制校核 AArch64 ELF64、GLIBC 符号上限（≤ `2.38`）、`DT_RPATH`（禁用 `DT_RUNPATH`，`private/` 内部库统一设为 `$ORIGIN:$ORIGIN/private:$ORIGIN/..`，`libmobileglues.so` 设为 `$ORIGIN:$ORIGIN/..`）以及符号隔离断言（`libmobileglues.so` 零 `egl*` 符号且导出 `mg_egl_dispatch`/`glActiveTextureARB`；`libasl-egl.so` 零 `gl*` 符号且导出 `eglCreateImageKHR`/`eglQueryDmaBufFormatsEXT`/`eglQueryDevicesEXT`；`libasl-gbm.so` 导出 `gbm_*`；`libasl-gles.so` 导出 `glGetString`/`glGetStringi`/`glEGLImageTarget*`；`libasl-vulkan.so` 严格仅导出 `vk_icd*` 入口，并校验 `asl_icd.aarch64.json` 指向正确路径）。
- **宿主渲染库（`runtime/display/native`）**：面向 `//bazel/platforms:android_arm64_api26` 编译并保持 `3rdparty/gfxstream` 只读；经仓外补丁 [gfxstream_android_native_window.patch](../../bazel/overlays/gfxstream_android_native_window.patch) 与 [gfxstream_android_vulkan.patch](../../bazel/overlays/gfxstream_android_vulkan.patch) 启用 Android 原生窗口后端、AHB→EGLImage 零拷贝跨 API 互操作及 Vulkan 1.1 `VkSubmitInfo2` 降级，启动时设置 `ANDROID_EGL_ON_EGL=1` 使 `GLEScontext::setupImageBlitState()` 编译 `#version 300 es`，树外 [android_window_bridge.cpp](../../runtime/display/native/bridge/android_window_bridge.cpp) 导出 `rosetta_gfxstream_*` C ABI。`elf_audit_test` 强制校验全部 `PT_LOAD` 16 KB 页对齐（`p_align >= 0x4000`）与 API 26 动态符号表。[版本配置](../../bazel/toolchains/android_versions.bzl) · [宿主构建](../../runtime/display/native/BUILD.bazel)
