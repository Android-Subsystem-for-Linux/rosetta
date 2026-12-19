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

| 子模块 | 上游基线 | 补丁数 | 主题概览（逐提交明细见下文各节） |
|---|---|---:|---|
| `3rdparty/gvisor` | `release-20261214.0`（`go` 合并点 `6ef94a750`，master `f1cf95c5`） | 15 | 宿主兼容、cpuid、binfmt、overlay、hostinet 可插拔网卡/地址改写、进程名与优先级降权通知、UDS/tmpfs/eventfd 零拷贝导出、动态 sysfs 与 `NETLINK_KOBJECT_UEVENT` 广播、蓝牙 UAPI 常量/地址结构及并发加固 |
| `3rdparty/moby` | `docker-v29.10.2`（`d47b472`；containerd `2.4.x`） | 7 | App UID/GID、Linux 容器 OS、嵌入式 containerd/BuildKit/checkpoint、合并 FS、netstack、进程/统计与标签转发及锁/路由/单调 CPU 统计修复 |
| `3rdparty/buildkit` | `v0.35.2`（`44bd848`） | 3 | 无宿主 mount 分层访问与导出、Android 平台探测/资源采样、overlay diff 门控与 localmounter/secret 修复 |
| `3rdparty/platforms` | `v1.0.0-rc.5`（`94edf53`） | 1 | Android 默认容器 OS 为 `linux` |
| `3rdparty/sys` | `mount/v0.3.5`（`8d586cf`） | 1 | Android 禁用 `mount(2)`/`umount2(2)` 防 seccomp 终止 |
| `3rdparty/arcane` | `v3.4.0`（`576a007`） | 3 | 后端品牌/启动加速与服务修复、前端 Rosetta 仪表盘与 3 语离线 i18n、原生 Bazel 构建与可注入 `dist_source` |
| `3rdparty/mobileglues` | MobileGlues `2.0.1`（`e341beb`） | 16 | `$ORIGIN` 配置与 32 MiB 可写 GLSL 缓存分离、隐藏 EGL + GLX 1.0–1.4 桩、GLSL/SPIRV-Cross 兼容与 `GL_EXT_framebuffer_object`、热路径冗余同步查询消除、`GL_KHR_no_error` 与 `GL_ARB_buffer_storage` 门控、原生 Bzlmod 构建 |
| `3rdparty/gfxstream` | `google/gfxstream`（`d5932aa7`） | 21 | Android Vulkan 1.1/驱动注入/AHB 共享、隔离原生 EGL 共享组、Mesa `glcpp` 与 Adreno 降级、`virtio-gpu-asg` 2 MiB 合批与对称 `eventfd` 唤醒、真 `sync_file` Out-Fence、压缩纹理直通、RGBA8 AHB 池与异步外部 YUV 围栏、端到端 GLES 3.2 与 `GL_EXT_buffer_storage`/`GL_KHR_no_error` 及客体本地符号绑定 |
| `3rdparty/mesa` | `mesa/mesa`（`6e4a7708`） | 7 | Linux virtgpu Vulkan/Wayland·X11 WSI/DRM syncobj、ASG 原子语义/500 µs 纯用户态自旋/写合批与持久 `eventfd` 唤醒、Vulkan 异步重置与真 `sync_file` Out-Fence |
| `3rdparty/ble` | `go-ble/ble`（`8c5522f`） | 3 | 核心 `ble`/`linux/att`/`linux/gatt` 零外部依赖剥离、ATT 服务端/客户端协议缺陷修复与保留显式句柄表 `NewHandleDB`、单元测试覆盖 |

---

## gVisor 补丁系列

