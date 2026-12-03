# winsys 的 Linux 纯 Wayland 窗口接入

winsys 让 Linux Wayland 程序通过原版只读 `3rdparty/gfxstream` 渲染。桌面 OpenGL（EGL Core GL）使用带多段着色器修复的 `3rdparty/mobileglues`（`rosetta` 分支），原生 EGL/GLES 程序直接使用同一个 Wayland EGL 平台层与 gfxstream GLES 客户端。历史 X11/GLX、DRI3 与 XImage 读回路径已全部移除，产品统一走纯 Wayland 零拷贝路径；硬件 Vulkan 尚未接入，现行仅开放硬件 GLES 与桌面 OpenGL。

| 职责 | 实现 |
| --- | --- |
| EGL 的 Wayland 平台 | Rust 实现 `EGL_KHR_platform_wayland` / `EGL_EXT_platform_wayland`，把 `wl_display` 映射到原版 gfxstream 的默认 EGL display，把标准 `wl_egl_window`（`WL_EGL_WINDOW_VERSION == 3`）交给私有窗口模块。[EGL 平台层](../../winsys/platform/src/display.rs) · [Surface 路由](../../winsys/platform/src/platform/surfaces.rs) |
| 原生窗口、GPU 资源与零拷贝提交 | Rust 负责 `VirtioGpuResource` 分配、最多三槽位轮转与尺寸变化，动态加载应用的 `libwayland-client.so.0` 并建立独立 `wl_event_queue`，经 [rosetta-gfxstream-unstable-v1.xml](../../winsys/protocol/rosetta-gfxstream-unstable-v1.xml) 将宿主 `color_buffer_id` 包装为标准 `wl_buffer`，并把 `presentFenceFd` 随 `set_acquire_fence` 提交给合成器，零整屏读回、零 CPU 像素拷贝。[Rust 资源管理](../../winsys/gfxstream/src/native.rs) · [Wayland 零拷贝呈现](../../winsys/gfxstream/src/wayland.rs) · [CXX 接口](../../winsys/gfxstream/src/bridge.rs) · [构造适配](../../winsys/gfxstream/include/window.hpp) |
| GL 语义与传输 | MobileGlues 来自子模块 `3rdparty/mobileglues`（组织 fork 的 `rosetta` 分支，上游基线 `97558a69`），多段源码转译合并后按一个字符串提交给 GLES。`3rdparty/gfxstream` 保持原版只读（`5c921810`），负责 GLES 编码、传输与 capset 选择。Vulkan 头文件由 `winsys/vcpkg.json` 经 vcpkg（`vulkan-headers`）提供。[前端构建](../../winsys/native/sources.cmake) · [gfxstream 构建](../../winsys/native/gfxstream.cmake) |
| 零客体 GLES 合成器接入 | `winsys/wlroots/`（Rust `cdylib` crate `wlroots-rosetta`）经 `bindgen` 对接固定 Debian ARM64 `wlroots 0.17.1` ABI，经 `prost-build` + `protoc-bin-vendored` 从 `proto/` 生成 Protobuf 编解码，产出仅导出 7 个 `wlr_*` 入口的 `libwlroots-rosetta.so`，经 `LD_PRELOAD` 接入未修改的 Ubuntu 24.04 `labwc 0.7.1`，无 `protobuf-c`、`wayland-scanner`、DRM/udev/libseat 或客体 GLES 依赖。2D `wl_shm` 表面经宿主共享 `memfd` 仅上传脏矩形，3D 表面直接复用 `cb_handle`，通过 Protobuf `PresentScene` 交宿主 `DisplayRole` 单 Pass 硬件合成；并在 `wlr_seat` 内直接桥接双向 `wl_data_device` 剪贴板、原生 `zwp_text_input_v3` 中/英/Emoji 输入法与指针锁定状态。 |
| 宿主显示与输入服务 | `:displaysys` 在独立 Worker（`display:<containerId>`）内运行原版 `magma-gpu` Kumquat 服务、控制面 `memfd` 合成池、`AChoreographer` VSYNC 与非阻塞 `input_event` 通道，并支持无闪切动态 `updateScale`、宿主 GPU 1.0×–4.0× 视口放大平移（`DisplayViewport` 裁剪投影与静态帧 VSYNC 重绘），以及 `LinuxInputCodec`、`DisplayInputBridge`（默认远控级触控板模式：dp 归一化防抖、亚像素累加、速度加速度曲线、单指轻点左键、长按/双指轻点右键、双击按住拖拽、双指滚动与捏合放大/平移、三指轻点开关软键盘、单手视口缩放、高分辨率虚拟滚轮、拖拽锁与触控可视化事件；另提供触屏直点与 10 点原生多点模式、实体鼠标悬停与 `requestPointerCapture` 相对锁定、实体键盘优先直传 `scanCode`、粘滞修饰键与软键盘 ASCII 组合键自动释放及失焦全释放）、`DisplayImeView` 与 `DisplayClipboardSync`。`ShmPool` 将 BGRA 2D 表面统一转为核心 GLES3 `RGBA8`（并为 `XRGB`/`XBGR` 填充不透明 Alpha），规避上游 `EmulationGl::isFormatSupported` 对 `B8G8R8A8_UNORM` 盲目返回 `true` 导致 `glTexImage2D(..., GL_BGRA8_EXT)` 在 Android GLES 3.2 失败的问题。容器声明 `dev.rosetta.display=true` 标签后自动挂载 `/mnt/asl/display/sock/{gpu,control,input}` 与 `/mnt/asl/graphics/`。 |
| 原生显示页与 Arcane 入口 | `:app` 基于 Jetpack Compose 与共用 [RosettaTheme](../../app/src/main/java/com/github/rosetta/app/RosettaTheme.kt) 提供全屏实色零模糊的 [DisplayActivity](../../app/src/main/java/com/github/rosetta/app/DisplayActivity.kt) 与移动端远控操作体系：[DisplayFloatingHandle](../../app/src/main/java/com/github/rosetta/app/DisplayFloatingHandle.kt)（2D 边缘磁吸与闲置自动贴边半隐藏悬浮球）、[DisplayControlHub](../../app/src/main/java/com/github/rosetta/app/DisplayControlHub.kt)（拇指可达底置远控中心：实时状态栏、三段操控模式切换与 4×2 图标快捷宫格）、[DisplayVirtualMousePod](../../app/src/main/java/com/github/rosetta/app/DisplayVirtualMousePod.kt)（可自由拖动的悬浮左/中/右键、拖拽锁与单指垂直滚轮滑条）、[DisplayExtraKeysBar](../../app/src/main/java/com/github/rosetta/app/DisplayExtraKeysBar.kt)（紧贴软键盘且支持展开 Fn/组合键行的扩展键栏）、[DisplayShortcutsSheet](../../app/src/main/java/com/github/rosetta/app/DisplayShortcutsSheet.kt)（无需弹起输入法的独立 PC 组合键/十字方向键/F1–F12 面板）、[DisplaySettingsSheet](../../app/src/main/java/com/github/rosetta/app/DisplaySettingsSheet.kt)（分组式 DPI/方向/缩放/灵敏度滑块/开关与手势速查）、[DisplayGestureFeedbackLayer](../../app/src/main/java/com/github/rosetta/app/DisplayGestureFeedbackLayer.kt)（长按右键蓄力环、点击波纹、拖拽锁定与缩放微指示条）及 [DisplayPreferences](../../app/src/main/java/com/github/rosetta/app/DisplayPreferences.kt) 持久化。通过 [DisplaySessionClient](../../app/src/main/java/com/github/rosetta/app/DisplaySessionClient.kt) 使用 `Context.BIND_IMPORTANT` 保大核调度、跨实例单调 `surfaceGeneration` 同步附着/解绑，配合完整 `configChanges` 防外设插拔重建 `SurfaceView`、二次返回防误触退出与 `MainActivity.suppressRestoreCapture` 消除返回 Arcane 闪烁；`3rdparty/arcane` 仅在本地环境（`isRosettaBridgeAvailable() && envId === '0'`）展示创建/编辑页 Display/Audio 标签开关、容器列表快捷入口及详情页实时状态卡片，经 `DashboardBridge`（`openDisplay` / `getDisplayState` / `listDisplays`）直连 `DisplayRole`。 |

