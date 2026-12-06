# runtime/display 模块约定

本文件覆盖 `runtime/display/android/`（Android 侧 Role 与输入桥）、`runtime/display/native/`（宿主纯 Rust 标准 Wayland Server、Kumquat GPU 服务与 VSYNC 合成桥接）与 `guest/graphics/`（客体 `libasl-egl.so`、`libasl-gbm.so`、`libasl-gles.so`、`libasl-vulkan.so`、gfxstream 客体库与 MobileGlues 图形栈），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

`runtime/display/android`（包 `com.github.rosetta.sys.display`）只依赖 `//framework/worker/runtime`（以 `@AutoService(RoleFactory::class)` 注册命名子角色 `RoleKey("display")` 对应的 `DisplayRole`，参数为 `StringArgument`），并通过同域 Bazel 目标消费 `//runtime/display/native` 的宿主原生库（16 KB 页对齐的 `libgfxstream_backend.so`、`librosetta_display.so`）与 UniFFI Kotlin 绑定，App 打包时汇入拍平的客体图形资产（`assets/mnt/opt/graphics/`），不依赖 `//runtime/core/android` 或 `//app`。移除 `//runtime/display/android` 后，未开启 `dev.rosetta.display=true` 的容器与 Supervisor 保持原行为。

每个开启显示的容器由其 `SentryRole` 派生一个按 `display:<containerId>` 命名的独立 `DisplayRole` Worker 进程（`retainSelf = true`，随 `SentryRole.children()` 参与 Supervisor 重启领养与容器退出回收）。进程内运行：

- 硬件 EGL/GLES >= 3.2 与硬件 Vulkan >= 1.1 启动探测（均拒绝 SwiftShader/Lavapipe 等软件实现，且不 `eglTerminate(EGL_DEFAULT_DISPLAY)`；硬件 Vulkan 探测通过后才开启 `CAPSET_GFXSTREAM_VULKAN` 与 Android AHB→EGLImage 零拷贝互操作）；
- 嵌入式 Kumquat GPU 服务（复用 `magma-gpu` 线协议 + `stream_renderer_*` C ABI 与经仓外补丁构建的 `libgfxstream_backend.so`，监听 `<dir>/gpu`，处理 3D 资源与 blob 导出，经 `DMA_BUF_IOCTL_SYNC` + `lseek` 提取 AHB 内核 `dma-buf` FD 并维护 `(st_dev, st_ino) -> cb_handle` 反查表，在客户端断连时按上下文回收残留资源）；
- 原生纯 Rust 标准 Wayland Server（`wayland-server` + `wayland-protocols*` + `calloop` + `kbvm`，监听 `<dir>/s/wayland-0`，无宿主 C `libwayland`、`display.proto` 或独立 `control`/`input` socket）：覆盖 `wl_compositor`、`wl_subcompositor`、`wl_shm`、`wl_output`（`ASL-1`）、`wp_viewporter`、`wp_fractional_scale_v1`、`wp_presentation`、`zwp_linux_dmabuf_v1`（v4）、`wp_linux_drm_syncobj_v1`（全链路 Linux DRM timeline `drm_syncobj` 显式同步，禁止再引入已废弃的 `zwp_linux_explicit_synchronization_v1`）、`xdg_wm_base`、`zwlr_layer_shell_v1`、`zxdg_decoration_manager_v1`、`wl_seat`（指针/键盘/10 点触控）、`zwp_relative_pointer_v1`、`zwp_pointer_constraints_v1`、`zwp_text_input_manager_v3`、`wl_data_device_manager` 与 `zwlr_data_control_manager_v1`，在 `calloop` 上异步等待 3D acquire timeline 点就绪后再提交帧并在合成/替换后信号 release timeline 点，将剪贴板/指针锁定/IME 与活跃窗口计数经 UniFFI 回调与 `IDisplayListener` 转发给 UI；
- 无头模式 `libgfxstream_backend.so`（不创建宿主 `EGLSurface`、不运行 AEMU `CompositorGl`/`FrameBuffer::post`，仅负责客体 Vulkan/GLES 渲染并导出带 `AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY` 标志的 `AHardwareBuffer`）与按 Android API 分层的原生呈现器：
  - Tier 1（API 29+ 主路径，`SurfaceControlPresenter`）：`ASurfaceControl` + `ASurfaceTransaction` 原子提交，最多 8 层直接映射 HWC `DEVICE` 硬件 Overlay 扫描输出，零 GPU 二次合成，透传内核 `sync_file` acquire fence 并在 `OnComplete` 回调中提取真实 `latchTime` 与硬件 `previousReleaseFenceFd`；超过硬件 Overlay 上限、API 29–30 非全屏纯色层或非 SurfaceFlinger 窗口（如 `SurfaceTexture`）时自动降级到 Tier 2；
  - Tier 2（API 26–28 主路径与降级路径，`NativeEglPresenter`）：独立 `EGLContext` 单 Pass `samplerExternalOES` 合成器，支持 `EGL_ANDROID_native_fence_sync` GPU 侧 acquire/release fence 与 `eglSwapBuffersWithDamageKHR`，可通过 `debug.rosetta.presenter=egl` 强制回归；
  - 2D `wl_shm` 与光标使用原生 API 26 `AHardwareBuffer` 存储（`Native2dStore`），不再依赖 gfxstream `createColorBuffer`/`updateColorBuffer`；
  - 基于 `ALooper` + `AChoreographer`（API 26）的按需 VSYNC 呈现线程独占 `FramePresenter` 生命周期，静态桌面零空闲唤醒，`attachSurface`/`detachSurface` 通过同步控制队列串行执行；
- 通过 UniFFI 直接向 `wl_seat` 投递键盘、指针、触控、剪贴板与 IME 事件（无 `input` UDS）。

宿主目录按 `SHA-256(containerId)` 前 16 位十六进制确定性派生（`<filesDir>/d/<hex16>`，由 `DisplaySockets.socketDirectory` 与 `runtime/core/sentry/pkg/engine/runtime.go` 共用同一规则）：`<dir>/gpu` 供 Sentry 树外 `virtgpu` 直连，`<dir>/s/` 只读 bind 至容器 `/mnt/asl/run/wayland` 并仅暴露 `wayland-0`，容器 `/mnt/asl/run/xdg` 挂载可写 `tmpfs` 供 `XDG_RUNTIME_DIR` 使用，Sentry 并在其内预建 `wayland-0 -> ../wayland/wayland-0` 符号链接与 `flock` 锁定的 `wayland-0.lock`（使标准相对路径 `WAYLAND_DISPLAY=wayland-0` 可用且嵌套合成器自动顺延到 `wayland-1`）。容器删除时由引擎清理 `<dir>` 目录。

`libgfxstream_backend.so` 与 `librosetta_display.so` 均由 Bazel `elf_audit_test` 门禁（包含在 `bazel test //...`）逐项校验全部 `PT_LOAD` 段满足 16 KB 页对齐（`p_align >= 0x4000`）且动态导入符号全部落在 Android API 26 stub 或声明的同包库范围内。
