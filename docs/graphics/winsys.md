# winsys 的 Linux 纯 Wayland 窗口接入

winsys 让 Linux Wayland 程序通过原版只读 `3rdparty/gfxstream` 渲染。桌面 OpenGL（EGL Core GL）使用带多段着色器修复的 `3rdparty/mobileglues`（`rosetta` 分支），原生 EGL/GLES 程序直接使用同一个 Wayland EGL 平台层与 gfxstream GLES 客户端。历史 X11/GLX、DRI3 与 XImage 读回路径已全部移除，产品统一走纯 Wayland 零拷贝路径；硬件 Vulkan 尚未接入，现行仅开放硬件 GLES 与桌面 OpenGL。

| 职责 | 实现 |
| --- | --- |
| Wayland EGL 平台与零拷贝呈现 | 单一 Rust 库 `guest/graphics/egl`（`libasl-egl.so`）实现 `EGL_KHR_platform_wayland` / `EGL_EXT_platform_wayland`，将 `wl_display` 映射到原版 gfxstream 的 `libEGL_emulation.so` / `libGLESv2_emulation.so`，同时直接管理 `wl_egl_window`（`WL_EGL_WINDOW_VERSION == 3`）、`VirtioGpuResource` 分配、最多三槽位轮转与尺寸变化，经标准 `zwp_linux_dmabuf_v1`（`create_params` / `add` / `create_immed`）导出 PRIME dma-buf 并经 `DMA_BUF_IOCTL_IMPORT_SYNC_FILE` 挂接渲染 fence，动态加载应用的 `libwayland-client.so.0` 并建立独立 `wl_event_queue`，零整屏读回、零 CPU 像素拷贝。[EGL 平台层](../../guest/graphics/egl/src/display.rs) · [平台路由](../../guest/graphics/egl/src/platform.rs) · [Rust 资源管理](../../guest/graphics/egl/src/native.rs) · [Wayland 零拷贝呈现](../../guest/graphics/egl/src/wayland.rs) · [CXX 接口](../../guest/graphics/egl/src/bridge.rs) · [构造适配](../../guest/graphics/egl/include/window.hpp) |
| GL 语义与传输 | MobileGlues 来自子模块 `3rdparty/mobileglues`（组织 fork 的 `rosetta` 分支，上游基线 `e341beb8` / `2.0.1`），多段源码转译合并后按一个字符串提交给 GLES。`3rdparty/gfxstream` 保持原版只读（`ea1439df`），负责 GLES 编码、传输与 capset 选择。Vulkan 头文件复用 `@gfxstream//third_party/vulkan:gfxstream_vulkan_headers`。[客体图形构建](../../guest/graphics/BUILD.bazel) |
| 零客体 GLES 自交付合成器 | `guest/graphics/wlroots/`（Rust `staticlib` `asl-compositor-backend`）经 `bindgen` 直接对接纯 Bazel 编译的 `wlroots 0.19.3` 与 `wayland 1.26.0`，经 `prost-build` + 唯一预编译 `protoc` 生成 Protobuf 编解码，静态链接进仓外微补丁后的 `labwc 0.9.8`（禁用 XWayland、libsfdo、librsvg、DRM/KMS、libinput、libseat 与 Vulkan 渲染器，无 `LD_PRELOAD`、无 `dlsym(RTLD_NEXT)`，无客体 GLES 依赖），产出独立可执行文件 `/mnt/asl/graphics/bin/asl-compositor`（`PT_INTERP=/mnt/asl/sysroot/lib/ld-linux-aarch64.so.1`、`DT_RPATH=$ORIGIN/../lib/compositor:/mnt/asl/sysroot/lib`，运行时依赖闭包自含于 `/mnt/asl/graphics/lib/compositor/`），可在 Ubuntu、Debian、Arch、Fedora、Alpine musl 等任意 ARM64 镜像直接启动，无需容器预装 `labwc`。2D `wl_shm` 表面经宿主共享 `memfd` 仅上传脏矩形，3D 表面经标准 `wlr_linux_dmabuf_v1` 接收客户端 PRIME dma-buf，通过 `/dev/dri/renderD128`（`PRIME_FD_TO_HANDLE` + `VIRTGPU_RESOURCE_INFO` + `GEM_CLOSE`）解析 `cb_handle` 并在 `poll(POLLIN)` 等待客户端写 fence 后通过 Protobuf `PresentScene` 交宿主 `DisplayRole` 单 Pass 硬件合成；并在 `wlr_seat` 内直接桥接双向 `wl_data_device` 剪贴板、原生 `zwp_text_input_v3` 中/英/Emoji 输入法与指针锁定状态。 |
| 宿主显示与输入服务 | `:sys:display` 在独立 Worker（`display:<containerId>`）内运行原版 `magma-gpu` Kumquat 服务、控制面 `memfd` 合成池、`AChoreographer` VSYNC 与非阻塞 `input_event` 通道，并支持无闪切动态 `updateScale`、宿主 GPU 1.0×–4.0× 视口放大平移（`DisplayViewport` 裁剪投影与静态帧 VSYNC 重绘），以及 `LinuxInputCodec`、`DisplayInputBridge`（默认远控级触控板模式：dp 归一化防抖、亚像素累加、速度加速度曲线、单指轻点左键、长按/双指轻点右键、双击按住拖拽、双指滚动与捏合放大/平移、三指轻点开关软键盘、单手视口缩放、高分辨率虚拟滚轮、拖拽锁与触控可视化事件；另提供触屏直点与 10 点原生多点模式、实体鼠标悬停与 `requestPointerCapture` 相对锁定、实体键盘优先直传 `scanCode`、粘滞修饰键与软键盘 ASCII 组合键自动释放及失焦全释放）、`DisplayInputConnection` 与 `DisplayClipboardSync`。`ShmPool` 将 BGRA 2D 表面统一转为核心 GLES3 `RGBA8`（并为 `XRGB`/`XBGR` 填充不透明 Alpha），规避上游 `EmulationGl::isFormatSupported` 对 `B8G8R8A8_UNORM` 盲目返回 `true` 导致 `glTexImage2D(..., GL_BGRA8_EXT)` 在 Android GLES 3.2 失败的问题。容器声明 `dev.rosetta.display=true` 标签后自动挂载 `/mnt/asl/display/sock/{gpu,control,input}` 与 `/mnt/asl/graphics/`。 |
| 原生显示页与 Arcane 入口 | `android/app` 基于 Jetpack Compose 与共用 [RosettaTheme](../../android/app/src/main/java/com/github/rosetta/app/RosettaTheme.kt) 提供全屏实色零模糊的 [DisplayActivity](../../android/app/src/main/java/com/github/rosetta/app/DisplayActivity.kt) 与移动端远控操作体系（[DisplayScreen](../../android/app/src/main/java/com/github/rosetta/app/DisplayScreen.kt) 通过 `AndroidView` 直接创建并托管 `SurfaceView`，通过 [DisplayImeInput](../../android/app/src/main/java/com/github/rosetta/app/DisplayImeInput.kt) 基于 `PlatformTextInputModifierNode` 托管 `DisplayInputConnection`，无自定义原生 `View`）：[DisplayFloatingHandle](../../android/app/src/main/java/com/github/rosetta/app/DisplayFloatingHandle.kt)（2D 边缘磁吸与闲置自动贴边半隐藏悬浮球）、[DisplayControlHub](../../android/app/src/main/java/com/github/rosetta/app/DisplayControlHub.kt)（拇指可达底置远控中心：实时状态栏、三段操控模式切换与 4×2 图标快捷宫格）、[DisplayVirtualMousePod](../../android/app/src/main/java/com/github/rosetta/app/DisplayVirtualMousePod.kt)（可自由拖动的悬浮左/中/右键、拖拽锁与单指垂直滚轮滑条）、[DisplayExtraKeysBar](../../android/app/src/main/java/com/github/rosetta/app/DisplayExtraKeysBar.kt)（紧贴软键盘且支持展开 Fn/组合键行的扩展键栏）、[DisplayShortcutsSheet](../../android/app/src/main/java/com/github/rosetta/app/DisplayShortcutsSheet.kt)（无需弹起输入法的独立 PC 组合键/十字方向键/F1–F12 面板）、[DisplaySettingsSheet](../../android/app/src/main/java/com/github/rosetta/app/DisplaySettingsSheet.kt)（分组式 DPI/方向/缩放/灵敏度滑块/开关与手势速查）、[DisplayGestureFeedbackLayer](../../android/app/src/main/java/com/github/rosetta/app/DisplayGestureFeedbackLayer.kt)（长按右键蓄力环、点击波纹、拖拽锁定与缩放微指示条）及 [DisplayPreferences](../../android/app/src/main/java/com/github/rosetta/app/DisplayPreferences.kt) 持久化。通过 [DisplaySessionClient](../../android/app/src/main/java/com/github/rosetta/app/DisplaySessionClient.kt) 使用 `Context.BIND_IMPORTANT` 保大核调度、跨实例单调 `surfaceGeneration` 同步附着/解绑，配合完整 `configChanges` 防外设插拔重建 `SurfaceView`、二次返回防误触退出与 `MainActivity.suppressRestoreCapture` 消除返回 Arcane 闪烁；`3rdparty/arcane` 仅在本地环境（`isRosettaBridgeAvailable() && envId === '0'`）展示创建/编辑页 Display/Audio 标签开关、容器列表快捷入口及详情页实时状态卡片，经 `DashboardBridge`（`openDisplay` / `getDisplayState` / `listDisplays`）直连 `DisplayRole`。 |