## 原生 Wayland 桌面会话（Ubuntu 24.04 ARM64）

普通容器镜像即可运行完整的原生 Wayland 桌面，无需在框架内硬编码镜像或软件清单：

```dockerfile
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends \
    dbus-x11 labwc waybar swaybg fuzzel foot thunar mako-notifier \
    adwaita-icon-theme librsvg2-common fonts-noto-cjk fonts-noto-color-emoji \
    libasound2-plugins pulseaudio-utils glmark2-wayland glmark2-es2-wayland wl-clipboard
CMD ["/mnt/asl/graphics/bin/rosetta-desktop-session"]
```

使用 `--label dev.rosetta.display=true --label dev.rosetta.audio=true` 启动容器后，`/mnt/asl/graphics/bin/rosetta-desktop-session` 会自动：

1. 将 `/tmp/kumquat-gpu-0` 软链指向 `/mnt/asl/display/sock/gpu`，并在 `$XDG_RUNTIME_DIR/rosetta-mg` 准备可写 MobileGlues 配置；
2. 仅以 `ROSETTA_GRAPHICS_LIB`、`XCURSOR_SIZE=32`、`LANG=C.UTF-8`、`XDG_CONFIG_DIRS=/mnt/asl/graphics/share/xdg:...` 与 `LD_PRELOAD=/mnt/asl/graphics/lib/libwlroots-rosetta.so` 在 `dbus-run-session` 内启动未修改的 `labwc`（使用 `/mnt/asl/graphics/share/labwc/` 的 Rosetta 实色暗主题与底部 `waybar` 配置，并为 `foot` / `fuzzel` 提供手机可读字号与配套主题，用户主目录存在自定义配置时自动优先）；
3. `wlr_backend_autocreate` 随即剥离自身的 `LD_PRELOAD` 并向子进程注入 `LD_LIBRARY_PATH=/mnt/asl/graphics/lib`，保证 `labwc` 本身零客体 GLES / 零 Kumquat 开销，而其拉起的全部桌面与 3D 应用自动走硬件加速。

