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
| `3rdparty/mobileglues` | MobileGlues `2.0.1`（`e341beb`） | 13 个提交（`$ORIGIN` 只读配置与 `$XDG_CACHE_HOME` 可写缓存分离、32 MiB 持久化 GLSL 着色器缓存与按 PID 原子落盘、`RTLD_LOCAL` GLX/ARB 符号导出、标准 GLX 1.0–1.4 桩导出、隐藏 EGL `mg_egl_dispatch` 表、移除 perfetto 子模块、单串 `glShaderSource`、`GL_OES_EGL_image` 与传统 GLSL 降级、原生 Bzlmod 模块、EGL 1.5 桌面上下文属性、SPIRV-Cross 保留名还原、默认帧缓冲读写缓冲映射与 `glDepthRange`、`GL_EXT_framebuffer_object` 全套入口/1D·3D FBO/非定长 RBO 格式映射与 `glTexStorage2D` 去同步 `glGetError`） |
| `3rdparty/gfxstream` | `google/gfxstream`（`d5932aa7`） | 17 个提交（Linux `xcb` 依赖与 Android 线程安全环境变量、Vulkan 驱动注入/1.1 降级/deferred AHB 与 Qualcomm struct I/O 降级、宿主原生 EGL 共享组隔离/无配置与无 stencil 配置/失败上报、Android GL/VK AHB 共享与非 blob `B8G8R8A8` 转 NDK `R8G8B8A8` AHB 直扫、Mesa `glcpp`/Adreno struct varying 改写与 GLES 校验、前端锁与 AHB 引用计数/异步缓冲更新、GLES `virtio-gpu-asg` 路由与 `RingStream` 退出/Dekker 同步修复、客体 EGL Sync 校验与状态修复、`RingStream::type1Read` 批量消费、`GFXSTREAM_CONTEXT_PING` 读写锁与锁外唤醒解耦、`destroyContext` ASG RingBlob 保活与资源解绑、ASG 双端有界纯用户态自旋零 `sched_yield`、GLES `EGL_SYNC_NATIVE_FENCE_ANDROID` 与 Vulkan 真内核 `sync_file` Out-Fence 导出与本地 `poll`、ASG `2 MiB / 256 KiB` 环扩容与 `rcDestroySyncKHRAsync`、硬件 ETC2/ASTC 压缩纹理直通与 `NativeTextureDecompression` 修复、宿→客持久 `eventfd` 对称 ASG 唤醒） |
| `3rdparty/mesa` | `mesa/mesa`（`6e4a7708`） | 7 个提交（保留上游测试环境变量补丁、Linux virtgpu Vulkan/Wayland·X11 WSI/DRM syncobj/DMA-BUF 一致性与设备销毁清理、`ring_buffer` 原子语义与 `AddressSpaceStream` Dekker 同步/退避/Type-1 冲刷、`vulkanCapset::hasAsyncResets` 异步重置协商与外部 SYNC_FD 围栏同步守卫、ASG 客体 500 µs 纯用户态自旋零 `sched_yield`、Vulkan 真内核 `sync_file` 导出经 `GFXSTREAM_ACQUIRE_SYNC` + `kShareableOut`、ASG Type-1 写合批/CAS 通知去重与 `VIRTGPU_WAIT_ASG_EVENT` 持久 `eventfd` 阻塞唤醒） |
| `3rdparty/oboe-rs` | `katyo/oboe-rs`（`0.6.1` `7ea2b9b`） | 4 个提交（升级内嵌 Google Oboe 至 1.11.2 及线程安全回调所有权、新增原生 Bzlmod 模块并构建独立 16 KB 对齐 `liboboe.so`、修复回调上下文析构顺序与 FFI 封装安全、暴露 ADPF 性能提示/子流采样率与空 `HintManager` 防护） |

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
2. 更新 `tools/stateify` 的 gVisor 版本与 `MODULE.bazel`（含 `gvisor_upstream.tests` 的 release/commit）锁文件；执行 `upstream` 时由 Bazel 按声明式目标（`//tests/upstream:bundle_{arm64,x86_64}` 与 `//tests/upstream:policy_json`）自动交叉编译测试件与冻结策略，不依赖 Docker。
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
- **`gl: support GL_EXT_framebuffer_object, 1D/3D FBO, unsized renderbuffer formats, and drop Release glGetError in glTexStorage2D`** 实现 `glFramebufferTexture1D{,EXT}`（映射到 1D 模拟的 `GL_TEXTURE_2D`）与 `glFramebufferTexture3D{,EXT}`（转发 `glFramebufferTextureLayer` 并保留附件跟踪）、补齐全部 17 个 `GL_EXT_framebuffer_object` 导出并在 `base_exts[]` 声明、在 `glRenderbufferStorage{,Multisample}` 映射桌面非定长内部格式（`GL_RGBA`/`GL_RGB`/`GL_RED`/`GL_RG`/`GL_DEPTH_COMPONENT{,32}`/`GL_DEPTH_STENCIL`/`GL_STENCIL_INDEX*`）为 GLES 3.0 定长格式，并将 `glTexStorage2D` 的无条件 `GLES.glGetError()` 替换为 `CHECK_GL_ERROR`。`framebuffer_shuffle_test` 覆盖 `*EXT` 别名、1D/3D 校验与 RBO 格式转换。
- **`config,glsl/cache: enable 32 MiB persistent GLSL cache in writable XDG dir`**：分离只读 `$ORIGIN/config.json` 发现与可写 `$XDG_CACHE_HOME/mobileglues` 运行时目录，默认启用 32 MiB 持久化 GLSL 着色器缓存（仍支持 `config.json` 显式设为 `0` 关闭），并采用 4 条/1 s 按进程 PID 原子 `.new.<pid>` 重命名落盘避免多应用并发写坏缓存。