## 原生 Wayland 桌面会话（跨发行版 ARM64 容器）

任何 ARM64 Linux 容器镜像（Ubuntu、Debian、Fedora、Arch、Alpine musl 等）均可直接启动原生 Wayland 桌面，无需在容器内安装 `labwc` 或在框架内硬编码镜像清单：

```dockerfile
FROM ubuntu:24.04
RUN apt-get update && apt-get install -y --no-install-recommends \
    dbus-x11 waybar swaybg fuzzel foot thunar mako-notifier \
    adwaita-icon-theme librsvg2-common fonts-noto-cjk fonts-noto-color-emoji \
    libasound2-plugins pulseaudio-utils glmark2-wayland glmark2-es2-wayland wl-clipboard
CMD ["/mnt/asl/graphics/bin/asl-desktop-session"]
```

使用 `--label dev.rosetta.display=true --label dev.rosetta.audio=true` 启动容器后，`/mnt/asl/graphics/bin/asl-desktop-session` 会自动：

1. 确认 Sentry 虚拟 DRM 渲染节点 `/dev/dri/renderD128` 与 `/mnt/asl/display/sock/control` 就绪，并在 `$XDG_RUNTIME_DIR/asl-mg` 准备可写 MobileGlues 配置（原版 gfxstream `DrmVirtGpuDevice` 直接经标准 `drmGetDevices2` 打开 `/dev/dri/renderD128`，由 Sentry 树外 `virtgpu` 桥接至宿主 Kumquat）；
2. 以 `XCURSOR_SIZE=32`、`LANG=C.UTF-8`、`XDG_CONFIG_DIRS=/mnt/asl/graphics/share/xdg:...` 在 `dbus-run-session`（若存在）内直接启动自交付合成器 `/mnt/asl/graphics/bin/asl-compositor`（默认加载 `/mnt/asl/graphics/share/labwc/` 的 ASL 实色暗主题与底部 `waybar` 配置，并为 `foot` / `fuzzel` 提供手机可读字号与配套主题，用户主目录存在自定义配置时自动优先）；
3. `asl-compositor` 自身通过 `PT_INTERP` 与 `DT_RPATH` 独立运行且零客体 GLES / 零 Kumquat 依赖，同时为桌面及 `dev.rosetta.display=true` 容器子进程暴露 `LD_LIBRARY_PATH=/mnt/asl/graphics/lib` 与 `GFXSTREAM_TESTDATA_PATH=/mnt/asl/graphics/lib/winsys`（私有的 `libc++.so.1` 等运行库隔离在 `lib/winsys/` 内），使桌面与 `docker exec` 独立拉起的 3D 应用均可开箱走硬件加速。

