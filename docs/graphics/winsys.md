# winsys 的 Linux 窗口接入

winsys 让 Linux X11 程序通过原版 gfxstream 渲染。GLX 和 EGL 桌面 OpenGL 程序使用带多段着色器修复的 MobileGlues，原生 EGL/GLES 程序直接使用同一个 X11 平台层和 gfxstream GLES 客户端。ARM64 Linux 上已运行 Xfce 和 GTK 4 的 GL 窗口。荣耀 Mali-G76 真机上已验证桌面 GL、原生 GLES 和 Android 屏幕像素。两套环境都只开放 GLES，采用 virtio pipe 与 XImage/Present，每帧包含像素读回。[图形研究与真机对照](../todo/Android_gVisor_VK_GL_Research_2026-11-21.md#现代桌面-gl-的接入边界)

winsys 当前把**单个窗口**交给 X server。产品设计由容器显示系统在宿主 GPU 上合成**完整桌面**，Android 渲染服务再把整桌面颜色缓冲送到独立 Activity 的 Surface。这样，正常上屏所需的整屏读回和再上传可以各为零。这个输出端仍待接入，当前真机结果覆盖 XImage 路径。[产品呈现设计与发布条件](../todo/Android_gVisor_VK_GL_Research_2026-11-21.md#完整桌面的宿主呈现)

| 职责 | 实现 |
| --- | --- |
| GLX visual、配置、上下文及 drawable | Rust 将 GLX 操作映射到 MobileGlues 的 EGL 入口。XID 从 Xlib 持有的同一 XCB 连接分配。上报错误时持有 Xlib 的内部显示锁，Xlib 在调用应用错误处理器前释放该锁。启用线程的应用可以在上下文请求被拒后继续协商。[GLX 实现](../../winsys/src/glx.rs) · [Xlib 错误上报](../../winsys/src/glx/display.rs) |
| EGL 的 X11 平台 | Rust 把 X11 screen 映射到原版 gfxstream 接受的默认 EGL display，把 XID 转成匹配版本的 guest native window。当前线程保留读写 surface 的窗口引用，直到解除绑定或退出。[EGL 平台层](../../winsys/platform/src/display.rs) |
| 原生窗口、GPU 资源与同步 | Rust 负责分配、缓冲区队列、尺寸变化、fence 与 FD 生命周期。CXX 根据 Rust 声明及固定版本的 C++ 头文件生成调用胶合，直接链接原版 `libOpenglSystemCommon.so`。头文件提供 native window 和 hardware buffer 的两个构造适配。[Rust 资源管理](../../winsys/gfxstream/src/native.rs) · [CXX 接口](../../winsys/gfxstream/src/bridge.rs) · [构造适配](../../winsys/gfxstream/include/window.hpp) |
| GL 语义与传输 | MobileGlues 来自子模块 `3rdparty/mobileglues`（组织 fork 的 `rosetta` 分支，上游基线 `97558a69`），多段源码转译合并后按一个字符串提交给 GLES。gfxstream 是原版子模块 `3rdparty/gfxstream`（`5c921810`），负责 GLES 编码、传输和 capset 选择；构建直接复制它的原版 guest 共享库。Vulkan 头文件由 `winsys/vcpkg.json` 经 vcpkg（`vulkan-headers`）提供。[前端构建](../../winsys/native/sources.cmake) · [gfxstream 构建](../../winsys/native/gfxstream.cmake) |

## 构建与安装

三个 Rust crate 都属于仓库根 Cargo workspace，共用根目录的 `Cargo.lock` 和构建 profile。fork 与完整源码树依赖位于 `3rdparty/` 子模块（`git submodule update --init --recursive` 会一并取得 MobileGlues 自带的 glslang、SPIRV-Cross、xxhash 与 flat_hash_map）；未 fork 的 Vulkan 头文件由 `winsys/vcpkg.json` 经根任务 `./gradlew :prepareVcpkg` 引导的 vcpkg 提供。gfxstream 子模块直接作为 Bazel 工作区，便捷链接写到构建目录，不改动子模块。winsys 的 CMake 入口单独构建 Linux 客体库、测试程序和分发包。使用 Linux/glibc、仓库固定的 Rust、CMake 3.22.1 或更高版本、Bazel、libclang、X11/XCB 开发头文件，以及 Clang 18 或更新版本配套的 LLD 与 libc++。构建窗口测试还需要发行版的 OpenGL、GLX、EGL、GLES 开发包和 Xvfb/xauth。

工具链版本跟随 MobileGlues 上游：它按 C++20 编写，用 NDK r27（Clang 18、libc++ 18、LLD、ThinLTO）构建发布。更旧的工具链与上游的头文件依赖不一致：libc++ 18 的 `<vector>` 经格式化库的实现带入 `<array>`，libc++ 14 不会，`gl/texture.cpp` 因此在 Clang 14 上编译失败。CMake 在配置时拒绝 Clang 18 以下的编译器，并统一给 C++ 加 `-stdlib=libc++`、给链接加 `-fuse-ld=lld`；gfxstream 的窗口模块暴露 libc++ 类型，Rust 侧的 C++ 绑定沿用同一编译器。Ubuntu 24.04 的 `clang`、`lld`、`libc++-dev` 即为 18；Clang 18、19、20 均验证过 MobileGlues 的构建。CI 的窗口库作业固定 Clang 18，Bazel 为 8.4.2。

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

Release 的 gfxstream guest 使用 Bazel `opt`，Rust 使用 Cargo `release`。TGZ 在构建目录的 `dist/` 中，包含 Linux 客户端库、窗口模块、配置模板及许可证。渲染服务由调用方提供。[根 Cargo workspace](../../Cargo.toml)

### Android 宿主渲染库

构建需要项目指定的 NDK、SDK CMake、Bazel 和 Rust `aarch64-linux-android` 目标。在仓库根目录运行以下命令。

```sh
./gradlew :winsys:androidRenderer
```

输出为 `winsys/build/android-arm64/libgfxstream_backend.so`，供调用方的 Android 渲染服务链接。构建直接读取根配置的 `androidMinSdk`，当前为 26。Linux 客体库使用 glibc，单独打包。Android 端给上游 Bazel NDK 工具链指定同一 API 级别的头文件和链接库，产出 ELF 后按该级别逐个核对动态导入符号及其版本，包含弱符号。[项目配置](../../gradle.properties) · [宿主构建](../../winsys/native/android/renderer.cmake)

gfxstream 有两处调用 C11 的 `aligned_alloc`，Android 系统从 API 28 起才导出它。以 API 26 或 27 为构建下限时，winsys 用 Rust 调用系统已有的 `posix_memalign`，将这个实现私有链接进宿主库，分配的内存仍由系统 `free` 释放。这样可以向不同 Android 版本交付同一个 API 26 产物。gfxstream 客体和宿主都直接从同一份上游源码构建。[Rust 实现](../../winsys/src/bionic26.rs) · [Bionic 接口声明](https://android.googlesource.com/platform/bionic/+/main/libc/include/stdlib.h)

## 运行一个 GLES-only 的 X11 会话

先准备可写的 MobileGlues 配置目录。模板使用上游配置关闭 ANGLE 和错误忽略。以下命令在有 X server 的 Linux 客体执行，`/opt/winsys` 为上面的安装前缀。

```sh
winsys_lib=/opt/winsys/lib
export MG_DIR_PATH="${XDG_STATE_HOME:-$HOME/.local/state}/winsys"
install -d "$MG_DIR_PATH"
install -m 644 /opt/winsys/share/winsys/config.json "$MG_DIR_PATH/config.json"
export GFXSTREAM_TESTDATA_PATH="$winsys_lib/winsys"
export VIRTGPU_KUMQUAT=1
export GFXSTREAM_TRANSPORT=virtio-gpu-pipe
export WINSYS_X11_PRESENT=ximage

LD_LIBRARY_PATH="$winsys_lib:$winsys_lib/winsys" glmark2 --validate -b build:use-vbo=true
LD_LIBRARY_PATH="$winsys_lib/winsys" glmark2-es2 --validate -b build:use-vbo=true
```

第一条应用命令使用桌面 GL，第二条使用原生 GLES。发行版客户端加载 `libGL.so.1`、`libGLX.so.0`、`libOpenGL.so.0`、`libEGL.so.1` 或 `libGLESv2.so.2`。桌面目录的 `libGL.so` 和 `libEGL.so` 供链接器使用。MobileGlues 的启动探测会自行打开未带版本号的 EGL，前端的私有 ELF 搜索路径为它选择 `lib/winsys`。winsys 在 glibc 下以局部优先的符号作用域装载 guest EGL/GLES，使 gfxstream 内部调用的 `eglCreatePbufferSurface` 和 `glGetStringi` 进入它自己的实现。[原版 MobileGlues 探测](https://github.com/MobileGL-Dev/MobileGlues/blob/97558a69157b033b890958b1e49258c5b51a80c6/MobileGlues-cpp/config/gpu_utils.cpp#L65-L131) · [原版 gfxstream 装载规则](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/guest/egl/eglDisplay.cpp#L275-L303)

## 呈现方式

| `WINSYS_X11_PRESENT` | 每帧的路径 | 适用条件 |
| --- | --- | --- |
| `dri3`，默认 | 将可共享的 BGRA 缓冲区作为 DMA-BUF 导入 X pixmap，通过 Present 提交。收到 X server 的 IdleNotify 后才复用该缓冲区 | X server 支持 DRI3/Present，原版资源导出返回真正的 DMA-BUF，且渲染器和显示端都支持该格式。任何一项缺失都会报告窗口创建失败 |
| `ximage`，显式选择 | 等待 gfxstream 的完成同步，按窗口尺寸将 RGBA8 资源传回客体。Rust 重排为 X visual 的 BGRA 字节，用 X11 `PutImage` 写入普通 pixmap，再用 Present 提交 | Xvfb 将 X11 屏幕维护为可读取的内存图像，普通发行版程序可原样打开窗口，测试可独立读取其可见像素。[资源读回](../../winsys/gfxstream/src/native.rs) · [探针的逐段成本](../results/winsys.md#窗口实际呈现) |

两个模式都按窗口的 ConfigureNotify 处理 resize，以不超过三个缓冲区维持生产者和 X server 的交接。EGL 交换时取得新尺寸的后缓冲。如果交回的绘制缓冲仍是旧尺寸，winsys 等待其完成，跳过该帧并通过 X11 请求全窗口 Expose。按事件绘制的工具包此时可在正确尺寸的缓冲上重画整窗。[呈现实现](../../winsys/gfxstream/src/present.rs)

上游资源句柄类型 `2` 表示 DMA-BUF。固定版 gfxstream 的颜色缓冲导出依赖 Vulkan backing。下表是荣耀 YAL-AL10 上从两个入口取得的实际结果。[上游颜色资源导出](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/color_buffer.cpp#L554-L559)

| 分配与导出入口 | FD、同步及像素 |
| --- | --- |
| Android 普通应用分配 64×64 RGBA8 `AHardwareBuffer` | 导入 EGLImage 并绑定到完整的 framebuffer 后，Mali 绘制并读回了预期的绿色像素。`AHardwareBuffer_sendHandleToUnixSocket` 送出两个 FD。其一为 `/dmabuf`，`DMA_BUF_IOCTL_SYNC` 的 START 和 END 均成功。另一个是 `/dev/ashmem`，START 返回 `ENOTTY`。[Android 硬件缓冲区](https://developer.android.com/ndk/reference/group/a-hardware-buffer) · [内核 DMA-BUF 同步接口](https://docs.kernel.org/driver-api/dma-buf.html) |
| Linux 客体向 GLES-only Kumquat 导出 64×64 BGRA8 颜色资源，标志为 render target、linear、shared | 导出成功，返回类型 `0` 和 `/memfd:rutabaga_server`。在该进程中 DMA-BUF 同步 START 返回 `EACCES`。这个普通 memfd 不满足 DRI3 的 DMA-BUF 导入条件。测试用的 Xvfb 也缺少 DRI3 扩展，显式选择 `dri3` 时窗口创建按预期失败。 |

DMA-BUF 导出和 X server 的导入能力决定这里的 DRI3 窗口路径能否使用。产品若由宿主显示端通过资源 ID 直接消费最终桌面缓冲，该缓冲可一直由宿主持有，省去向客体导出显示用 FD 的步骤。[宿主呈现的资源与同步契约](../todo/Android_gVisor_VK_GL_Research_2026-11-21.md#完整桌面的宿主呈现)

## 功能验收与边界

窗口测试保留为普通 C 客户端。它们用发行版的 Khronos/X11 头文件和开发库编译，运行时通过公开的 Linux ABI 加载 winsys，并从 X server 独立读取窗口像素。

| 环境或程序 | 验收内容 |
| --- | --- |
| ARM64 Ubuntu 22.04、Xvfb、Xfce 4.16、Mesa llvmpipe 宿主 | 原版 Kumquat 仅开放 `gfxstream-gles`，普通 X11 客户端使用上面的 pipe 和 `ximage` 配置。GLX、EGL 桌面 Core、EGL 原生 GLES 三个测试各连续运行 12 次，覆盖可见像素、双窗口交替提交、resize、对象销毁、线程退出和重建 |
| 发行版 glmark2、glmark2-es2 2021.02 | 两个程序的 VBO build 场景均通过原程序图像校验。桌面程序通过 MobileGlues 取得 OpenGL 4.0，GLES 程序报告 gfxstream ES 3.1 |
| GTK 4.6.9 GLArea | Xfce 中以 `GSK_RENDERER=gl` 运行发行版 GLArea，调整到 560×520 后从 X server 核对了可见图形。独立回归分别传入 3 段顶点源码和 10 段片元源码，覆盖空段、显式长度和以 NUL 结尾的源码，16×16 像素全部符合预期。[MobileGlues 修复](https://github.com/Android-Subsystem-for-Linux/MobileGlues/commit/ccf107e) · [着色器回归](../../winsys/tests/shader-segments.c) |

复验时先启动匹配的原版渲染服务。Linux 验证使用 `kumquat_virtio --capset-names=gfxstream-gles --gpu-socket-path=/tmp/kumquat-gpu-0`，宿主选用系统 EGL。保留上文的客体连接参数后执行下列命令。

```sh
ctest --test-dir winsys/build/guest --repeat until-fail:12 --output-on-failure
```

在提供 DRI3/Present 及可导出 DMA-BUF 的 Linux 显示环境，将同一构建目录配置为 `-DWINSYS_TEST_PRESENT=dri3` 后重新执行 CTest，即可在当前 `DISPLAY` 上运行相同的像素与生命周期用例。

### Android 版本与真机窗口

| 环境 | 同一份 API 26 宿主库的结果 |
| --- | --- |
| Android 8.0 / API 26 官方 ARM64 模拟器 | 系统链接器立即加载渲染库并解析公开入口，对齐内存的分配、释放和错误用例通过，Kumquat 能执行。虚拟 EGL 将上下文绑定到 pbuffer 时返回 `EGL_BAD_MATCH`，服务未进入监听。模拟器的宿主 GPU 和 SwiftShader 两种配置均复现。 |
| Android 10 / API 29，荣耀 YAL-AL10，Mali-G76，系统 GLES 3.2 | 普通应用成功加载渲染库并启动 GLES 服务。ARM64 Linux 客体通过 GLX、桌面 EGL、原生 GLES、3 段顶点与 10 段片元源码用例，以及发行版 glmark2 和 glmark2-es2 的 VBO 图像校验。桌面 API 报告 OpenGL 4.0（MobileGlues 2.0.0），原生 GLES 报告 3.1，渲染器标出 Mali-G76。 |

真机的临时 ARM64 Linux 用户空间通过 PRoot 运行发行版 Xfce 4.16。X11 确认窗口管理器为 Xfwm4，面板和桌面均已映射。发行版 glmark2 的 VBO 场景通过自身校验，3D 窗口在桌面移动前后由 Android SurfaceView 显示。两张 800×600 的实际桌面帧由 PixelCopy 分别核对 480,000 个像素，均零差异。此验收覆盖 winsys 窗口和真实手机 GPU，Rosetta 容器启动与 Android 显示服务由调用方集成。[原生对照、实屏帧时间与离屏性能](../results/winsys.md)

窗口左上角的菜单图标由 Xfwm4 的 Default 主题绘制。Ubuntu 22.04 的精简用户空间缺少 `librsvg2-common` 时，Xfwm4 4.16.1 选取 48×48 的 `xfwm4-default.png`，窄按钮中只显示原图的左上部分。同一真机上关闭窗口合成、用普通 Xlib 创建窗口也得到相同图案。补齐发行版的 SVG 加载器并生成 GdkPixbuf 加载器缓存后，默认图标按按钮尺寸完整显示。普通窗口显式提供的 16×16 应用图标在两组中均保留四条边。[Xfwm4 4.16.1 源码](https://archive.xfce.org/src/xfce/xfwm4/4.16/xfwm4-4.16.1.tar.bz2)

在同一手机和 Xfce 会话中，Ubuntu 24.04 的原版 GTK 4.14.2 GLArea 通过两种配置。使用 `GSK_RENDERER=gl` 时沿用 winsys 的默认配置。使用 `GSK_RENDERER=ngl` 时，在该会话复制的 MobileGlues 配置中将 `customGLVersion` 设置为 `33`。两种配置都在 560×520 与 520×480 的窗口中绘出了一个完整的金色渐变三角形，四个背景取样点均符合着色器的清除值。每次调整后，Android PixelCopy 与整张 X11 桌面的 480,000 个像素逐个相同。

NGL 在桌面 GLSL 4.00 路径为采样器数组生成变量索引。这组 gfxstream ES 3.1 和 Mali 驱动拒绝该着色器并报 `S0015`。GLSL 3.30 路径使用 GTK 自带的常量索引分支。GTK 4.14 的 GLArea 在支持同步对象时将 GPU fence 随纹理交给合成器。GTK 4.6.9 的纹理交接缺少这一步，在同机 Cairo 对照中，生产上下文调用 `glFinish` 后才得到完整的渐变图形。该旧版本的真机组合有此限制。[GTK 的采样器选择](https://gitlab.gnome.org/GNOME/gtk/-/blob/4.14.2/gsk/gpu/shaders/common-gl.glsl#L94) · [GTK 4.14 的纹理交接](https://gitlab.gnome.org/GNOME/gtk/-/blob/4.14.2/gtk/gtkglarea.c#L779) · [GDK 纹理同步接口](https://docs.gtk.org/gdk4/method.GLTextureBuilder.set_sync.html)
