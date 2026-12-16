# 上游子模块分支与补丁维护

[文档目录](../README.md) · [第三方依赖](third-party.md) · [asl 执行平台](../subsystems/kernel/asl-platform.md) · [容器引擎](../subsystems/engine/overview.md) · [术语表](../guide/glossary.md)

**`3rdparty/` 中带有组织补丁的子模块统一使用 `rosetta` 工作分支，补丁只保留无法在树外实现的最小接入点。** 通用工作流、提交规范与 `archive/*` 分支归档规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。

```mermaid
flowchart TB
    U["1. 选定上游固定基线（tag 或合并点）"] --> P["2. 按正交主题重放最小树内补丁"]
    P --> D["3. 审计补丁差异并验证 Linux / Android 双平台编译"]
    D --> T["4. 运行统一质量门与真机基线零回退验收"]
```

## 当前分支基线总览

| 子模块 | 上游基线 | 补丁概览 |
|---|---|---|
| `3rdparty/gvisor` | `release-20261207.0`（`go` 分支合并点 `477588b4b`，master `78acc7ac`） | 12 个提交（宿主兼容、cpuid、binfmt、overlay、bridge FDB、UDS/tmpfs/eventfd 跨边界零拷贝、sysfs 动态节点与 `NETLINK_KOBJECT_UEVENT` 组播广播等） |
| `3rdparty/moby` | `docker-v29.10.1`（`54cd494`；含 containerd 2.4.2） | 6 个提交（App UID/GID、Linux 容器 OS、嵌入式运行时与 BuildKit/checkpoint、合并 FS、netstack、进程/cgroup 与标签转发） |
| `3rdparty/buildkit` | `v0.35.1`（`412cc86`） | 2 个提交（无宿主 mount 分层访问与导出、Android 平台探测与资源采样适配） |
| `3rdparty/platforms` | `v1.0.0-rc.5`（`94edf53`） | 1 个提交（Android 默认容器 OS 为 `linux`） |
| `3rdparty/sys` | `mount/v0.3.5`（`8d586cf`） | 1 个提交（Android 禁用 `mount(2)`/`umount2(2)` 防 seccomp 终止） |
| `3rdparty/arcane` | `v3.2.1`（`e48ad82`） | 4 个提交（后端启动与品牌、前端离线构建及 WebView 兼容、原生 Bazel 构建、独占 KMS 显示状态栏适配） |
| `3rdparty/mobileglues` | MobileGlues `2.0.1`（`e341beb`） | 11 个提交（`$ORIGIN` 配置目录解析与惰性初始化、`RTLD_LOCAL` GLX/ARB 符号导出、标准 GLX 1.0–1.4 桩导出、隐藏 EGL `mg_egl_dispatch` 表、移除 perfetto 子模块、单串 `glShaderSource`、`GL_OES_EGL_image` 与传统 GLSL 降级、原生 Bzlmod 模块、EGL 1.5 桌面上下文属性、SPIRV-Cross 保留名还原、默认帧缓冲读写缓冲映射与 `glDepthRange`） |
| `3rdparty/gfxstream` | `google/gfxstream`（`d5932aa7`） | 16 个提交（`xcb` 依赖限定 Linux、无 stencil EGLConfig、GL+VK 共存与 AHB 生命周期修复、Android AHB→EGLImage 零拷贝互操作与 `COMPOSER_OVERLAY` 导出、未映射范围同步与 Vulkan 1.1 `vkQueueSubmit2` 降级、外部预打开 `libvulkan.so` 注入与 deferred AHB layout、`EGL_KHR_no_config_context` 透传、Mesa `glcpp` 与 Adreno GLES/Vulkan struct I/O 降级、32 MiB 共享环形纹理上传、EGL/GLES 校验与非 goldfish refcount pipe 修复、`virtio-gpu-pipe` 写合批与单线程异步缓冲更新、原生上下文创建失败如实上报、Android 线程安全环境变量与 FrameBuffer/Vulkan 加固、按客体共享组隔离宿主原生共享组、解除 `VirtioGpuFrontend` 管道传输锁争用与销毁刷出、非 blob `B8G8R8A8` 统一标准 NDK `R8G8B8A8` AHB 直扫） |
| `3rdparty/oboe-rs` | `katyo/oboe-rs`（`0.6.1` `7ea2b9b`） | 2 个提交（升级内嵌 Google Oboe 至 1.11.2 及线程安全回调所有权、新增原生 Bzlmod 模块并构建独立 16 KB 对齐 `liboboe.so`） |