## 构建与安装

全部客体图形组件（`guest/graphics/{egl,wlroots}`、`@wayland`、`@wlroots`、`@labwc`、`@libxml2`、`@expat`）与宿主显示服务（`runtime/display`）均由仓库根 Bazel（`MODULE.bazel`）统一交叉编译，宿主无需手工安装 Clang、patchelf、`protobuf-c`、`wayland-scanner`、Meson 或 Docker：

```sh
bazel build //guest/graphics:assets_tree                         # 交叉编译并校验 Linux ARM64 客体图形包与 asl-compositor
bazel test //guest/graphics/... //runtime/display/...            # Clippy、16KB 对齐与 API 26 符号审计
```

Bazel 使用固定的 Debian ARM64 sysroot（`@winsys_guest_sysroot` 仅含 `glibc 2.37` + `libc++ 18`；`@compositor_sysroot` 提供 `cairo`/`pango`/`glib`/`pixman 0.46.4`/`xkbcommon` 等纯 C 运行库）与固定 Android NDK 工具链（`@ndk_tools`），原生编译 `3rdparty/gfxstream`、MobileGlues、`@wayland 1.26.0`（同源编宿主 `wayland-scanner` 与目标静态库）、`@wlroots 0.19.3`、`@labwc 0.9.8`、`@libxml2 2.13.8`（禁用 ICU）与 Rust crate；SONAME 别名（`libEGL.so*`、`libGL.so*`、`libGLESv2.so*`、`libOpenGL.so*`、`libGLESv3_CM.so`）由目录隐藏 `.metadata` 经 `decorfs` 物化为真实符号链接；打包脚本 `guest/graphics/pack_bundle.py` 自动对 `asl-compositor` 执行递归 `DT_NEEDED` 闭包采集并强制校核 AArch64 ELF64、`PT_INTERP=/mnt/asl/sysroot/lib/ld-linux-aarch64.so.1`、`DT_RPATH`（禁用 `DT_RUNPATH`）、GLIBC 版本上限（≤ `2.38`）以及 `asl-compositor` 不依赖 `libEGL`/`libGLESv2`/`libGL`/`libc++`/`libprotobuf-c`/`libwlroots`/`libwayland-*`/`libinput`/`libudev`/`libicu`/`libxml2`。客体图形包随 `//bazel/bundle:android` 拍平写入 APK 的 `assets/mnt/graphics/` 与 `assets/mnt/display/`，任何 APK 构建都会自动携带完整客体图形包。