文件系统全部在树外 [decorfs](../subsystems/storage/internals.md#原生-vfs-实现与-exclusive-缓存)，执行平台全部在树外 `runtime/core/sentry/pkg/sentry/platform/asl`（见 [asl 执行平台](../subsystems/kernel/asl-platform.md)），`pkg/sentry/fsimpl/gofer` 保持上游零定制。

| 提交 | 内容 | 为什么在树内 |
|---|---|---|
| `hostcompat: add Android/Linux host syscall compatibility` | 新包 `pkg/hostcompat`：statx、preadv2/pwritev2、membarrier、mmap_min_addr 的 Android 许可与回退；树内调用点只替换包前缀 | 树外 decorfs 与必要树内调用点共用，见 [hostcompat](../subsystems/kernel/hostcompat.md) |
| `cpuid: read host auxv and cpuinfo on Android` | Android 读取 auxv 与 cpuinfo，向 guest 暴露 HWCAP（`/proc/self/auxv` 要求可转储，见 [Employee 生命周期](../subsystems/process/lifecycle.md#启动)） | 上游按 `GOOS != linux` 早退 |
| `mm: only advertise [vsyscall] in maps and smaps on amd64` | arm64 不输出 `[vsyscall]` | 与 Linux 行为对齐 |
| `loader: add a kernel-scoped binary format handler` | Kernel 级 binfmt 接缝；procfs 提供 `/proc/sys/fs/binfmt_misc` 并保持永久为空 | 具体 binfmt 实现在树外；子用户命名空间挂 proc 依赖底层目录可见性 |
| `tcpip: let stacks opt out of the saved dangling endpoint set` | `stack.Options.ExcludeFromSave`：排除不随内核保存的栈关闭的 TCP 端点 | 该集合为 `tcpip` 包全局状态，树外 [NAT 网关](../subsystems/kernel/network.md#资源与生命周期)无法自行排除 |
| `ipv6: handle received address unreachable and prohibited errors` | 将 ICMPv6 代码 3/1 交给传输层按主机不可达报告，对齐 ICMPv4 | 网关用两者转告 Android 的 `EHOSTUNREACH`/`EACCES` |
| `overlay: support OCI whiteouts and dentry caching` | `OCIWhiteouts`（`.wh.X`）与 `MaxCachedDentries`（4096 项 LRU） | App UID 不能建 0:0 字符设备；多层镜像查路径按层数放大 |
| `kernel: expose optional address space process naming notifications` | 可选 `ProcessNameObserver` 在 task 创建/恢复/exec/leader 改名/组退出时通知地址空间名 | 生命周期状态在树内，树外只负责交付宿主 `SetProcessName` |
| `unix: export host file descriptors and promote sealed tmpfs files on demand` | 通过 `HostRightsExporter` 和 `RightsPreparer` 在锁外按需将 tmpfs 文件提升为宿主 memfd，保留 `EWOULDBLOCK` 重试时的 `Control.Rights`，对只读缓存使用 `MAP_PRIVATE` 并执行写封存约束 | 通过 `SCM_RIGHTS` 导出 Wayland 共享内存、dma-buf 与同步文件，未导出的 tmpfs 文件沿用原有路径 |
| `eventfd: poll imported host eventfds before blocking reads and writes` | 对外部导入的宿主 eventfd（`!sentryOwnedHostfd`）在 `hostReadLocked`/`Signal` 读写前用 `fdnotifier.NonBlockingPoll` 探测就绪，未就绪返回 `ErrWouldBlock` | 避免持 `efd.mu` 阻塞宿主线程且不篡改共享给宿主对端（如 PulseAudio `srbchannel` `fdsem`）的 `O_NONBLOCK` 标志 |
| `sysfs/netlink: support dynamic sysfs files and NETLINK_KOBJECT_UEVENT multicast` | 在 `fsimpl/sys` 为 `CustomDir` 增补 `Dynamic` 只读动态文件回调；在 `socket/netlink` 放行 `NETLINK_KOBJECT_UEVENT` 组 1/2 组播订阅、保留 `GetSockName`/`RecvMsg` 多播组掩码并导出 `BroadcastMulticast` | 支撑树外 `virtgpu`/`vinput` 实时暴露 `/sys/class/drm/card0-DSI-1/{modes,edid,enabled}` 并向未修改 `libudev` 投递 DRM 热插拔 uevent |
| `sentry: harden overlay locking, eventfd host polling, sysfs state, and binfmt exec paths` | 加固 overlay dentry 缓存锁序、导入宿主 eventfd 轮询边界、动态 sysfs 状态一致性与 binfmt exec 边界检查 | 涉及 gVisor 树内已有补丁交互路径 |
| `kernel: expose optional address space process priority notifications` | 可选 `ProcessPriorityObserver` 与 `platform.DemotionNice` 在 task 创建/克隆继承调度类/恢复/exec/leader 改 nice 或调度类/组退出时上报非负降权偏移 | 调度类、niceness 与线程组生命周期状态在树内，树外只负责合批交付宿主 `SetProcessPriority` |
| `hostinet: support pluggable interface queries, address rewriting, and restricted /proc/net` | 为 `hostinet.Stack` 新增可选 `InterfaceProvider`（并导出 `ExtractRoutes`、跳过受阻 `/proc/net/dev` 统计读取）与 `AddrRewriter`（覆盖 `Connect`/`SendMsg`/`RecvMsg`/`GetPeerName`），以及 `/proc/net/if_inet6` 不可读时的 `AF_INET6` socket 探测回退 | Android App UID 被 SELinux 禁止 `NETLINK_ROUTE` `RTM_GETLINK`/`RTM_GETADDR` 与 `/proc/net/{dev,if_inet6}`，树外无法直接替换 `hostinet` 内部查询与 socket 地址改写点 |
| `abi/linux: add Bluetooth socket address and protocol constants` | 新增 `pkg/abi/linux/bluetooth.go`：定义 `BTPROTO_*`、`SOL_*`、`BDADDR_*`、`HCI_*` 常量与 `SockAddrHCI`/`SockAddrL2`/`SockAddrRC`（实现 `linux.SockAddr` 与 `marshal.Marshallable`） | `linux.SockAddr` 包含未导出标记方法 `implementsSockAddr()`，树外 `AF_BLUETOOTH` 协议族无法在包外实现 `socket.Address` 序列化契约 |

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
| `android: lock container state reads, fix route deletion, and use monotonic CPU stats` | 加锁保护 Android 容器状态读取、修正删除路由行为并改用单调时钟计算整机 CPU 统计 |

### `3rdparty/buildkit`、`platforms` 与 `sys`

- **`buildkit`（3 个提交）**：`android: access layered snapshots and export blobs through embedder without host mounts`（经嵌入 `asl` differ 与文件/哈希/挂载读接口绕开宿主 `mount`/`chown`）；`android: adapt archutil platform detection and resource sampling for Android`（返回注册平台并改用空资源采样，避开 `chroot` 与 SELinux）；`android: gate overlay diff, fix localmounter release leak, and keep secret readable`（Android 门控 overlay diff、修复 `localmounter` 释放泄漏并保持 secret 文件可读）。
- **`platforms`（1 个提交）**：`Use linux as the default OS on android`。
- **`sys`（1 个提交）**：`mount: do not call mount(2) or umount2(2) on android`（`Unmount`/`RecursiveUnmount` 返回 nil，`Mount` 返回 `EPERM`）。

### `3rdparty/arcane`

- **`backend: brand as Rosetta, speed up startup, and fix container/image services`**：Rosetta 图标与默认管理员名；确认本地 loopback UDP 未占用后清理过期 SQLite Francis 租约（消除被强杀后 150 秒阻塞）；提前 HTTP 监听、精简冷启动 I/O 与 Argon2id 占位哈希；补全 `ContainerTop -ef` 回退、基于 `cgroup.CurrentContainerID()` 保护 `rosetta-ui` 免受自杀操作、识别 Docker Engine API >= 1.53 无 `Identity.Pull` 的本地镜像并跳过远程更新探测、约束备份工具镜像拉取超时及修复容器/镜像补丁服务资源处理。
- **`frontend: integrate the Rosetta dashboard with offline i18n and mobile layouts`**：整合 Rosetta 的 Light/Dark/OLED 主题、移动端与短高横屏（`max-height: 499px`）布局、三键导航安全区、`/settings/rosetta` 本地配置与镜像源探活、独占虚拟 KMS 显示状态卡、音频控制、受保护容器按钮禁用与首屏交接；锁定 `@inlang/plugin-*` 离线插件并将 `project.inlang/settings.json` 与 `locale-picker` 收窄为 `en`/`zh-CN`/`zh-TW`（保留上游 21 份其余语言 JSON 原样不动以消除升级冲突）；保持 `vite.config.ts` 的 `adapter-static` 原样，老版本 WebView（Chromium 74+）后处理完全移至主仓 `framework/compat/webview/`。
- **`build: add native Bazel targets with injectable frontend dist`**：定义服务端、前端与 CLI 的 [Bazel 构建](#arcane-构建)，经 `exec_python_runtime`（`cfg = "exec"`）在跨平台构建中统一调用宿主 CPython，在 `frontend_srcs` 中白名单隔离 `en`/`zh-CN`/`zh-TW` 三份翻译 JSON，并将 `backend/frontend` 拆分为 `raw_dist` 与可注入的 `dist_source` `label_flag`（stage 到本包 `dist/` 供 `//go:embed all:dist` 嵌入）。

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
- **`gl/egl/glx: fix context cleanup, GLX symbol lookup, and GLSL shader lowering edge cases`**：修复上下文清理竞态、GLX 符号查找与 GLSL 着色器降级边界用例。
- **`gl: support GL_EXT_framebuffer_object, 1D/3D FBO, unsized renderbuffer formats, and drop Release glGetError in glTexStorage2D`** 实现 `glFramebufferTexture1D{,EXT}`（映射到 1D 模拟的 `GL_TEXTURE_2D`）与 `glFramebufferTexture3D{,EXT}`（转发 `glFramebufferTextureLayer` 并保留附件跟踪）、补齐全部 17 个 `GL_EXT_framebuffer_object` 导出并在 `base_exts[]` 声明、在 `glRenderbufferStorage{,Multisample}` 映射桌面非定长内部格式（`GL_RGBA`/`GL_RGB`/`GL_RED`/`GL_RG`/`GL_DEPTH_COMPONENT{,32}`/`GL_DEPTH_STENCIL`/`GL_STENCIL_INDEX*`）为 GLES 3.0 定长格式，并将 `glTexStorage2D` 的无条件 `GLES.glGetError()` 替换为 `CHECK_GL_ERROR`。`framebuffer_shuffle_test` 覆盖 `*EXT` 别名、1D/3D 校验与 RBO 格式转换。
- **`config,glsl/cache: enable 32 MiB persistent GLSL cache in writable XDG dir`**：分离只读 `$ORIGIN/config.json` 发现与可写 `$XDG_CACHE_HOME/mobileglues` 运行时目录，默认启用 32 MiB 持久化 GLSL 着色器缓存（仍支持 `config.json` 显式设为 `0` 关闭），并采用 4 条/1 s 按进程 PID 原子 `.new.<pid>` 重命名落盘避免多应用并发写坏缓存。
- **`gl: eliminate redundant synchronous GLES queries on hot paths`**：在 `glCreateShader`/`glDeleteShader` 缓存着色器类型（`mg_get_shader_type`）免去 `glShaderSource` 与 `glAttachShader` 的 `GLES.glGetShaderiv(GL_SHADER_TYPE)`；在 `glCreateProgram`/`glAttachShader`/`glDetachShader`/`glDeleteProgram` 追踪程序附着着色器，使 `apply_uniform_defaults` 在无剥离 uniform 默认值时跳过 `GLES.glGetProgramiv`/`GLES.glGetAttachedShaders`；在 release 构建中跳过 `glGetError()` 无用后端同步排空；缓存 `GL_MAX_TEXTURE_IMAGE_UNITS`、`GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS`、`GL_MAX_DRAW_BUFFERS`、`GL_MAX_TEXTURE_SIZE`；在 `glCopyTexImage2D` 优先复用已追踪纹理 `internal_format`；新增 `mg_pixel_pack_state_t` 镜像并在 `mg_transfer_readback` 与 `DSAWrapper` 复用 `mg_driver_bound_buffer(GL_PIXEL_PACK_BUFFER)` 与 pack 状态镜像（附 `pixel_size_test` 校验）。
- **`egl,gl: forward EGL_KHR_create_context_no_error with fallback and gate glBufferStorage on GL_EXT_buffer_storage`**：在 `eglCreateContext` 校验 `EGL_CONTEXT_OPENGL_NO_ERROR_KHR` 与 `DEBUG`/`ROBUST` 互斥，仅在后端 EGL 声明支持时透传（不支持设备静默降级不失败）；在 `glBufferStorage` 按 `g_gles_caps.GL_EXT_buffer_storage && GLES.glBufferStorageEXT` 严格门控，且 `buffer_coherent_as_flush` 仅在调用方请求 `GL_MAP_PERSISTENT_BIT` 时补齐持久一致标志，避免非持久 `GL_DYNAMIC_STORAGE_BIT` 缓冲误触持久映射路径。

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
- **`host/gl: pool RGBA8 AHBs and use async native fences for external YUV AHB import`**：在 `NativeGlBlitter` 引入 6 槽 RGBA8 `AHardwareBuffer`/FBO/`EGLImage` 复用池，对外部 YUV 视频 AHB 导入以 `EGL_ANDROID_native_fence_sync` + `glFlush()` 异步完成 blit 并通过 `ExternalAhbReleaseFenceCallback` 回传释放围栏。
- **`gles: upgrade GLES channel to 3.2 and pass through native extensions`**：将 `gfxstream` GLES 通道从 3.1 端到端升级至 3.2（版本探测、上下文创建、OpenGLESDispatch 33 项 ES 3.2 核心入口与 23 项扩展入口、wire codec 重新生成、宿主转译器/共享组句柄映射与客体校验），按宿主支持透传 17 项原生扩展（含 `GL_EXT_multi_draw_arrays`/`GL_EXT_multi_draw_indirect`/`GL_EXT/OES_draw_elements_base_vertex` 单包 AEMU 编码与宿主回退循环、`GL_EXT_copy_image`、`GL_OES_sample_shading`、`GL_EXT_clip_control`、`GL_EXT_blend_func_extended`、`GL_EXT_disjoint_timer_query`、`GL_NV_polygon_mode`、`GL_EXT_depth_clamp`、`GL_EXT_sRGB_write_control`、`GL_EXT_multisample_compatibility`、`GL_EXT_clip_cull_distance`、`GL_EXT_texture_border_clamp`、`GL_EXT_texture_norm16`、`GL_EXT_texture_query_lod`、`GL_QCOM_texture_lod_bias`），并修复 `GL2Encoder::s_glDeleteShader`/`s_glDeleteProgram` 未按规范忽略句柄 `0` 的 `GL_INVALID_VALUE` 误报。
- **`gles,egl: optimize draw/state hot paths, support GL_KHR_no_error, and add zero-copy AHB GL_EXT_buffer_storage`**：在客体 `GL2Encoder`/`GLClientState`/`GLSharedGroup` 与宿主 `glestranslator` 引入每 VAO 顶点属性位图（`O(1)` `getVBOUsage`/`vertexAttributesBufferBacked`）、`HybridComponentManager` `ObjectDataMap`（保留 64 位键并在删除时即时清空 `shared_ptr` 槽位，附 `share_group_test` 校验）、单锁 `GLSharedGroup::useProgram` 与共享不可变校验缓存、`lastEncodedTexture` 绑定去重、纯 VBO/IBO `DrawElements*` 快路径以及宿主 `glUseProgram`/`glBindTexture` 单锁与去 driver 查询；端到端透传 `EGL_KHR_create_context_no_error` / `GL_KHR_no_error`（受 `supportsIsolatedShareGroups()` 与宿主扩展双重门控，不支持设备不暴露且返回 `EGL_BAD_ATTRIBUTE`，`GL_CONTEXT_FLAGS` 与 per-context 扩展串精确隔离）；基于独立原生 EGL 启动硬件一致性探针（直接 `mmap(dmabuf_fd)` 验证 CPU→GPU 双帧、`glBufferSubData` 与 Compute SSBO GPU→CPU 一致性，支持 `OFTEN→RARELY` 自动选择、`ASL_DISABLE_EXTERNAL_BUFFER_STORAGE=1` 开关与 64 缓冲 / 256 MiB 配额）和 `ExternalObjectManager` 上下文回收（附 `external_object_manager_test`）落地跨进程零拷贝 AHB `GL_EXT_buffer_storage`。
- **`guest/egl,GLESv2: advertise GL_EXT_unpack_subimage/GL_OES_mapbuffer and bind GLESv2 locally`**：在 ES 3.0+ 客体上下文中直接通告 `GL_EXT_unpack_subimage` 与 `GL_OES_mapbuffer`（并修正末尾无空格扩展串解析），导出并登记 `glGetBufferPointervOES` 别名，为 `libGLESv2_emulation.so` 启用 `-Wl,-Bsymbolic-functions` 防止外层桌面 GL 代理劫持内部 `glFinish`/`glGetIntegerv`，消除额外代理 `.so` 跳板。

### `3rdparty/mesa`

- **`gfxstream/guest: disable VK_DRIVER_FILES modification for testing`**：沿用上游 gfxstream 的 `PATCH.0001`，避免客体加载器改写 `VK_DRIVER_FILES`；
- **`gfxstream/guest,wsi,loader: enable Linux virtgpu Vulkan, DRM syncobj, dmabuf sync, and thread fixes`**：面向 Linux ARM64 客体补齐 `CAPSET_GFXSTREAM_VULKAN` 硬校验、Wayland/X11 WSI 原生 `zwp_linux_dmabuf_v1` 与 `wp_linux_drm_syncobj_v1`（`vk_drm_syncobj`）、`vk{Flush,Invalidate}MappedMemoryRanges` 的 `DMA_BUF_IOCTL_SYNC` 一致性、`gfxstream` 连接管理与线程状态清理，以及 `unregister_VkDeviceMemory` / `on_vkDestroyDevice_pre` 中的 DMA-BUF FD 与导出围栏池资源回收；
- **`gfxstream/asg: fix ring_buffer atomics and AddressSpaceStream Dekker sync, backoff, and flush`**：修正 `ring_buffer` `read_pos`/`write_pos` 原子语义与 `AddressSpaceStream` Dekker `SEQ_CST` 握手、分级退避与 ARM64 `yield`，并在 `writeFully`/`writeFullyAsync` Type-1 快路径补齐 `flush()`，避免 `vkQueueFlushCommandsGOOGLE` 遗留包滞留在流缓冲中；
- **`gfxstream/vulkan: support host-advertised async resets via vulkanCapset::hasAsyncResets`**：通过 `vulkanCapset::hasAsyncResets` 协商启用无回包 `vkReset{Fences,CommandPool,DescriptorPool,Event}AsyncGOOGLE`（显式 `stream->flush()` 保持跨线程 seqno 顺序），并在 `ResourceTracker::canAsyncResetFences` 中为外部 `SYNC_FD` 围栏保留同步重置，防止宿主替换 boxed 句柄与跨通道 `GFXSTREAM_CREATE_EXPORT_SYNC_VK` 竞态。
- **`gfxstream/guest: replace ASG sched_yield backoff with bounded userspace spin`**：将 `AddressSpaceStream::backoff()` 与 `ring_buffer.cpp` 的 `sched_yield()` 替换为 500 µs 纯用户态 `yield`/`pause` 自旋加指数 `usleep(50..1000 µs)`，消除 gVisor 内核态 `sched_yield` 风暴。
- **`gfxstream/vulkan: export real host sync_file FDs via GFXSTREAM_ACQUIRE_SYNC`**：在 `on_vkGetFenceFdKHR` 与 `exportSyncVkToSyncobjs` 中经宿主 `vkGetFenceFdKHR` + `GFXSTREAM_ACQUIRE_SYNC(kShareableOut)` 直接获取真实内核 `sync_file`（已触发围栏本地 `DRM_IOCTL_SYNCOBJ_{TIMELINE_,}SIGNAL` 完成，无宿主支持时平滑回退 `createFence`）。
- **`gfxstream/asg: batch Type-1 writes, deduplicate host pings, and wait on host-to-guest eventfd`**：移除 `AddressSpaceStream::writeFully` 小包路径的逐次强制 `flush()`（`writeFullyAsync` 保持及时冲刷）并将 `writeFullyLarge` 分块提至 `m_writeBufferSize / 2`（1 MiB）；在 `maybeNotifyHost` 先做 `SEQ_CST` 只读检查再原子 CAS `NEED_NOTIFY → CAN_CONSUME` 消除重入 `GFXSTREAM_CONTEXT_PING` 风暴；在 `DrmVirtGpuResource` 暴露 `waitAsgEvent()`（`DRM_IOCTL_VIRTGPU_WAIT` `flags = 0x02`）并将 `AddressSpaceStream` 500 µs 纯用户态自旋之后的 `usleep(50)` 替换为 Dekker `SEQ_CST` 持久 `eventfd` 阻塞唤醒。

### `3rdparty/ble`

- **`ble,linux/att: drop logxi and pkg/errors from core ble and att packages`**：移除 `ble`、`linux/att` 与 `linux/gatt` 中未维护的 `logxi` 与 `pkg/errors` 依赖，使核心 ATT/GATT 协议包实现零第三方 Go 依赖；
- **`linux/att,linux/gatt: fix ATT protocol bugs and add handle-preserving DB`**：将 `MaxMTU` 提升至 517 并修正 `ErrInsuffResources.Error()`；新增 `WriteCommandRequest.WithoutResponse()` 与 0 字节 Write Command 支持；新增 `att.NewHandleDB([]att.AttrSpec)` 与二分查表以保留显式/稀疏句柄与显式 `0x2902` CCCD 处理器；修复 `handleReadByGroupRequest` 未按组类型过滤、`handleReadRequest`/`handleReadBlobRequest` 静态超长属性越界与忽略偏移、`handleFindByTypeValueRequest` 动态读丢值、Prepared/Execute Write 队列越界与空队列 panic、并发写加锁及 `SetExchangeMTUHandler`/`SendNotification`/`SendIndication`；修复 `att.Client` `PrepareWrite` 漏写值、`ExecuteWrite` 切片长度越界、MTU 下限/除零检查与 `Loop()` 退出唤醒；修复 `gatt.Client` 发现句柄 uint16 回绕与重复 `DiscoverProfile(true)` 重复追加，并导出 `ATT()` 与 `SetRawNotificationHandler`；
- **`linux/att: add unit tests for server, handle DB, and client fixes`**：新增覆盖上述服务端/客户端与句柄表修复的 `-race` 单元测试。

### Arcane 构建

[Arcane 的 Bzlmod 模块](../../3rdparty/arcane/MODULE.bazel) 通过 `local_path_override` 接入。执行 `bazel build //guest/arcane:ui_image` 时，主仓 transition 将 `@arcane//backend/frontend:dist_source` 切向 `//guest/arcane:ui_dist`（由 `framework/compat/webview` 对 `@arcane//backend/frontend:raw_dist` 执行 Chromium 74+ 离线后处理）再嵌入 `@arcane//backend/cmd:arcane`。

| 所有者 | 构建职责 |
|---|---|
| Arcane 前端 | 从 `package.json` 选择 pnpm，按执行平台和锁文件准备离线依赖，在独立目录构建纯净 SvelteKit `raw_dist`（沙盒白名单仅传入 `en`/`zh-CN`/`zh-TW` 三份翻译），并经 `dist_source` `label_flag` 接收外部后处理后的静态目录 stage 为 `backend/frontend/dist` 供 Go `embedsrcs` 嵌入。 |
| `framework/compat/webview` | 独立离线处理任意 SvelteKit `dist`（Tailwind v4 CSS 降级、Chromium 74 ESM 校验、polyfill/主题色 IIFE 与能力探测加载器），零侵入 Arcane 源码。 |
| Arcane 后端 | Gazelle 按 `go.work` 解析三个 Go 模块。单独的依赖图保留上游 Docker 依赖和 quic-go 替换，复用统一 Go 工具链与 Protobuf。每个包由 `rules_go` 独立编译，链接时写入版本与修订号。 |
| 主仓 | [guest/arcane](../../guest/arcane/BUILD.bazel) 选择 Linux ARM64 优化配置、接入 `webview_compat_dist`（传入 `theme_style_id = "arcane-app-theme"`），组装 OCI 目录、证书、环境变量和入口。Debug 和 Release 共用同一镜像。 |

### 升级 Docker Engine 系列与 Arcane

1. 在 `moby` 以新 `docker-v*` tag 重放补丁，再按新 `moby/go.mod` 要求的版本分别重放 `buildkit`、`platforms` 与 `sys` 补丁。
2. 在各 Go 子模块分别验证 `GOOS=linux` 与 `GOOS=android GOARCH=arm64 CGO_ENABLED=1` 双平台编译。
3. 在主仓执行 `go mod tidy`、运行统一质量门与设备验收；旧分支头推成 `archive/*` tag 后同提交更新主仓子模块指针与锁文件。