---

## gVisor 补丁系列

文件系统全部在树外 [decorfs](../subsystems/storage/internals.md#原生-vfs-实现与热路径)，执行平台全部在树外 `runtime/core/sentry/pkg/sentry/platform/asl`（见 [asl 执行平台](../subsystems/kernel/asl-platform.md)），`pkg/sentry/fsimpl/gofer` 保持上游零定制。

| 提交 | 内容 | 为什么在树内 |
|---|---|---|
| `hostcompat: add Android/Linux host syscall compatibility` | 新包 `pkg/hostcompat`：statx、preadv2/pwritev2、membarrier、mmap_min_addr 的 Android 许可与回退；树内调用点只替换包前缀 | 树外 decorfs 与必要树内调用点共用，见 [hostcompat](../subsystems/kernel/hostcompat.md) |
| `cpuid: read host auxv and cpuinfo on Android` | Android 读取 auxv 与 cpuinfo，向 guest 暴露 HWCAP（`/proc/self/auxv` 要求可转储，见 [Worker 生命周期](../subsystems/workers/lifecycle.md#启动)） | 上游按 `GOOS != linux` 早退 |
| `mm: only advertise [vsyscall] in maps and smaps on amd64` | arm64 不输出 `[vsyscall]` | 与 Linux 行为对齐 |
| `loader: add a kernel-scoped binary format handler` | Kernel 级 binfmt 接缝；procfs 提供 `/proc/sys/fs/binfmt_misc` 并保持永久为空 | 具体 binfmt 实现在树外；子用户命名空间挂 proc 依赖底层目录可见性 |
| `tcpip: let stacks opt out of the saved dangling endpoint set` | `stack.Options.ExcludeFromSave`：排除不随内核保存的栈关闭的 TCP 端点 | 该集合为 `tcpip` 包全局状态，树外 [NAT 网关](../subsystems/kernel/network.md#资源与生命周期)无法自行排除 |
| `ipv6: handle received address unreachable and prohibited errors` | 将 ICMPv6 代码 3/1 交给传输层按主机不可达报告，对齐 ICMPv4 | 网关用两者转告 Android 的 `EHOSTUNREACH`/`EACCES` |
| `overlay: support OCI whiteouts and dentry caching` | `OCIWhiteouts`（`.wh.X`）与 `MaxCachedDentries`（4096 项 LRU） | App UID 不能建 0:0 字符设备；多层镜像查路径按层数放大 |
| `tcpip/bridge: use FDB for outbound unicast` | `BridgeEndpoint` 出站 `WritePackets` 按 FDB 单播转发，不再向所有容器端口泛洪已知目标帧 | 消除空闲容器被无关出站流量唤醒与多倍 `PacketBuffer` 复制 |
| `kernel: expose optional address space process naming notifications` | 可选 `ProcessNameObserver` 在 task 创建/恢复/exec/leader 改名/组退出时通知地址空间名 | 生命周期状态在树内，树外只负责交付宿主 `SetProcessName` |
| `unix: export host file descriptors and promote sealed tmpfs files on demand` | 通过 `HostRightsExporter` 和 `RightsPreparer` 在锁外按需将 tmpfs 文件提升为宿主 memfd，保留 `EWOULDBLOCK` 重试时的 `Control.Rights`，对只读缓存使用 `MAP_PRIVATE` 并执行写封存约束 | 通过 `SCM_RIGHTS` 导出 Wayland 共享内存、dma-buf 与同步文件，未导出的 tmpfs 文件沿用原有路径 |
| `eventfd: poll imported host eventfds before blocking reads and writes` | 对外部导入的宿主 eventfd（`!sentryOwnedHostfd`）在 `hostReadLocked`/`Signal` 读写前用 `fdnotifier.NonBlockingPoll` 探测就绪，未就绪返回 `ErrWouldBlock` | 避免持 `efd.mu` 阻塞宿主线程且不篡改共享给宿主对端（如 PulseAudio `srbchannel` `fdsem`）的 `O_NONBLOCK` 标志 |
| `sysfs/netlink: support dynamic sysfs files and NETLINK_KOBJECT_UEVENT multicast` | 在 `fsimpl/sys` 为 `CustomDir` 增补 `Dynamic` 只读动态文件回调；在 `socket/netlink` 放行 `NETLINK_KOBJECT_UEVENT` 组 1/2 组播订阅、保留 `GetSockName`/`RecvMsg` 多播组掩码并导出 `BroadcastMulticast` | 支撑树外 `virtgpu`/`vinput` 实时暴露 `/sys/class/drm/card0-DSI-1/{modes,edid,enabled}` 并向未修改 `libudev` 投递 DRM 热插拔 uevent |

### 升级 gVisor

1. 在子模块找到目标 release 在 `go` 分支上的首个合并点并新建分支，按顺序 cherry-pick 全部补丁。
2. 更新 `tools/stateify` 的 gVisor 版本与 `MODULE.bazel` 锁，同步更新 `tools/device/upstream_policy.go` 并用 `bazel run //tools/device -- upstream-build` 重建测试件。
3. 运行 `bazel test --build_tests_only //...`、`bazel build //app:rosetta_debug //app:rosetta_android_test` 及完整设备 baseline，用 `upstream-compare` 逐项核对零回退；旧分支头推成 `archive/*` tag 后同提交更新主仓指针。

---

## Docker Engine 系列与 Arcane 补丁

Android App 进程无 root、不能 `chown`/`mount`、不能起 shim 进程，且 Android seccomp 对 `mount(2)`/`umount2(2)` 直接终止进程。Go 的 `android` 目标同时匹配 `_linux.go`，因此补丁给替换的 Linux 文件加 `!android`，Android 版本放在 `_android.go` 中，Linux 上游行为保持原样。

### `3rdparty/moby`

| 提交 | 内容与原因 |
|---|---|
| `daemon: use the app identity and Linux container platform on Android` | `daemon/internal/rootids.Pair` 在 Android 上返回 App UID/GID，套接字使用 0660。`daemon/internal/platform.OS` 将 Linux 作为镜像和容器平台。 |
| `daemon: embed containerd runtime, buildkit executor, and checkpoint support on android` | 嵌入 containerd 运行时、BuildKit 执行器与 checkpoint；禁用宿主 `mount`/`runc`/`docker-init` 与 `os/exec`（避免 Android 10 `pidfd_open` seccomp 终止）；刷新 checkpoint GC 根复用 blob |
| `daemon: access merged container filesystems through embedder on android` | `daemon/snapshotter.SetContainerFS` 让用户解析、导出、`Changes`、卷初始化与 `docker cp` 通过嵌入方访问合并文件系统 |
| `libnetwork: run container networks through the embedder on android` | 经 `libnetwork.SetDrivers` 与 `osl.SetNetwork` 接入 Sentry netstack；禁用 netlink（避免 SELinux 拒绝 `bind(2)` 后 `vishvananda/netlink` GC finalizer 误关复用 FD） |
| `daemon: report container processes, stats, and cgroup capabilities on android` | `ContainerTop`、系统 CPU/内存统计与 `pkg/sysinfo` 走运行时数据，不执行宿主 `ps` 或读取被 SELinux 拦截的 `/proc/stat`/`/sys/fs/cgroup` |
| `daemon: allow android embedders to forward container labels to OCI annotations` | 提供 `daemon.SetAnnotationLabelFilter` 钩子由调用方按前缀将容器标签转为 OCI annotations（显式 `HostConfig.Annotations` 优先） |

### `3rdparty/buildkit`、`platforms` 与 `sys`

- **`buildkit`（2 个提交）**：`android: access layered snapshots and export blobs through embedder without host mounts`（经嵌入 `rosetta` differ 与文件/哈希/挂载读接口绕开宿主 `mount`/`chown`）；`android: adapt archutil platform detection and resource sampling for Android`（返回注册平台并改用空资源采样，避开 `chroot` 与 SELinux）。
- **`platforms`（1 个提交）**：`Use linux as the default OS on android`。
- **`sys`（1 个提交）**：`mount: do not call mount(2) or umount2(2) on android`（`Unmount`/`RecursiveUnmount` 返回 nil，`Mount` 返回 `EPERM`）。

### `3rdparty/arcane`

- **`backend: brand as Rosetta, clear stale actor leases, and start faster`**：品牌化与默认管理员名；确认 UDP 未占用后清理本地 SQLite 过期 Francis 租约（消除被强杀后 150 秒阻塞）；提前 HTTP 监听并精简冷启动 I/O 与 Argon2id 占位哈希。
- **`frontend: integrate the Rosetta dashboard with offline WebView support`** 整合 Rosetta 的 Light/Dark/OLED 主题、三键导航安全区、中英文、本地配置与镜像源探活、Wayland 显示和音频控制以及首屏交接。锁定 `@inlang/*` 插件，在离线环境构建支持 Android API 29 起的 WebView 前端。
- **`build: add native Bazel targets for the server, frontend and CLI`** 定义服务端、前端与 CLI 的 [Bazel 构建](#arcane-构建)。
- **`frontend: adapt display status badge to exclusive virtual KMS state`** 将容器详情页的显示状态卡片从 `activeWindows`/`pointerLocked` 切换为 `kmsActive`（`Active` / `Ready · Idle`）。
- **`backend: fix container processes, self-protection, local image detection, and Rosetta branding`** 补全 `ContainerTop` `-ef` 参数回退、基于 `selfcontainer.CurrentContainerID()` 保护 `rosetta-ui` 免受自杀操作、识别 Docker Engine API >= 1.53 无 `Identity.Pull` 的本地镜像并跳过远程更新探测、约束备份工具镜像拉取超时并刷新居中 Rosetta 图标与动画速度。
- **`frontend: fix mobile and landscape layouts, safe areas, overlays, stats, and i18n`** 将短高横屏（`max-height: 499px`）归入移动布局、补全各类抽屉/浮层/表格工具栏/弹窗的安全区与边界约束、禁用受保护仪表盘容器全部生命周期按钮、适配无宿主 CPU 计数器的容器指标并补全中英文 Rosetta 本地化。

### `3rdparty/mobileglues`

- **`shader: pass the converted source to glShaderSource as one string`**：合并转换后的着色器源码为单字符串传给驱动；
- **`build: remove the perfetto submodule`**：移除不必要的嵌套子模块以适配单仓 Bazel 构建；
- **`egl: isolate EGL dispatch and export GLX and ARB entry points`** 通过 `mg_egl_dispatch` 分发隐藏的 EGL 符号，支持 `RTLD_LOCAL` 查找并导出 GLX 和 ARB 兼容符号。
- **`config: resolve default config directory relative to library $ORIGIN`**：按共享库 `$ORIGIN` 解析默认配置目录（`/mnt/asl/opt/graphics/share/mobileglues`）；
- **`gl: support GL_OES_EGL_image, legacy GLSL lowering, and original shader source queries`**：补全 `GL_OES_EGL_image`（`glEGLImageTargetTexture2DOES` / `glEGLImageTargetRenderbufferStorageOES` 及纹理状态同步）、修复 `replace_line_starting_with` 并将 GLSL `< 140`/compatibility 降级到 `#version 330` 核心配合 SPIRV-Cross 清除自动分配的阶段 I/O location（保留 `glBindAttribLocation` 与按名 varying 链接）、记录原始着色器源码供 `glGetShaderiv(GL_SHADER_SOURCE_LENGTH)` / `glGetShaderSource` 查询，使 `Xwayland` glamor 与旧版桌面 GL 程序在 MobileGlues 上正常硬件加速；
- **`build: add native Bazel targets with portable TLS linking`** 使用 Bzlmod 构建 Linux 和 Android 的 `libmobileglues.so`、宿主 `glslangValidator` 和无 GPU 单测。Linux 隐藏公共 EGL 符号，由编译器按可见性选择 TLS 模型。Android 库保持 16 KB 页对齐。
- **`glx: export standard GLX 1.0-1.4 no-op stubs`** 按 `glXQueryExtension() == 0` 语义补全标准 GLX 1.0–1.4 入口（`glXChooseFBConfig`、`glXMakeCurrent`、`glXChooseVisual` 等），使链接 `libGL.so.1`/`libGLX.so.0` 的二进制（如 Qt6 `libQt6Gui.so.6`/KWin 6、GStreamer `libgstgl`）在纯 Wayland/DRM 环境下零 `LD_PRELOAD` 直接装载。
- **`init/config: lazily initialize hidden-EGL MobileGlues and honor $ORIGIN config`** 在 Linux 隐藏 EGL 模式（`MG_NO_PUBLIC_EGL`）下移除 `.init_array` 构造期急切初始化，改为在 `mg_egl_dispatch()` / `glXGetProcAddress()` 首次被桌面 GL 调用时经 `std::call_once` 惰性初始化，并在 `$ORIGIN` 解析到 `config.json` 时标记 `is_custom_mg_dir = true`（避免回退默认配置）及修正未登记外部 `EGLDisplay` 的 `mg_display_release` 返回值。
- **`egl: accept desktop context attributes as EGL 1.5 specifies`** 请求的桌面 GL 版本低于 3.2（或未给主版本）时按 EGL 1.5 §3.7.1.1 忽略 `EGL_CONTEXT_OPENGL_PROFILE_MASK`，并接受 `EGL_LOSE_CONTEXT_ON_RESET` 复位策略，使 Qt 6 QtQuick 的 `QSurfaceFormat` 不再得到 `EGL_BAD_MATCH`（`3009`）而回退软件渲染。
- **`glsl: restore user identifiers renamed by SPIRV-Cross`** 转换后的 ESSL 中，凡是原始 GLSL 里出现过的 `_<数字>`、`_<数字>_*`、`_m<数字>` 名字从 `_RESERVED_IDENTIFIER_FIXUP*` 还原（同名 SPIRV-Cross 临时变量先改为 `_mg_spv*`），恢复 Qt 6 `qsb` 着色器的按名 uniform 查询；着色器缓存键随之换代。附 `reserved_identifiers_test`。
- **`gl: map default-framebuffer buffers to GL_BACK and implement glDepthRange`** 默认帧缓冲上的 `glDrawBuffers`/`glReadBuffer` 把桌面 GL 的 `GL_BACK_LEFT`/`GL_FRONT_LEFT`/`GL_FRONT`/`GL_LEFT`/`GL_FRONT_AND_BACK` 映射为 GLES 唯一合法的 `GL_BACK`（消除每帧 `GL_INVALID_OPERATION`），并把原先的空桩 `glDepthRange` 转发为 `glDepthRangef`。`framebuffer_shuffle_test` 覆盖默认帧缓冲映射。

### `3rdparty/gfxstream`

- **`host/native_window: scope xcb dependency to Linux in BUILD.bazel`**：将 `//third_party/xcb` 限定在 `@platforms//os:linux`，使无头 Android 构建直接编译 `native_sub_window_stub.cpp` 且不拉入 X11/xcb；
- **`host/gl: allow stencil-free EGL configs and clone no-stencil variants`**：在 `EglDisplay::addConfig` 放行 `stencil_size == 0` 并为 8-bit 深度配置克隆无 stencil 条目，兼容原版 `glmark2` 等标准 Linux 客户端；
- **`host: share Android hardware buffers across GL and Vulkan with balanced lifetimes`** 处理 GL 和 Vulkan 共存时的 `BufferVk` 创建、清理 `ColorBuffer` 并配对硬件缓冲区引用。通过 `EGL_ANDROID_image_native_buffer` 导入 Android 硬件缓冲区，实现 GL/VK 共享，并为无头 GLES 和合成器输出提供 `COMPOSER_OVERLAY` 缓冲区。
- **`host/vulkan: support injected drivers, deferred AHB layouts and Vulkan 1.1`** 跳过未映射的同步范围，在 Vulkan 1.1 宿主上将 `vkQueueSubmit2` 降为 `vkQueueSubmit`。允许注入预先打开的 Vulkan 驱动句柄，并为 `rowPitch == 0` 或 `size == 0` 的延迟绑定硬件缓冲区补齐布局。
- **`egl: pass through EGL_KHR_no_config_context end-to-end`** 在宿主 EGL 支持 `EGL_KHR_no_config_context` 时打通 guest EGL、宿主 EGL translator 与 `EmulationGl` 的 `EGL_NO_CONFIG_KHR` 透传，供 GTK4 等无配置上下文客户端直接创建 GLES 上下文。
- **`gl: preprocess GLSL via Mesa glcpp for samplerExternalOES and Adreno struct varyings`** 通过主仓暴露的 `@mesa//:mesa_glcpp_standalone` 在 `common/utils` 提供标准 GLSL ES 预处理（`gfxstream::PreprocessGlsl`）；将 `GL2Encoder` 的 `samplerExternalOES` 改写切换为预处理后识别，避免未生效 `#ifdef` 分支误把普通 `sampler2D` uniform 标为外部纹理；在宿主 `GLESv2Context` 识别 Adreno 驱动后对 GLES→GLES 片段着色器的结构体 `in` varying 自动插入局部拷贝辅助函数（同时保留 `m_originalSrc` 供 `glGetShaderSource` 查询），规避 Adreno GLES 编译器将 struct varying 直接传参读零的缺陷。
- **`gles: add 32 MiB shared staging ring texture upload and export EGL native fence entries`** 在 `VirtioGpuPipeStream`/`GL2Encoder` 与宿主 `gles2_dec`/`ExternalObjectManager` 间新增 32 MiB 共享内存环形暂存区（`glTexImage2DSharedData` / `glTexSubImage2DSharedData`），绕开 `virtio-gpu-pipe` 1 MiB 分片拷贝加速客体合成器 2D `wl_shm` 纹理上传；修正 `GL2Encoder::s_glMapBufferOES` 将 `GL_WRITE_ONLY_OES` 映射为 `GL_MAP_WRITE_BIT`；并在 `egl_ftable.h`/`egl.cpp` 补全 `eglDupNativeFenceFDANDROID` 与 `eglWaitSyncKHR` 导出及 FD `>= 0` 判定，同时为宿主 `ColorBufferGl` 补全跨 EGL 纹理外部上传同步。
- **`gles/virtgpu: fix blit eglImageTex AHB leak, lazy mLinear backing, and expose GL_EXT_read_format_bgra`** 修复 `ColorBufferGl` blit 路径的 AHB 引用泄漏，惰性分配 `mLinear` 后备缓冲并暴露 `GL_EXT_read_format_bgra`。
- **`host/vulkan: lower non-Block struct I/O variables on Qualcomm GPUs`** 在 `vkCreateShaderModule` 中针对高通（Qualcomm `vendorID == 0x5143`）驱动将非 `Block` 装饰的 `OpTypeStruct` `Input`/`Output` 接口变量展开为连续 Vulkan `Location` 标量/向量/数组变量（如 GTK4 GSK Vulkan 全部 34 个着色器的 `Rect`/`RoundedRect` varying），规避 `libllvm-glnext.so` 在 `vkCreateGraphicsPipelines` 中的空指针解引用崩溃，并附带独立 SPIR-V 改写单测。
- **`gl/egl: fix EGL_VENDOR corruption, GL_CLAMP_TO_BORDER validation, and non-goldfish refcount pipe probe`** 仅在 `name == EGL_EXTENSIONS` 时拼接 `EGL_KHR_create_context` 以修复 `EGL_VENDOR` 被污染；在 `GLESv2Validation` 放行 `GL_CLAMP_TO_BORDER` 纹理/采样器寻址模式消除 `GL_INVALID_ENUM`；在 `egl_pbuffer_surface_t::init()` 仅对 `GRALLOC_TYPE_GOLDFISH` 尝试打开 `refcount` 管道，消除 `virtio-gpu` 路径上无意义的 `/dev/goldfish_pipe_dprctd` 探测报错。
- **`gles/pipe: coalesce virtio-gpu-pipe writes and enable async buffer updates`** 在 `VirtioGpuPipeStream` 的 4 MiB `m_virtio_mapped` 中对未满 256 KiB 的单向 GL 命令流合批暂存（在读回、`glFlush`、`eglSwapBuffers` 与共享暂存环等待前显式刷出），消除高频逐调用 `DRM_IOCTL_VIRTGPU_TRANSFER_TO_HOST` 往返；在 `GLSharedGroup` 跟踪单线程上下文归属，单线程下 `glBufferData` 走异步编码（跨线程共享后自动回退同步）；启用 `AsyncUnmapBufferEnabled` 使 `glUnmapBuffer`（写映射）与 `glFlushMappedBufferRange` 走异步批处理路径；并将 `GLClientState` 的 `set vao to self` 降级为 `GFXSTREAM_VERBOSE`。写合批状态机（`PipeWriteCoalescer.h`）与共享组线程跟踪（`SharedGroupThreadTracker.h`）拆为只含头文件的组件并各附宿主单测（`pipe_write_coalescer_test`、`gl_shared_group_test`）。
- **`host/egl: report native context creation failures`** 原厂 `eglCreateContext` 失败时 `EglOsEglDisplay::createContext` 返回空并记录错误码与存活原生上下文数，不再把 `EGL_NO_CONTEXT` 包成看似有效的上下文（之前该路径让客体拿到不能 `MakeCurrent` 的上下文，`glGetIntegerv` 全部读零）；同时修正 `EglContext` 在原生上下文缺失时对 GLES 上下文的重复释放，使失败以 `EGL_BAD_ALLOC` 回到客体而不是让显示进程崩溃。
- **`host/guest: fix thread-safe Android env overrides, FrameBuffer locking/refcount, and Vulkan/GLES safety`** 在 Android 上以互斥覆盖表替代运行期 `setenv`/`unsetenv`，修复 `FrameBuffer::ensureExternalColorBufferLocked` 锁重入与外部引用下溢，并加固 SPIR-V 降级、Vulkan 锁与 GLES 解码边界。
- **`host/egl: isolate host native share groups per guest share group`** 当宿主 EGL 支持 `EGL_KHR_image_base`、`EGL_KHR_gl_texture_2D_image`、`EGL_KHR_fence_sync` 与 `EGL_KHR_wait_sync` 时，按客体 `ShareGroup` 创建独立宿主原生共享组（解除 Adreno 单共享组 32 上下文硬上限）；将跨组 `EGL_GL_TEXTURE_2D_KHR` `EGLImage`、`EGLSyncKHR` 与 `egl{Set,Wait}ImageFenceANDROID` 映射至原生对象；将 `GLsync` 与离屏 PBuffer RBO 延迟删除隔离到 `ShareGroup` 并修正 `EglDisplay` 持锁析构与 `attachOrCreateShareGroup` 重入死锁；附 `share_group_test` 宿主单测。
- **`host/virtgpu: decouple pipe transfer locking and flush coalesced EGL teardown`** 在 `VirtioGpuFrontend` 引入 `std::shared_mutex` 与单 iovec `PIPE` 锁外快速路径、锁外销毁/析构上下文与资源；在 `VirtioGpuPipe` 拆分读写互斥锁并修复 `BufferQueue::waitUntilPushableLocked()` / `wakeAllWaiters()` 关闭唤醒死锁；仅在 `PIPE` 资源附着 `mHostPipe` 并在上下文销毁或最后 `PIPE` 解绑时关闭管道；在客体 `guest/egl/egl.cpp` 的上下文/表面/同步对象销毁及异步 `eglMakeCurrent` 解绑路径补齐 `PipeWriteCoalescer` 刷出；附 `virtio_gpu_pipe_test` 并发单测。
- **`host/gl: back non-blob B8G8R8A8 ColorBuffers with RGBA8 AHB on Android`** 将非 blob `RESOURCE_CREATE_3D` `B8G8R8A8_UNORM`/`B8G8R8X8_UNORM`（如 `wlroots`/`phoc` `XRGB8888`）在 Android GLES 宿主侧跳过 `ColorBufferVk` 并改由标准 NDK `AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM` AHB 支撑，恢复 HWC Tier 1 `RosettaLayer-0` 零拷贝直扫（`RESOURCE_CREATE_BLOB` 仍保留 `ColorBufferVk`）；在 `ColorBufferGl` 跟踪 `m_ahbUsesRgbaBacking`，为 `subUpdate`/`readPixels`/`readPixelsScaled`/`readback`/`readbackAsync`/`reformat` 与 `importAndroidHardwareBuffer` 补齐 R/B 字节序转换与 `GL_RGBA8` 元数据。

### `3rdparty/oboe-rs`

- **`Support Oboe 1.11.2 with thread-safe callback contexts`**：将内嵌 `sys/oboe` 升级至 Google Oboe 1.11.2、重新生成 Android 绑定并修正回调上下文所有权；
- **`build: add native Bazel module building standalone liboboe.so`**：新增原生 Bzlmod 定义（`MODULE.bazel`、`BUILD.bazel`、`defs.bzl`、`sys/BUILD.bazel`），直接以 Bazel 并行编译上游 Google Oboe 1.11.2 为独立 16 KB 对齐的 `liboboe.so`（动态链接 `libc++_shared.so`），取代 Cargo `build.rs` 静态编入。

### Arcane 构建

[Arcane 的 Bzlmod 模块](../../3rdparty/arcane/MODULE.bazel) 通过 `local_path_override` 接入。执行 `bazel build //guest/arcane:ui_image` 直接依赖 `@arcane//backend/cmd:arcane`。

| 所有者 | 构建职责 |
|---|---|
| Arcane 前端 | 从 `package.json` 选择 pnpm，按执行平台和锁文件准备离线依赖，在独立目录构建 SvelteKit。输出 `backend/frontend/dist` 作为 Go 的 `embedsrcs`。 |
| Arcane 后端 | Gazelle 按 `go.work` 解析三个 Go 模块。单独的依赖图保留上游 Docker 依赖和 quic-go 替换，复用统一 Go 工具链与 Protobuf。每个包由 `rules_go` 独立编译，链接时写入版本与修订号。 |
| 主仓 | [guest/arcane](../../guest/arcane/BUILD.bazel) 选择 Linux ARM64 优化配置，组装 OCI 目录、证书、环境变量和入口。Debug 和 Release 共用同一镜像。 |

### 升级 Docker Engine 系列与 Arcane

1. 在 `moby` 以新 `docker-v*` tag 重放补丁，再按新 `moby/go.mod` 要求的版本分别重放 `buildkit`、`platforms` 与 `sys` 补丁。
2. 在各 Go 子模块分别验证 `GOOS=linux` 与 `GOOS=android GOARCH=arm64 CGO_ENABLED=1` 双平台编译。
3. 在主仓执行 `go mod tidy`、运行统一质量门与设备验收；旧分支头推成 `archive/*` tag 后同提交更新主仓子模块指针与锁文件。
