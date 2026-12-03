# winsys 的 Linux 纯 Wayland 窗口接入

winsys 让 Linux Wayland 程序通过原版只读 `3rdparty/gfxstream` 渲染。桌面 OpenGL（EGL Core GL）使用带多段着色器修复的 `3rdparty/mobileglues`（`rosetta` 分支），原生 EGL/GLES 程序直接使用同一个 Wayland EGL 平台层与 gfxstream GLES 客户端。历史 X11/GLX、DRI3 与 XImage 读回路径已全部移除，产品统一走纯 Wayland 零拷贝路径。

| 职责 | 实现 |
| --- | --- |
| EGL 的 Wayland 平台 | Rust 实现 `EGL_KHR_platform_wayland` / `EGL_EXT_platform_wayland`，把 `wl_display` 映射到原版 gfxstream 的默认 EGL display，把标准 `wl_egl_window`（`WL_EGL_WINDOW_VERSION == 3`）交给私有窗口模块。[EGL 平台层](../../winsys/platform/src/display.rs) · [Surface 路由](../../winsys/platform/src/platform/surfaces.rs) |
| 原生窗口、GPU 资源与零拷贝提交 | Rust 负责 `VirtioGpuResource` 分配、最多三槽位轮转与尺寸变化，动态加载应用的 `libwayland-client.so.0` 并建立独立 `wl_event_queue`，经 [rosetta-gfxstream-unstable-v1.xml](../../winsys/protocol/rosetta-gfxstream-unstable-v1.xml) 将宿主 `color_buffer_id` 包装为标准 `wl_buffer`，并把 `presentFenceFd` 随 `set_acquire_fence` 提交给合成器，零整屏读回、零 CPU 像素拷贝。[Rust 资源管理](../../winsys/gfxstream/src/native.rs) · [Wayland 零拷贝呈现](../../winsys/gfxstream/src/wayland.rs) · [CXX 接口](../../winsys/gfxstream/src/bridge.rs) · [构造适配](../../winsys/gfxstream/include/window.hpp) |
| GL 语义与传输 | MobileGlues 来自子模块 `3rdparty/mobileglues`（组织 fork 的 `rosetta` 分支，上游基线 `97558a69`），多段源码转译合并后按一个字符串提交给 GLES。`3rdparty/gfxstream` 保持原版只读（`5c921810`），负责 GLES 编码、传输与 capset 选择。Vulkan 头文件由 `winsys/vcpkg.json` 经 vcpkg（`vulkan-headers`）提供。[前端构建](../../winsys/native/sources.cmake) · [gfxstream 构建](../../winsys/native/gfxstream.cmake) |

## 构建与安装

三个 Rust crate（`winsys`、`winsys-platform`、`winsys-window`）均属于仓库根 Cargo workspace，共用根目录 `Cargo.lock` 与构建 profile。`winsys` 的 CMake 入口在 Linux 环境构建客体库、无头着色器测试与分发包，需要固定 Rust、CMake 3.22.1+、Bazel、libclang 与 Clang 18+（配套 LLD 与 `libc++`），不再依赖任何 X11/XCB 开发头文件或 Xvfb。

```sh
./gradlew :prepareVcpkg
vcpkg_root=$(sed -n 's/^root=//p' build/vcpkg/*.stamp)
cmake -S winsys -B winsys/build/guest -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_LIBDIR=lib \
    -DCMAKE_TOOLCHAIN_FILE="$vcpkg_root/scripts/buildsystems/vcpkg.cmake" \
    -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++
cmake --build winsys/build/guest --parallel
cmake --install winsys/build/guest --prefix /opt/winsys
cmake --build winsys/build/guest --target package
```

### Android 宿主渲染库

构建需要项目指定的 NDK、SDK CMake、Bazel 和 Rust `aarch64-linux-android` 目标：

```sh
./gradlew :winsys:androidRenderer
```

输出为 `winsys/build/android-arm64/out/`（通过 Gradle 配置 `androidRendererOutput` / `Usage("winsys-android-renderer")` 向 `:displaysys` 导出 `libgfxstream_backend.so`、`android_window_bridge.h`、`virtio-gpu-gfxstream-renderer*.h` 与许可证），同时保留 `winsys/build/android-arm64/libgfxstream_backend.so`。构建读取 `gradle.properties` 的 `androidMinSdk`（26），保持 `3rdparty/gfxstream` 完全只读：

- 经 `winsys/src/bionic26.rs` 私有链接 API 26 的 `aligned_alloc` 适配；
- 经树外 [android_window_bridge.cpp](../../winsys/native/android/android_window_bridge.cpp) 与链接参数 `-Wl,--wrap=createSubWindow` / `destroySubWindow` / `moveSubWindow` 注入真正的 `ANativeWindow` 生命周期实现，并导出 `rosetta_gfxstream_*` C ABI（窗口附着/无死锁解绑、2D ColorBuffer 管理与 `CompositorGl` / 直出合成呈现）；
- 链接后逐符号核对全部动态导入均存在于 NDK API 26 stub，并核对全部桥接导出符号。[项目配置](../../gradle.properties) · [宿主构建](../../winsys/native/android/renderer.cmake)