### `3rdparty/gfxstream`

- **`build,common: scope Linux xcb dependency and add thread-safe Android env overrides`**：将 `host/native_window` 的 `//third_party/xcb` 依赖限定在 `@platforms//os:linux`，并在 Android 上用互斥保护的进程内环境变量覆盖表替代运行期 `setenv`/`unsetenv`；
- **`host/vulkan: support injected drivers, Vulkan 1.1 fallback, deferred AHB layouts, and Qualcomm struct I/O lowering`**：允许注入外部预打开的 Vulkan 驱动、跳过未映射同步范围、在 Vulkan 1.1 宿主将 `vkQueueSubmit2` 降级为 `vkQueueSubmit`、为延迟绑定 AHB 补齐布局，并在 `vkCreateShaderModule` 中针对 Qualcomm（`vendorID == 0x5143`）展开非 `Block` `OpTypeStruct` 接口变量（附 `spirv_struct_io_lower_unittest`），同时拆分 `ExternalObjectManager` 头文件与 `OpenGLESDispatch` 依赖；
- **`host/egl: isolate host native share groups, support no-config/stencil-free configs, and report context failures`**：在宿主支持 `EGL_KHR_image_base`/`gl_texture_2D_image`/`fence_sync`/`wait_sync` 时按客体 `ShareGroup` 隔离宿主原生 EGL 共享组（解除 Adreno 单共享组 32 上下文硬上限）并将跨组 `EGLImageKHR`/`EGLSyncKHR` 与 `egl{Set,Wait}ImageFenceANDROID` 映射至原生对象；保证 `EglImage` 原生资源在 `EglOS::Display` 销毁前释放、原生上下文销毁与 `eglTerminate` 在 `graphicsDriverLock` 内串行并透传原生 EGL 错误码；透传 `EGL_KHR_no_config_context`、放行/克隆无 stencil 配置、修复 `EGL_VENDOR` 污染并如实上报原生上下文创建失败（附 `share_group_test`）；
- **`host/gl: share Android AHB across GL/Vulkan and back non-blob B8G8R8A8 with RGBA8 AHB`**：打通 Android `AHardwareBuffer` 在 GL 与 Vulkan `ColorBuffer` 间的零拷贝共享与引用计数平衡（含 `COMPOSER_OVERLAY` 导出与 blit `eglImageTex` 回收）；将非 blob `RESOURCE_CREATE_3D` `B8G8R8A8_UNORM`/`B8G8R8X8_UNORM` 在 Android 侧改为标准 NDK `AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM` AHB 支撑以命中 HWC Tier 1 直扫（`RESOURCE_CREATE_BLOB` 仍严格保留 `ColorBufferVk`），并在 `ColorBufferGl` 维护 `m_usesRgbaBacking` 完成 CPU 上传/回读/重格式化字节序转换与边界校验；
- **`gl: preprocess GLSL via Mesa glcpp, fix Adreno struct varyings, and harden GLES validation`**：接入主仓 `@mesa//:mesa_glcpp_standalone` 提供标准 GLSL ES 预处理（附 `glsl_preprocess_test`），用于客体 `samplerExternalOES` 改写（附 `sampler_external_rewrite_test`）与宿主 Adreno 结构体 varying 局部拷贝降级（附 `adreno_shader_workaround_test`）；暴露 `GL_EXT_read_format_bgra` 并加固 `GL_CLAMP_TO_BORDER` 与 GLES 3.x 参数校验；
- **`virtgpu,gles: lock frontend state, preserve AHB refs, and enable async buffer updates`**：在 `VirtioGpuFrontend` 引入 `mStateMutex` 与锁外销毁及 `BufferQueue` 关闭唤醒；补齐 `allowGlOnlyRgbaAhb`、NV12/P010 AHB 映射、Android AHB 所有权计数平衡与惰性 `mLinear` 后备；接入 `ReplaceSamplerExternalWith2D`、256 KiB 跨行纹理打包、单线程 `GLSharedGroup` 异步 `glBufferData`（附 `gl_shared_group_test`）、`AsyncUnmapBufferEnabled` 与 EGL native fence / `EGL_KHR_no_config_context` 支持；
- **`asg,gles: enable GLES virtio-gpu-asg, fix RingStream teardown/Dekker sync, and skip redundant ProcessPipe`**：修复 Linux 客体 `HostConnection` GLES ASG 路由与 `kCapsetGfxStreamGles` 透传；在 ASG 路径跳过无用 `GLProcessPipe` 并修复 `ProcessPipe` 线程竞态；在宿主 `RingStream` / `AddressSpaceGraphicsContext` / `RenderThread` 补齐客体崩溃退出通知、Dekker `SEQ_CST` 握手、分级退避与 ARM64 `yield`（附 `ring_stream_sync_test`）。
- **`guest/egl: validate display on sync calls, fix sync status/condition, and guard null pbuffer attrs`**：为 `eglCreateSyncKHR` / `eglDestroySyncKHR` / `eglClientWaitSyncKHR` / `eglGetSyncAttribKHR` / `eglWaitSyncKHR` 补齐 `VALIDATE_DISPLAY_INIT`；修复 `eglClientWaitSyncKHR` 在超时时误置 signaled 及对 `EGL_SYNC_NATIVE_FENCE_ANDROID` 错写 condition 枚举值的问题；补齐 `EGL_SYNC_CONDITION_KHR` 原生 fence 条件值并防护 `eglCreatePbufferSurface` 传入空 `attrib_list`。
- **`host/asg: batch Type-1 transfers in RingStream::type1Read`**：移除 `RingStream::type1Read` 单条提前返回并批量消费连续 Type-1 传输，在返回前统一一次提交 `ring_buffer_advance_read` 与 `host_consumed_pos`（含缓冲满提前退出与中途非法 xfer 的精确提交），并在 `ring_stream_sync_test` 补充回绕、溢出、大包回退与异常单测。
- **`host/asg,virtgpu: decouple GFXSTREAM_CONTEXT_PING from exclusive frontend and ASG locks`**：在 `VirtioGpuFrontend` 对 `GFXSTREAM_CONTEXT_PING` 改为 `std::shared_lock<std::shared_mutex>` 查询 `asgId` 后锁外通知；在 `AddressSpaceDeviceState::pingAtHva` 对 `ASG_NOTIFY_AVAILABLE` 使用 `mContexts.find()` 与 `mActivePings` 活跃计数锁外执行 `perform()` 并在 `destroyHandle`/快照/清理等待 `mActivePings == 0`，消除跨客户端控制面排他锁阻塞与销毁竞态（附 4 线程并发压测）；
- **`host/virtgpu: keep ASG ring blobs alive and detach resources on destroyContext`**：在 `VirtioGpuFrontend::destroyContext()` 释放 `mStateMutex` 前为上下文关联的 ASG `RingBlob` 保留本地 `shared_ptr` 强引用，避免并发 `unrefResource` 提前解映射 ASG 共享环导致 UAF，并同步从全局资源的 `mAttachedContexts` 解绑该上下文 ID。
- **`asg: replace host and guest ring sched_yield loops with bounded userspace spin`**：将宿主 `RingStream::{readRaw,commitBuffer}` 与 `host/address_space/ring_buffer.cpp` 改为 200 µs 纯用户态 `CpuRelax()` 自旋加 Dekker `SEQ_CST` 校验与 `eventfd` 休眠，客体 `ring_buffer.c` 改为 500 µs `CLOCK_MONOTONIC` 纯用户态自旋加指数 `usleep`，全路径零 `sched_yield`。
- **`sync: export real kernel sync_file out-fences for GLES and Vulkan` & `sync: restrict kernel sync_file export to EGL_SYNC_NATIVE_FENCE_ANDROID`**：打通宿主 GLES `EGL_SYNC_NATIVE_FENCE_ANDROID`（`eglDupNativeFenceFDANDROID`）与 Vulkan `VK_KHR_external_fence_fd`（`vkGetFenceFdKHR`）经 `ExternalObjectManager` + `GFXSTREAM_ACQUIRE_SYNC(kShareableOut)` 导出真内核 `sync_file`（`VirtioGpuContext::Destroy` 清理未消费项）及本地 `poll(2)`，同时保持纯进程内 `EGL_SYNC_FENCE_KHR` 走轻量 ASG 路径不引入逐帧 `glFlush` 与 FD 传递开销。
- **`asg,egl: tune ASG ring to 2 MiB/256 KiB and use rcDestroySyncKHRAsync`**：将 `kAsgWriteBufferSize` 调至 2 MiB、统一 `VirtioGpuFrontend::fillCaps` 的三处硬编码环/缓冲尺寸常量、将宿主 `RenderThread` `kStreamBufferSize` 提升至 288 KiB（覆盖完整 256 KiB Type-1 步长免溢出），并在客体 `eglDestroySyncKHR` 无条件使用异步 `rcDestroySyncKHRAsync`。
- **`host/gl: fix compressed texture metadata/extension and enable NativeTextureDecompression`**：在 `glCompressedTexImage2D` 硬件直通前补齐 `s_glInitTexImage2D` 初始化 `TextureData` 尺寸与脏标记、在 `glCompressedTexSubImage2D` 直通分支置脏、为 `s_glInitTexImage{2,3}D` 补齐空指针防护、在 `initCapsLocked` 对 ETC2/ASTC 格式计数去重、在 `InitExtensionString` 暴露 `GL_KHR_texture_compression_astc_ldr`，并启用 `NativeTextureDecompression = true`。
- **`host/asg: add persistent host-to-guest eventfd wakeup with Dekker SEQ_CST sync`**：复用 `from_host_large_xfer.ring->state` 作为 `asg_guest_state`，新增 `ASG_SET_GUEST_NOTIFY_FD` 与 `stream_renderer_asg_set_guest_notify_fd` 为 ASG 上下文绑定持久宿主 `eventfd`（`pingAtHva` 走只读 `find` + `mActivePings` 防销毁竞态），在 `RingStream` 完成 `from_host` 写入与 `to_host` 消费后以 Dekker `SEQ_CST` 按需唤醒客体（退出/错误无条件唤醒），并在唤醒客体后将 `readRaw` 自旋预算单次延展至 600 µs 消除宿客体双睡乒乓（附 `GuestNotifyWakesOnlyWhenNeededAndOnExit` 单测）。

