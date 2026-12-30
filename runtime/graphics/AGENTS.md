# runtime/graphics 模块约定

本文件覆盖 `runtime/graphics/{kotlin/{api,server,client},rust/{server,client},assets}/` 与 `guest/graphics/`，与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构见 [docs/subsystems/graphics/architecture.md](../../docs/subsystems/graphics/architecture.md)。

## 模块边界与纯原生驱动分包

- 零其他 `runtime/*` 兄弟模块或 `//app` 依赖；硬编解码/VA-API 已归属 `runtime/codec/` 与 `guest/codec/vaapi/`。
- `kotlin/api` 为薄契约与 `VulkanDriverSplitProbe`（零 `server`/`graphics_uniffi` 依赖）；`kotlin/client` 仅依 `kotlin/api`，对外只暴露 `DisplayActivity`、`DisplayClient` 与 UniFFI `DisplayInputClient`。
- 3 个 Vulkan 驱动分包 `graphics_{turnip,panvk,radv}` 为 `feature_deps = []`、`android:hasCode="false"` 的**纯原生分包**（`include_in_monolithic = False`，已删 `kotlin/{turnip,panvk,radv}` 与 `VulkanDriverSplitProvider`），由 `VulkanDriverSplitProbe` 直映探测。
- 驱动大小/版本由构建期 `VulkanDriver{Size,Version}Manifest` 生成；GPU 经轻量 `HostGpuProbe`（EGL14/GLES20）按 `Build.FINGERPRINT` 缓存——**严禁在 `:main` 触碰 `libvulkan.so`**。自定义驱动经 `ZipArchiveInspector.assertNoSymlinks` 与 `Elf64Inspector` 校验。

## 关键不变量与雷区

- **无头渲染与呈现**：`libgfxstream_backend.so` 绝不建窗口 `EGLSurface` 或调 `eglTerminate(EGL_DEFAULT_DISPLAY)`；拒绝软件 GPU；Tier 1 HWC（≤8 层）与 Tier 2 EGL（复用 `asl_ndk_compat::egl` + `asl_media::egl_blitter`，`debug.asl.presenter=egl` 回归）独占 `asl-vsync`，静态桌面零唤醒。`KmsServer` / `VsyncPresenter` 按 `(cb_handle, ahb_generation)` 追踪可变槽位更新。
- **自定义 Vulkan 驱动校验与 Kumquat**：自定义驱动按需 `dlopen("libadrenotools.so")`（支持 `apk!/lib/arm64-v8a/` 直映）并在 **`/proc/self/maps` 校验文件 `(dev, ino)` 及映射偏移区间**杜绝静默回落系统驱动。`KumquatServer` 限并发 `MAX_ACTIVE_CLIENTS = 128`；外部 AHB 复用 `asl_media::ahb_pool`（单测用 `MockAhbTransport`，无 macOS 模拟层）。
- **7 节点 `evdev`、手写笔与外接投屏**：暴露 `/dev/input/event0..6`（触控/键盘/相对鼠/绝对指针/手写笔/数位板/触控板）；支持单输出 `Presentation`、OLED 伴侣与 Pointer Capture；识别 `AKEYCODE_STYLUS_BUTTON_TAIL` (311)，OPPO `DOUBLE_CLICK` 权限声明于 `kotlin/client/src/main/AndroidManifest.xml`（不给 `registerReceiver` 加权限）。
- **剪贴板与驱动导出/API 下限**：宿客全发端强制 **128 KiB** 与 `text/*` 限流。`libvulkan_freedreno.so`（Turnip，API 30+ `@LIBC_R`）**仅导出 `HMI`**；`libvulkan_radeon.so`（RADV，API 30+ `@LIBC_R`）与 PanVK（API 29+，`panvk_bifrost_so` `DT_SONAME=libvulkan_panfrost.so`）均导出 `vk_icdGetInstanceProcAddr` 与 `HMI`；所有 `.so` 须过 ELF 审计与 `no_handwritten_c_ffi`。
