# mgl 的 Linux 窗口接入

mgl 让 Linux X11 程序通过原版 gfxstream 渲染。GLX 和 EGL 桌面 OpenGL 程序使用原版 MobileGlues。原生 EGL/GLES 程序可以直接使用同一个 X11 平台层和 gfxstream GLES 客户端。已在 ARM64 Linux 上用仅开放 GLES 的 Kumquat 服务运行 Xfce、GLX/EGL 客户端及发行版 glmark2。该配置使用 XImage 呈现，每次换帧都包含像素读回。[图形研究与真机对照](../todo/Android_gVisor_VK_GL_Research_2026-11-21.md#现代桌面-gl-的接入边界)

| 职责 | 实现 |
| --- | --- |
| GLX visual、配置、上下文及 drawable | Rust 将 GLX 操作映射到 MobileGlues 的 EGL 入口。XID 从 Xlib 持有的同一 XCB 连接分配，协议错误由 Xlib 的应用错误处理器接收。[GLX 实现](../../mgl/src/glx.rs) |
| EGL 的 X11 平台 | Rust 把 X11 screen 映射到原版 gfxstream 接受的默认 EGL display，把 XID 转成匹配版本的 guest native window。当前线程保留读写 surface 的窗口引用，直到解除绑定或退出。[EGL 平台层](../../mgl/platform/src/display.rs) |
| 原生窗口、GPU 资源与同步 | Rust 负责分配、缓冲区队列、尺寸变化、fence 与 FD 生命周期。CXX 根据 Rust 声明及固定版本的 C++ 头文件生成调用胶合，直接链接原版 `libOpenglSystemCommon.so`。头文件提供 native window 和 hardware buffer 的两个构造适配。[Rust 资源管理](../../mgl/gfxstream/src/native.rs) · [CXX 接口](../../mgl/gfxstream/src/bridge.rs) · [构造适配](../../mgl/gfxstream/include/window.hpp) |
| GL 语义与传输 | MobileGlues `97558a69` 负责桌面 GL 和着色器。gfxstream `5c921810` 负责 GLES 编码、传输和 capset 选择。构建校验源码归档的 SHA-256，直接构建并复制原版 guest 共享库。[前端构建](../../mgl/native/sources.cmake) · [gfxstream 构建](../../mgl/native/gfxstream.cmake) |

## 构建与安装

三个 Rust crate 都属于仓库根 Cargo workspace，共用根目录的 `Cargo.lock` 和构建 profile。mgl 的 CMake 入口单独构建 Linux 客体库、测试程序和分发包。使用 Linux/glibc、仓库固定的 Rust、CMake 3.22.1 或更高版本、Bazel、libclang、Clang/LLD/libc++ 及 X11/XCB 开发头文件。构建窗口测试还需要发行版的 OpenGL、GLX、EGL、GLES 开发包和 Xvfb/xauth。Linux ARM64 构建使用过 Bazel 8.4.2 和 Clang 15。

```sh
cmake -S mgl -B mgl/build/guest -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_LIBDIR=lib \
    -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ -DCMAKE_CXX_FLAGS=-stdlib=libc++ -DCMAKE_SHARED_LINKER_FLAGS=-fuse-ld=lld
cmake --build mgl/build/guest --parallel
cmake --install mgl/build/guest --prefix /opt/mgl
cmake --build mgl/build/guest --target package
```

Release 的 gfxstream guest 使用 Bazel `opt`，Rust 使用 Cargo `release`。TGZ 在构建目录的 `dist/` 中，包含 Linux 客户端库、窗口模块、配置模板及许可证。渲染服务由调用方提供。[根 Cargo workspace](../../Cargo.toml)

## 运行一个 GLES-only 的 X11 会话

先准备可写的 MobileGlues 配置目录。模板使用上游配置关闭 ANGLE 和错误忽略。以下命令在有 X server 的 Linux 客体执行，`/opt/mgl` 为上面的安装前缀。

```sh
mgl_lib=/opt/mgl/lib
export MG_DIR_PATH="${XDG_STATE_HOME:-$HOME/.local/state}/mgl"
install -d "$MG_DIR_PATH"
install -m 644 /opt/mgl/share/mgl/config.json "$MG_DIR_PATH/config.json"
export GFXSTREAM_TESTDATA_PATH="$mgl_lib/mgl"
export VIRTGPU_KUMQUAT=1
export GFXSTREAM_TRANSPORT=virtio-gpu-pipe
export MGL_X11_PRESENT=ximage

LD_LIBRARY_PATH="$mgl_lib:$mgl_lib/mgl" glmark2 --validate -b build:use-vbo=true
LD_LIBRARY_PATH="$mgl_lib/mgl" glmark2-es2 --validate -b build:use-vbo=true
```

第一条应用命令使用桌面 GL，第二条使用原生 GLES。发行版客户端加载 `libGL.so.1`、`libGLX.so.0`、`libOpenGL.so.0`、`libEGL.so.1` 或 `libGLESv2.so.2`。桌面目录的 `libGL.so` 和 `libEGL.so` 供链接器使用。MobileGlues 的启动探测会自行打开未带版本号的 EGL，前端的私有 ELF 搜索路径为它选择 `lib/mgl`。mgl 在 glibc 下以局部优先的符号作用域装载 guest EGL/GLES，使 gfxstream 内部调用的 `eglCreatePbufferSurface` 和 `glGetStringi` 进入它自己的实现。[原版 MobileGlues 探测](https://github.com/MobileGL-Dev/MobileGlues/blob/97558a69157b033b890958b1e49258c5b51a80c6/MobileGlues-cpp/config/gpu_utils.cpp#L65-L131) · [原版 gfxstream 装载规则](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/guest/egl/eglDisplay.cpp#L275-L303)

## 呈现方式

| `MGL_X11_PRESENT` | 每帧的路径 | 适用条件 |
| --- | --- | --- |
| `dri3`，默认 | 将可共享的 BGRA 缓冲区作为 DMA-BUF 导入 X pixmap，通过 Present 提交。收到 X server 的 IdleNotify 后才复用该缓冲区 | X server 支持 DRI3/Present，原版资源导出返回真正的 DMA-BUF，且渲染器和显示端都支持该格式。任何一项缺失都会报告窗口创建失败 |
| `ximage`，显式选择 | 等待 gfxstream 的完成 fence，将 RGBA8 资源传回客体，转换为 X visual 的通道顺序并上传到普通 X pixmap，再通过相同的 Present 队列提交 | 适合 Xvfb 和使用普通共享内存的 GLES-only Kumquat 服务。此模式有整帧读回和 X11 上传成本 |

两个模式都按窗口的 ConfigureNotify 处理 resize，以不超过三个缓冲区维持生产者和 X server 的交接。GLES-only Kumquat 实测为 64×64 颜色资源返回类型 `0` 和普通 `memfd:rutabaga_server`，上游接口中 DMA-BUF 的类型值为 `2`。这个 FD 不满足 DRI3 的导入条件。固定版宿主独立导出颜色缓冲的路径依赖 Vulkan backing。[呈现实现](../../mgl/gfxstream/src/present.rs) · [上游颜色资源导出](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/color_buffer.cpp#L554-L559)

## 功能验收与边界

窗口测试保留为普通 C 客户端。它们用发行版的 Khronos/X11 头文件和开发库编译，运行时通过公开的 Linux ABI 加载 mgl，并从 X server 独立读取窗口像素。

| 环境或程序 | 验收内容 |
| --- | --- |
| ARM64 Ubuntu 22.04、Xvfb、Xfce 4.16、Mesa llvmpipe 宿主 | 原版 Kumquat 仅开放 `gfxstream-gles`，普通 X11 客户端使用上面的 pipe 和 `ximage` 配置。GLX、EGL 桌面 Core、EGL 原生 GLES 三个测试各连续运行 12 次，覆盖可见像素、双窗口交替提交、resize、对象销毁、线程退出和重建 |
| 发行版 glmark2、glmark2-es2 2021.02 | 两个程序的 VBO build 场景均通过原程序图像校验。桌面程序报告 MobileGlues 4.0，GLES 程序报告 gfxstream ES 3.1 |
| GTK 4.6.9 GLArea | `GSK_RENDERER=cairo` 负责 GTK 界面合成，GLArea 仍通过 MobileGlues/gfxstream 绘制，已核对 560×520 窗口中的可见图形。GTK 的 GSK GL 渲染器会提交多段 shader 源码。固定版 MobileGlues 把内容合并成一段后仍将原段数传给 GLES。此运行组合排除在支持范围外。[上游 glShaderSource](https://github.com/MobileGL-Dev/MobileGlues/blob/97558a69157b033b890958b1e49258c5b51a80c6/MobileGlues-cpp/gl/shader.cpp#L55-L104) |

复验时先启动匹配的原版渲染服务。Linux 验证使用 `kumquat_virtio --capset-names=gfxstream-gles --gpu-socket-path=/tmp/kumquat-gpu-0`，宿主选用系统 EGL。保留上文的客体连接参数后执行下列命令。

```sh
ctest --test-dir mgl/build/guest --repeat until-fail:12 --output-on-failure
```

在提供 DRI3/Present 及可导出 DMA-BUF 的 Linux 显示环境，将同一构建目录配置为 `-DMGL_TEST_PRESENT=dri3` 后重新执行 CTest，即可在当前 `DISPLAY` 上运行相同的像素与生命周期用例。上表的实测覆盖 XImage/Present 功能。物理 GPU 的 DRI3 呈现、Android 屏幕和真机帧时间属于单独的验收范围。