### `3rdparty/mesa`

- **`gfxstream/guest: disable VK_DRIVER_FILES modification for testing`**：沿用上游 gfxstream 的 `PATCH.0001`，避免客体加载器改写 `VK_DRIVER_FILES`；
- **`gfxstream/guest,wsi,loader: enable Linux virtgpu Vulkan, DRM syncobj, dmabuf sync, and thread fixes`**：面向 Linux ARM64 客体补齐 `CAPSET_GFXSTREAM_VULKAN` 硬校验、Wayland/X11 WSI 原生 `zwp_linux_dmabuf_v1` 与 `wp_linux_drm_syncobj_v1`（`vk_drm_syncobj`）、`vk{Flush,Invalidate}MappedMemoryRanges` 的 `DMA_BUF_IOCTL_SYNC` 一致性、`gfxstream` 连接管理与线程状态清理，以及 `unregister_VkDeviceMemory` / `on_vkDestroyDevice_pre` 中的 DMA-BUF FD 与导出围栏池资源回收；
- **`gfxstream/asg: fix ring_buffer atomics and AddressSpaceStream Dekker sync, backoff, and flush`**：修正 `ring_buffer` `read_pos`/`write_pos` 原子语义与 `AddressSpaceStream` Dekker `SEQ_CST` 握手、分级退避与 ARM64 `yield`，并在 `writeFully`/`writeFullyAsync` Type-1 快路径补齐 `flush()`，避免 `vkQueueFlushCommandsGOOGLE` 遗留包滞留在流缓冲中；
- **`gfxstream/vulkan: support host-advertised async resets via vulkanCapset::hasAsyncResets`**：通过 `vulkanCapset::hasAsyncResets` 协商启用无回包 `vkReset{Fences,CommandPool,DescriptorPool,Event}AsyncGOOGLE`（显式 `stream->flush()` 保持跨线程 seqno 顺序），并在 `ResourceTracker::canAsyncResetFences` 中为外部 `SYNC_FD` 围栏保留同步重置，防止宿主替换 boxed 句柄与跨通道 `GFXSTREAM_CREATE_EXPORT_SYNC_VK` 竞态。
- **`gfxstream/asg: replace guest sched_yield spin with 500us userspace backoff`**：将 `AddressSpaceStream::backoff()` 与 `ring_buffer.cpp` 的 `sched_yield()` 替换为 500 µs 纯用户态 `yield`/`pause` 自旋加指数 `usleep(50..1000 µs)`，消除 gVisor 内核态 `sched_yield` 风暴。
- **`gfxstream/vulkan: acquire host sync_file out-fences via GFXSTREAM_ACQUIRE_SYNC`**：在 `on_vkGetFenceFdKHR` 与 `exportSyncVkToSyncobjs` 中经宿主 `vkGetFenceFdKHR` + `GFXSTREAM_ACQUIRE_SYNC(kShareableOut)` 直接获取真实内核 `sync_file`（已触发围栏本地 `DRM_IOCTL_SYNCOBJ_{TIMELINE_,}SIGNAL` 完成，无宿主支持时平滑回退 `createFence`）。
- **`gfxstream/asg: batch Type-1 writes, deduplicate host pings, and wait on host-to-guest eventfd`**：移除 `AddressSpaceStream::writeFully` 小包路径的逐次强制 `flush()`（`writeFullyAsync` 保持及时冲刷）并将 `writeFullyLarge` 分块提至 `m_writeBufferSize / 2`（1 MiB）；在 `maybeNotifyHost` 先做 `SEQ_CST` 只读检查再原子 CAS `NEED_NOTIFY → CAN_CONSUME` 消除重入 `GFXSTREAM_CONTEXT_PING` 风暴；在 `DrmVirtGpuResource` 暴露 `waitAsgEvent()`（`DRM_IOCTL_VIRTGPU_WAIT` `flags = 0x02`）并将 `AddressSpaceStream` 500 µs 纯用户态自旋之后的 `usleep(50)` 替换为 Dekker `SEQ_CST` 持久 `eventfd` 阻塞唤醒。