### Android 宿主渲染库

```sh
bazel build --config=android_debug //runtime/display:libgfxstream_backend.so //runtime/display:librosetta_display.so
```

宿主构建通过 `//bazel/platforms:android_arm64_api26` 面向 API 26 编译，保持 `3rdparty/gfxstream` 完全只读：

- 链接时传入 `-Wl,-z,max-page-size=16384`，确保 `libgfxstream_backend.so` 与 `librosetta_display.so` 全部 `PT_LOAD` 段满足 16 KB 页对齐（`p_align >= 0x4000`）；
- 经 Bazel 仓外补丁 [gfxstream_android_native_window.patch](../../bazel/overlays/gfxstream_android_native_window.patch) 在只读拷贝后的外部仓库中为 `@platforms//os:android` 启用并补齐 `host/native_window/native_sub_window_android.cpp`（零 `-Wl,--wrap` 符号劫持）；宿主启动时通过上游原生环境变量 `ANDROID_EGL_ON_EGL=1` 关闭 `shouldEnableCoreProfile()`（使 `GLEScontext::setupImageBlitState()` 编译 `#version 300 es` 而非桌面 `#version 330 core`，保证 3D fast-blit 正常输出像素）；树外 [android_window_bridge.cpp](../../runtime/display/bridge/android_window_bridge.cpp) 仅导出 `rosetta_gfxstream_*` C ABI（窗口附着/无死锁解绑、2D ColorBuffer 管理与 `CompositorGl` / 直出合成呈现）；
- `bazel test //runtime/display/...` 对 `libgfxstream_backend.so` 与 `librosetta_display.so` 逐符号核对全部动态导入均落在 NDK API 26 stub 或声明库范围内，并核对 16 KB `PT_LOAD` 对齐。[项目配置](../../android/gradle.properties) · [宿主构建](../../runtime/display/BUILD.bazel)
