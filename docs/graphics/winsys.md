# winsys 的 Linux 纯 Wayland 窗口接入

**宿主 `DisplayRole` 在 Android 进程内直接提供标准 Wayland Server（`/mnt/asl/display/sock/wayland-0`）与 API 26–37 单一硬件合成管线；客体仅交付标准 `libEGL`/`libGLESv2`/`libgbm`/`libGL` 图形运行库，不再打包自交付合成器或私有控制协议。** 容器开启 `dev.rosetta.display=true` 后，单一 Wayland 2D/3D 应用、容器内直接安装的未修改第三方 Wayland 合成器/桌面（如 `labwc`、`weston`、`sway`、`kwin_wayland`、`mutter`）以及标准 `Xwayland` 均可通过标准 Wayland 与 DMA-BUF 路径开箱运行。硬件 Vulkan 尚未接入，现行开放硬件 GLES 与桌面 OpenGL（MobileGlues）。

```mermaid
flowchart LR
    subgraph Guest["Linux ARM64 容器"]
        App["单 Wayland 应用 / 第三方桌面（labwc 等）/ Xwayland"]
        EGL["libasl-egl.so + libasl-gbm.so<br/>libasl-gles.so + libmobileglues.so"]
        GfxG["只读 gfxstream 客体库"]
        App --> EGL --> GfxG
    end
    subgraph Sentry["gVisor Sentry（runtime/core/sentry）"]
        VirtGPU["/dev/dri/renderD128<br/>virtgpu GEM / sync_file"]
        SCM["decorfs SCMSender<br/>dmabuf / sync_file / tmpfs memfd / pipe"]
        GfxG --> VirtGPU
        App -->|"AF_UNIX / SCM_RIGHTS"| SCM
    end
    subgraph Host["Android DisplayRole（runtime/display）"]
        WL["纯 Rust 标准 Wayland Server<br/>wayland-0 · calloop 异步 fence"]
        KQ["KumquatServer<br/>(st_dev, st_ino) → cb_handle"]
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
| 宿主标准 Wayland Server 与硬件合成 | `runtime/display/native/`（纯 Rust `wayland-server` + `wayland-protocols*` + `calloop` + `kbvm`，无宿主 C `libwayland`）在按容器派生的 `DisplayRole` Worker（`display:<containerId>`）内直接监听 `<filesDir>/d/<hex16>/s/wayland-0` 并运行原版 `magma-gpu` Kumquat 服务（`<filesDir>/d/<hex16>/gpu`）。实现 `wl_compositor`（v6）、`wl_subcompositor`、`wl_shm`（`ShmPool` 脏矩形 BGRA→RGBA8 上传）、`wl_output`（`ASL-1`）、`wp_viewporter`、`wp_fractional_scale_v1`、`wp_presentation`、`zwp_linux_dmabuf_v1`（v4，按宿主 `memfd` `(st_dev, st_ino)` O(1) 反查 `cb_handle`）、`zwp_linux_explicit_synchronization_v1`、`xdg_wm_base`（最大化/浮动/弹窗栈）、`zwlr_layer_shell_v1`、`zxdg_decoration_manager_v1`、`wl_seat`（指针/键盘 XKB `F_SEAL_FUTURE_WRITE` `memfd`/10 点触控）、`zwp_relative_pointer_v1`、`zwp_pointer_constraints_v1`、`zwp_text_input_manager_v3` 与 `wl_data_device_manager`/`zwlr_data_control_manager_v1` 双向剪贴板。3D 帧在 `calloop` 事件循环内异步等待写 fence 就绪后再提交给 API 26 `ALooper` + `AChoreographer` `VsyncPresenter`，全屏不透明单层自动直出 `fb->post()`，多层与视口缩放走 `CompositorGl` 单 Pass 合成。 |
| 跨边界 `SCM_RIGHTS` 与 `virtgpu` | `runtime/core/sentry/pkg/sentry/fsimpl/decorfs/scm_sender.go` 通过 `3rdparty/gvisor` 通用 `transport.HostRightsExporter` / `RightsPreparer` 钩子导出四类客体 FD：`virtgpu` `dmabufFD`（底层宿主 `gemBacking` `memfd` + 关联的 `DMA_BUF_IOCTL_IMPORT_SYNC_FILE` 写 `hostFence`）、`syncFileFD`（底层宿主 `eventfd`/`sync_file`）、`tmpfs` 常规文件/客体 `memfd`（经 `tmpfs.PrepareHostMemFD` 惰性提升为宿主 `memfd`，`wl_shm` 零 UDS 拷贝直读）以及客体虚拟 pipe（通过有界后台桥接为真实宿主 pipe 供剪贴板使用）。`runtime/core/sentry/pkg/sentry/extensions/virtgpu/` 为无显式 `CONTEXT_INIT` 的 `PRIME_FD_TO_HANDLE` / `RESOURCE_CREATE` 调用方惰性创建唯一隐式 Kumquat 上下文并按 `handleEntry.refCount` 管理句柄生命周期，使嵌套合成器跨进程导入与释放客户端 DMA-BUF 零泄漏。 |
| 客体 `libglvnd` 风格 EGL / GBM / GLES / GL 栈 | 客体图形包 `/mnt/asl/graphics/lib/` 通过隐藏 `.metadata` 物化标准 SONAME 符号链接：`libEGL.so{,.1}` → `winsys/libasl-egl.so`、`libGLESv2.so{,.2}` → `winsys/libasl-gles.so`、`libGLESv1_CM.so{,.1}` → `winsys/libGLESv1_CM_emulation.so`、`libgbm.so{,.1}` → `winsys/libasl-gbm.so`、`libGL.so{,.1}` 与 `libOpenGL.so{,.0}` → `libmobileglues.so`。`libasl-egl.so`（`guest/graphics/egl`）完整实现 `EGL_KHR/EXT_platform_wayland`、`EGL_EXT_platform_device`、`EGL_MESA_platform_gbm`、`EGL_MESA_platform_surfaceless`、`EGL_EXT_device_*`、`EGL_EXT_image_dma_buf_import{,_modifiers}`（经 `EmulatedAHardwareBuffer` 导入第三方客户端 DMA-BUF 供嵌套合成器纹理采样，无修改只读 `3rdparty/gfxstream`），并按 `eglBindAPI` 将桌面 `EGL_OPENGL_API` 上下文按需路由到 `libmobileglues.so` 导出的 `mg_egl_dispatch()`（`-DMG_NO_PUBLIC_EGL` 隐藏公开 `egl*` 符号杜绝符号冲突与递归）。`libasl-gbm.so`（`guest/graphics/gbm`）提供基于 `/dev/dri/renderD128` virtio-gpu ioctl 的标准 GBM ABI；`libasl-gles.so`（`guest/graphics/gles`）包装 `libGLESv2_emulation.so`，配合 `libasl-egl.so` 的 GLES 2.0 → 3.0+ 上下文提升声明 `GL_EXT_unpack_subimage`，使 `wlroots`/`weston`/`Xwayland` 直接启用硬件 GLES2 渲染；`3rdparty/mobileglues` 同步补齐 `RTLD_LOCAL` `glXGetProcAddress`、`glActiveTextureARB` 与无 GLX 查询入口以兼容 `libepoxy` 和 `Xwayland` glamor。 |
| Android 侧输入与原生显示页 | `runtime/display/android` 提供 `DisplayRole`、`DisplayInputBridge`（触控板/直触/10 点多点/实体键鼠/`requestPointerCapture` 相对锁定）、`DisplayInputConnection`（中/英/Emoji 预编辑与提交）与 `DisplayClipboardSync`，通过 UniFFI 直接喂给宿主 `wl_seat` / `zwp_text_input_v3` / `wl_data_device`。`app/` 提供 Jetpack Compose 全屏实色 [DisplayActivity](../../app/src/main/java/com/github/rosetta/app/DisplayActivity.kt) 与远控套件（悬浮球、底置远控中心、虚拟鼠标垫、扩展键栏、快捷组合键面板、设置页、手势反馈与 `DisplayViewport` 1.0×–4.0× 宿主 GPU 缩放平移）；`3rdparty/arcane` 仅在本地环境（`isRosettaBridgeAvailable() && envId === '0'`）展示 Display/Audio 开关、列表入口与详情页实时状态卡片（就绪状态与活跃窗口数）。 |

## 容器接入与三种运行形态

容器声明 `--label dev.rosetta.display=true`（可同时配 `--label dev.rosetta.audio=true`）启动后，引擎自动：

- 在宿主创建 `<filesDir>/d/<hex16>`（`gpu` 供 Sentry `virtgpu` 连接，`s/` 只读 bind 至 `/mnt/asl/display/sock` 并由 `DisplayRole` 暴露 `wayland-0`）；
- 在 `/mnt/asl/display/runtime` 挂载容器用户可写的 `tmpfs`（`mode=0700`）；
- 为初始进程与 `docker exec` 自动注入默认环境变量（显式覆盖优先）：`WAYLAND_DISPLAY=/mnt/asl/display/sock/wayland-0`、`XDG_RUNTIME_DIR=/mnt/asl/display/runtime`、`GFXSTREAM_TRANSPORT=virtio-gpu-pipe`、`GFXSTREAM_TESTDATA_PATH=/mnt/asl/graphics/lib/winsys`、`MG_DIR_PATH=/mnt/asl/graphics/share/winsys` 及 `LD_LIBRARY_PATH` 追加 `/mnt/asl/graphics/lib`；
- 启用虚拟 DRM 渲染节点 `/dev/dri/renderD128`（字符设备 `226:128` 与只读 `/sys/dev/char/226:128` 拓扑）。

客体无需任何特殊补丁或手动环境变量，直接支持三种形态：

1. **单 Wayland 2D/3D 应用直连**：直接执行 `foot`、`glmark2-es2-wayland`、`glmark2-wayland` 等程序（或用 `/mnt/asl/graphics/bin/asl-desktop-session <cmd>` 自动设置 `GDK_BACKEND`/`QT_QPA_PLATFORM`/`SDL_VIDEODRIVER` 与 `dbus-run-session`）；
2. **容器内未修改第三方 Wayland 合成器/桌面**：通过发行版包管理器安装 `labwc`、`weston`、`sway`、`kwin_wayland` 或 `mutter`，以其原生 Wayland 嵌套后端直连宿主 `wayland-0`（例如 `WLR_BACKENDS=wayland WLR_RENDERER=gles2 WLR_WL_OUTPUTS=1 labwc`），内部可正常启动 `swaybg`、`waybar`、窗口化 2D 应用及窗口化 3D GLES/桌面 GL 应用；
3. **标准 `Xwayland`**：直接启动 `Xwayland`（默认 glamor 硬件加速或 `-shm`）或在 `labwc` 等桌面中启用内置 rootless `Xwayland`，运行传统 X11 应用。

## 构建与校验

全部客体图形组件（`guest/graphics/{egl,gbm,gles}`、`3rdparty/gfxstream` 7 个客体库、`3rdparty/mobileglues`）与宿主显示服务（`runtime/display`）由仓库根 Bazel（`MODULE.bazel`）统一交叉编译，无宿主 C `libwayland`、`wlroots`、`labwc`、`libxml2`、`expat` 或 `display.proto` 依赖：

```sh
bazel build //guest/graphics:assets_tree                                                   # 交叉编译并校验 Linux ARM64 客体图形包
bazel build --config=android_debug //runtime/display:libgfxstream_backend.so //runtime/display:librosetta_display.so
bazel test //guest/graphics/... //runtime/display/...                                      # 宿主单测、Clippy、16KB 对齐与 API 26 符号审计
```

- **客体包校核（`guest/graphics/pack_bundle.py`）**：使用固定 Debian ARM64 sysroot（`@winsys_guest_sysroot` 含 `glibc 2.37` + `libc++ 18`，私有 `libc++.so.1`/`libc++abi.so.1`/`libunwind.so.1` 隔离在 `lib/winsys/`）与 NDK 工具链编译；强制校核 AArch64 ELF64、GLIBC 符号上限（≤ `2.38`）、`DT_RPATH`（禁用 `DT_RUNPATH`，`winsys/` 库统一设为 `$ORIGIN:$ORIGIN/winsys:$ORIGIN/..` 以兼容经 `lib/` 符号链接加载时的 glibc `$ORIGIN` 展开）以及符号隔离断言（`libmobileglues.so` 零 `egl*` 符号且导出 `mg_egl_dispatch`/`glActiveTextureARB`；`libasl-egl.so` 零 `gl*` 符号且导出 `eglCreateImageKHR`/`eglQueryDmaBufFormatsEXT`/`eglQueryDevicesEXT`；`libasl-gbm.so` 导出 `gbm_*`；`libasl-gles.so` 导出 `glGetString`/`glGetStringi`/`glEGLImageTarget*`）。
- **宿主渲染库（`runtime/display/native`）**：面向 `//bazel/platforms:android_arm64_api26` 编译并保持 `3rdparty/gfxstream` 只读；经仓外补丁 [gfxstream_android_native_window.patch](../../bazel/overlays/gfxstream_android_native_window.patch) 启用 Android 原生窗口后端，启动时设置 `ANDROID_EGL_ON_EGL=1` 使 `GLEScontext::setupImageBlitState()` 编译 `#version 300 es`，树外 [android_window_bridge.cpp](../../runtime/display/native/bridge/android_window_bridge.cpp) 导出 `rosetta_gfxstream_*` C ABI。`elf_audit_test` 强制校验全部 `PT_LOAD` 16 KB 页对齐（`p_align >= 0x4000`）与 API 26 动态符号表。[版本配置](../../bazel/toolchains/android_versions.bzl) · [宿主构建](../../runtime/display/native/BUILD.bazel)