### `3rdparty/oboe-rs`

- **`Support Oboe 1.11.2 with thread-safe callback contexts`**：将内嵌 `sys/oboe` 升级至 Google Oboe 1.11.2、重新生成 Android 绑定并修正回调上下文所有权；
- **`build: add native Bazel module building standalone liboboe.so`**：新增原生 Bzlmod 定义（`MODULE.bazel`、`BUILD.bazel`、`defs.bzl`、`sys/BUILD.bazel`），直接以 Bazel 并行编译上游 Google Oboe 1.11.2 为独立 16 KB 对齐的 `liboboe.so`（动态链接 `libc++_shared.so`），取代 Cargo `build.rs` 静态编入；
- **`audio: fix callback context lifecycle, stream close ordering, and FFI wrapper safety`**：同步回调上下文析构与流停止/关闭时序，避免回调并发 UAF 并更新四架构 FFI 绑定；
- **`audio: expose ADPF performance hint, device sample rate, and null-manager guard`**：在 `sys/{patch.bzl,BUILD.bazel}` 中以 Bazel 声明式补丁保持只读上游 `sys/oboe`（1.11.2）干净，将 `AudioStream::{set,is}PerformanceHintEnabled` 改为虚函数并由 `FilterAudioStream` 转发给子流，为 `AdpfWrapper::open` 补充 `APerformanceHint_getManager()` 空指针防护，新增 `AudioStream::getDeviceSampleRate()` 与四架构 FFI 及 `AudioStreamSafe` 绑定。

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