## 构建与安装

四个 Rust crate（`winsys`、`winsys-platform`、`winsys-window`、`wlroots-rosetta`）均属于仓库根 Cargo workspace，共用根目录 `Cargo.lock` 与构建 profile。客体图形包与宿主渲染库统一由 Gradle 在 macOS/Linux 宿主上自动交叉编译，宿主无需手工安装 Bazel、Clang 18、patchelf、`protobuf-c`、`wayland-scanner` 或 Docker：

```sh
./gradlew :winsys:guestGraphics   # 交叉编译并校验 Linux ARM64 客体图形包（winsys/build/guest-arm64/bundle）
./gradlew :winsys:clippy          # 以 aarch64-unknown-linux-gnu 检查全部四个 winsys crate
```

`:winsys:guestSysroot` 按固定 Debian `20240415T000000Z` 快照与 SHA-256 校验解包 ARM64 `glibc 2.37`、`libc++ 18` 运行库与 `wlroots 0.17.1` 头文件/桩库；`:winsys:prepareGuestToolchain` 直接复用已固定 Android NDK 内置的 Clang/LLD/LLVM 工具（通过 `toolchains_llvm` 的 `toolchain_root` 零下载接入 Bazel），统一供给 `3rdparty/gfxstream`、MobileGlues、Cargo 与 2 KB 转发 DSO；链接阶段直接写入 `DT_RPATH`（禁用 `DT_RUNPATH`），打包后由 `llvm-readelf` 与 `llvm-nm` 强制校核 AArch64 ELF64、无 `DT_RUNPATH`、GLIBC 版本上限（≤ `2.38`）及 `libwlroots-rosetta.so` 仅导出 7 个 `wlr_*` 符号且不依赖 `libEGL`/`libGLESv2`/`libc++`/`libprotobuf-c`。`:displaysys:stageDisplayAssets` 强制依赖 `:winsys:guestGraphics`，任何 APK 构建都会自动携带完整客体图形包。

### Android 宿主渲染库

构建需要项目指定的 NDK、SDK CMake、Bazel 和 Rust `aarch64-linux-android` 目标：

```sh
./gradlew :winsys:androidRenderer
```

输出为 `winsys/build/android-arm64/out/`（通过 Gradle 配置 `androidRendererOutput` / `Usage("winsys-android-renderer")` 向 `:displaysys` 导出 `libgfxstream_backend.so`、`android_window_bridge.h`、`virtio-gpu-gfxstream-renderer*.h` 与许可证），同时保留 `winsys/build/android-arm64/libgfxstream_backend.so`。构建读取 `gradle.properties` 的 `androidMinSdk`（26），保持 `3rdparty/gfxstream` 完全只读：

- 经 `winsys/src/bionic26.rs` 私有链接 API 26 的 `aligned_alloc` 适配；
- 经树外 [android_window_bridge.cpp](../../winsys/native/android/android_window_bridge.cpp) 与链接参数 `-Wl,--wrap=createSubWindow` / `destroySubWindow` / `moveSubWindow` / `_ZN9gfxstream4host2gl23shouldEnableCoreProfileEv` 注入真正的 `ANativeWindow` 生命周期实现，在 Android 原生 GLES 驱动上关闭上游漏判 `!isGles2Gles()` 的桌面 Core Profile（使 `GLEScontext::setupImageBlitState()` 编译 `#version 300 es` 而非桌面 `#version 330 core`，保证 3D fast-blit 正常输出像素），并导出 `rosetta_gfxstream_*` C ABI（窗口附着/无死锁解绑、2D ColorBuffer 管理与 `CompositorGl` / 直出合成呈现）；
- 链接后逐符号核对全部动态导入均存在于 NDK API 26 stub，并核对全部桥接导出符号。[项目配置](../../gradle.properties) · [宿主构建](../../winsys/native/android/renderer.cmake)
