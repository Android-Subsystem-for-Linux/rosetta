# 上游子模块分支与补丁维护

[文档目录](../README.md) · [第三方依赖](third-party.md) · [systrap 副本](../subsystems/kernel/systrap.md) · [容器引擎](../subsystems/engine/overview.md) · [术语表](../guide/glossary.md)

**`3rdparty/` 中带有组织补丁的子模块统一使用 `rosetta` 工作分支，补丁只保留无法在树外实现的最小接入点。** 通用工作流、提交规范与 `archive/*` 分支归档规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。

```mermaid
flowchart TB
    U["1. 选定上游固定基线（tag 或合并点）"] --> P["2. 按正交主题重放最小树内补丁"]
    P --> S["3. 三方合并树外副本（如 systrap-sync）"]
    S --> D["4. 审计补丁差异并验证 Linux / Android 双平台编译"]
    D --> T["5. 运行统一质量门与真机基线零回退验收"]
```

## 当前分支基线总览

| 子模块 | 上游基线 | 补丁概览 |
|---|---|---|
| `3rdparty/gvisor` | `release-20261109.0`（`go` 分支合并点 `c36d70fce`，master `a0e6be6f`） | 13 个提交（宿主兼容、cpuid、binfmt、overlay、bridge FDB、UDS/tmpfs/eventfd 跨边界零拷贝协作等） |
| `3rdparty/moby` | `docker-v29.10.0`（`06db173`；含 containerd 2.4.2） | 7 个提交（App UID/GID、Linux 容器 OS、嵌入式运行时与 BuildKit/checkpoint、合并 FS、netstack、进程/cgroup 与标签转发） |
| `3rdparty/buildkit` | `v0.35.0`（`f55949d`） | 2 个提交（无宿主 mount 分层访问与导出、Android 平台探测与资源采样适配） |
| `3rdparty/platforms` | `v1.0.0-rc.5`（`94edf53`） | 1 个提交（Android 默认容器 OS 为 `linux`） |
| `3rdparty/sys` | `mount/v0.3.5`（`8d586cf`） | 1 个提交（Android 禁用 `mount(2)`/`umount2(2)` 防 seccomp 终止） |
| `3rdparty/arcane` | `v3.1.1`（`eb6438a`） | 3 个提交（后端品牌与启动加速、前端 Rosetta 定制与 UI 视觉统一、离线构建与 API 29 WebView 兼容） |
| `3rdparty/mobileglues` | MobileGlues `2.0.1`（`e341beb`，`rosetta` 分支 `68506e4`） | 7 个提交（`$ORIGIN` 配置目录解析、`RTLD_LOCAL` GLX/ARB 符号导出、隐藏 EGL `mg_egl_dispatch` 表、移除 perfetto 子模块、单串 `glShaderSource`、`GL_OES_EGL_image` 与传统 GLSL 降级、原生 Bzlmod 模块） |
| `3rdparty/gfxstream` | `google/gfxstream`（`ea1439df`，`rosetta` 分支 `60e4451`） | 6 个提交（`xcb` 依赖限定 Linux、无 stencil EGLConfig、GL+VK 共存与 AHB 引用计数及 ColorBuffer 清理修复、Android AHB→EGLImage 零拷贝互操作与 `COMPOSER_OVERLAY` 导出、未映射范围同步保护与 Vulkan 1.1 `vkQueueSubmit2` 降级、外部预打开 `libvulkan.so` 句柄注入与 deferred AHB layout 判定补齐） |
| `3rdparty/oboe-rs` | `katyo/oboe-rs`（`0.6.1` `7ea2b9b`，`rosetta` 分支 `c2c2935`） | 2 个提交（升级内嵌 Google Oboe 至 1.11.2 及线程安全回调所有权、新增原生 Bzlmod 模块并构建独立 16 KB 对齐 `liboboe.so`） |

---

## gVisor 补丁系列

文件系统全部在树外 [decorfs](../subsystems/storage/implementation.md)，systrap 平台副本在 `runtime/core/sentry/`（见 [systrap 副本](../subsystems/kernel/systrap.md)），`pkg/sentry/fsimpl/gofer` 保持上游零定制。

| 提交 | 内容 | 为什么在树内 |
|---|---|---|
| `hostcompat: add Android/Linux host syscall compatibility` | 新包 `pkg/hostcompat`：statx、preadv2/pwritev2、membarrier、mmap_min_addr 的 Android 许可与回退；树内调用点只替换包前缀 | 树外 decorfs 与必要树内调用点共用，见 [hostcompat](../subsystems/kernel/hostcompat.md) |
| `cpuid: read host auxv and cpuinfo on Android` | Android 读取 auxv 与 cpuinfo，向 guest 暴露 HWCAP（`/proc/self/auxv` 要求可转储，见 [Worker 生命周期](../subsystems/workers/lifecycle.md#启动)） | 上游按 `GOOS != linux` 早退 |
| `mm: only advertise [vsyscall] in maps and smaps on amd64` | arm64 不输出 `[vsyscall]` | 与 Linux 行为对齐 |
| `loader: add a kernel-scoped binary format handler` | Kernel 级 binfmt 接缝；procfs 提供 `/proc/sys/fs/binfmt_misc` 并保持永久为空 | 具体 binfmt 实现在树外；子用户命名空间挂 proc 依赖底层目录可见性 |
| `tcpip: let stacks opt out of the saved dangling endpoint set` | `stack.Options.ExcludeFromSave`：排除不随内核保存的栈关闭的 TCP 端点 | 该集合为 `tcpip` 包全局状态，树外 [NAT 网关](../subsystems/kernel/network.md#资源与生命周期)无法自行排除 |
| `ipv6: handle received address unreachable and prohibited errors` | 将 ICMPv6 代码 3/1 交给传输层按主机不可达报告，对齐 ICMPv4 | 网关用两者转告 Android 的 `EHOSTUNREACH`/`EACCES` |
| `overlay: support OCI whiteouts, dentry caching, and read-write mapped copy-up` | `OCIWhiteouts`（`.wh.X`）、`MaxCachedDentries`（4096 项 LRU）及映射文件 copy-up 改用 `O_RDWR\|O_CREAT\|O_EXCL` | App UID 不能建 0:0 字符设备；多层镜像查路径按层数放大；`decorfs` `ConfigureMMap` 需要可读宿主 FD |
| `tcpip/bridge: use FDB for outbound unicast and stop flooding bridge-local frames` | `BridgeEndpoint` 按 FDB 单播转发，不再向所有容器端口泛洪单播帧 | 消除空闲容器被无关流量唤醒与多倍 `PacketBuffer` 复制 |
| `kernel: expose optional address space process naming notifications` | 可选 `ProcessNameObserver` 在 task 创建/恢复/exec/leader 改名/组退出时通知地址空间名 | 生命周期状态在树内，树外只负责交付宿主 `SetProcessName` |
| `unix: add HostRightsExporter hook for HostSender.Send and preserve rights on EWOULDBLOCK` | 为 `HostSender` 增加 `HostRightsExporter`/`RightsPreparer` 钩子并修复 `EWOULDBLOCK` 重试丢 `Control.Rights` | 供树外跨宿主 UDS 零拷贝导出 `dmabuf`/`sync_file`/`tmpfs` memfd 与管道 |
| `tmpfs: lazily promote regular files to a host memfd on PrepareHostMemFD` | 为 `tmpfs` 常规文件提供 `PrepareHostMemFD` 惰性提升（撤回共享执行器 PTE、迁移内容与 seal 到宿主 memfd 并拒绝 checkpoint） | 为 Wayland `wl_shm` 经 `SCM_RIGHTS` 零拷贝导出提供支撑，普通 tmpfs 文件零开销 |
| `fsutil/host: map read-only cached files privately and enforce write seals` | `MmapCachedFile` 只读映射改用 `MAP_PRIVATE`；`hostfs` 对写封存文件拒绝可写 `MAP_SHARED` | 对齐 Linux 封存 memfd 语义（Wayland XKB keymap 与 dma-buf 格式表） |
| `eventfd: poll imported host eventfds before blocking reads and writes` | 对外部导入的宿主 eventfd（`!sentryOwnedHostfd`）在 `hostReadLocked`/`Signal` 读写前用 `fdnotifier.NonBlockingPoll` 探测就绪，未就绪返回 `ErrWouldBlock` | 避免持 `efd.mu` 阻塞宿主线程且不篡改共享给宿主对端（如 PulseAudio `srbchannel` `fdsem`）的 `O_NONBLOCK` 标志 |

### 升级 gVisor

1. 在子模块找到目标 release 在 `go` 分支上的首个合并点并新建分支，按顺序 cherry-pick 全部补丁。
2. 在主仓三方合并 systrap 副本并复核偏离：
   ```sh
   bazel run //tools/systrap-sync -- merge <旧合并点> <新合并点>
   bazel run //tools/systrap-sync -- diff | less
   ```
3. 更新 `tools/stateify` 的 gVisor 版本与 `MODULE.bazel` 锁，同步更新 `tools/device/upstream_policy.go` 并用 `bazel run //tools/device -- upstream-build` 重建测试件。
4. 运行 `bazel test --build_tests_only //...`、`bazel build //app:rosetta_debug //app:rosetta_android_test` 及完整设备 baseline，用 `upstream-compare` 逐项核对零回退；旧分支头推成 `archive/*` tag 后同提交更新主仓指针。

---

## Docker Engine 系列与 Arcane 补丁

Android App 进程无 root、不能 `chown`/`mount`、不能起 shim 进程，且 Android seccomp 对 `mount(2)`/`umount2(2)` 直接终止进程。Go 的 `android` 目标同时匹配 `_linux.go`，因此补丁给替换的 Linux 文件加 `!android`，Android 版本放在 `_android.go` 中，Linux 上游行为保持原样。

### `3rdparty/moby`（7 个提交）

| 提交 | 内容与原因 |
|---|---|
| `daemon: run as the app identity and listen on an app-owned socket on android` | `daemon/internal/rootids.Pair` 返回 App UID/GID，socket 权限 0660（App 不能 `chown 0:0` 或 chgrp `docker`） |
| `daemon: report linux as the container OS on android` | `daemon/internal/platform.OS` 在 Android 返回 `linux`（容器与镜像为 Linux 而非 `android`） |
| `daemon: embed containerd runtime, buildkit executor, and checkpoint support on android` | 嵌入 containerd 运行时、BuildKit 执行器与 checkpoint；禁用宿主 `mount`/`runc`/`docker-init` 与 `os/exec`（避免 Android 10 `pidfd_open` seccomp 终止）；刷新 checkpoint GC 根复用 blob |
| `daemon: access merged container filesystems through embedder on android` | `daemon/snapshotter.SetContainerFS` 让用户解析、导出、`Changes`、卷初始化与 `docker cp` 通过嵌入方访问合并文件系统 |
| `libnetwork: run container networks through the embedder on android` | 经 `libnetwork.SetDrivers` 与 `osl.SetNetwork` 接入 Sentry netstack；禁用 netlink（避免 SELinux 拒绝 `bind(2)` 后 `vishvananda/netlink` GC finalizer 误关复用 FD） |
| `daemon: report container processes, stats, and cgroup capabilities on android` | `ContainerTop`、系统 CPU/内存统计与 `pkg/sysinfo` 走运行时数据，不执行宿主 `ps` 或读取被 SELinux 拦截的 `/proc/stat`/`/sys/fs/cgroup` |
| `daemon: allow android embedders to forward container labels to OCI annotations` | 提供 `daemon.SetAnnotationLabelFilter` 钩子由调用方按前缀将容器标签转为 OCI annotations（显式 `HostConfig.Annotations` 优先） |

### `3rdparty/buildkit`、`platforms` 与 `sys`

- **`buildkit`（2 个提交）**：`android: access layered snapshots and export blobs through embedder without host mounts`（经嵌入 `rosetta` differ 与文件/哈希/挂载读接口绕开宿主 `mount`/`chown`）；`android: adapt archutil platform detection and resource sampling for Android`（返回注册平台并改用空资源采样，避开 `chroot` 与 SELinux）。
- **`platforms`（1 个提交）**：`Use linux as the default OS on android`。
- **`sys`（1 个提交）**：`mount: do not call mount(2) or umount2(2) on android`（`Unmount`/`RecursiveUnmount` 返回 nil，`Mount` 返回 `EPERM`）。

### `3rdparty/arcane`（3 个提交）

- **`backend: brand as Rosetta, clear stale actor leases, and start faster`**：品牌化与默认管理员名；确认 UDP 未占用后清理本地 SQLite 过期 Francis 租约（消除被强杀后 150 秒阻塞）；提前 HTTP 监听并精简冷启动 I/O 与 Argon2id 占位哈希。
- **`frontend: customize the web UI for Rosetta`**：与 Android Compose 1:1 对应的暖色 Light/Dark/OLED 表面、同心圆角、三键导航净距与 `html.no-blur`；保留 `en`/`zh-CN`/`zh-TW`（首屏 JS 由 2.36 MB 降至 1.78 MB）；新增 `/settings/rosetta`（`daemon.json` 与镜像源探活）、本地容器 Wayland 显示/音频状态卡与首屏可交互桥接。
- **`frontend: support offline builds and Android API 29 WebView (Chromium 74+)`**：离线锁定 `@inlang/*` 插件（满足断网 RBE）；面向 Chromium 74+ 的单束原生 ESM 兼容管线（现代 WebView 125+ 零额外开销，旧 WebView 按版本按需加载 `compat-polyfills.js`/`*.legacy.css`/`legacy-theme.js`）。

### `3rdparty/mobileglues`（7 个提交）

- **`shader: pass the converted source to glShaderSource as one string`**：合并转换后的着色器源码为单字符串传给驱动；
- **`build: remove the perfetto submodule`**：移除不必要的嵌套子模块以适配单仓 Bazel 构建；
- **`egl: support hidden EGL symbols with mg_egl_dispatch table`**：支持隐藏内部 EGL 符号并通过 `mg_egl_dispatch` 分发；
- **`glx: support RTLD_LOCAL lookup and export GLX and ARB compatibility symbols`**：支持 `RTLD_LOCAL` 查找并导出 GLX/ARB 兼容符号；
- **`config: resolve default config directory relative to library $ORIGIN`**：按共享库 `$ORIGIN` 解析默认配置目录（`/mnt/asl/opt/graphics/share/mobileglues`）；
- **`gl: support GL_OES_EGL_image, legacy GLSL lowering, and original shader source queries`**：补全 `GL_OES_EGL_image`（`glEGLImageTargetTexture2DOES` / `glEGLImageTargetRenderbufferStorageOES` 及纹理状态同步）、修复 `replace_line_starting_with` 并将 GLSL `< 140`/compatibility 降级到 `#version 330` 核心配合 SPIRV-Cross 清除自动分配的阶段 I/O location（保留 `glBindAttribLocation` 与按名 varying 链接）、记录原始着色器源码供 `glGetShaderiv(GL_SHADER_SOURCE_LENGTH)` / `glGetShaderSource` 查询，使 `Xwayland` glamor 与旧版桌面 GL 程序在 MobileGlues 上正常硬件加速；
- **`build: add native Bazel module support`**：新增原生 Bzlmod 定义（`MODULE.bazel`、`BUILD.bazel`），直接由自带头文件与子模块构建 Linux/Android `libmobileglues.so`（Linux 隐藏公共 EGL 符号与 `local-dynamic` TLS，Android 16 KB 页对齐）、主机端 `glslangValidator` 及 3 项无 GPU 宿主单测，移除主仓外部 overlay。

### `3rdparty/gfxstream`（6 个提交）

- **`host/native_window: scope xcb dependency to Linux in BUILD.bazel`**：将 `//third_party/xcb` 限定在 `@platforms//os:linux`，使无头 Android 构建直接编译 `native_sub_window_stub.cpp` 且不拉入 X11/xcb；
- **`host/gl: allow stencil-free EGL configs and clone no-stencil variants`**：在 `EglDisplay::addConfig` 放行 `stencil_size == 0` 并为 8-bit 深度配置克隆无 stencil 条目，兼容原版 `glmark2` 等标准 Linux 客户端；
- **`host: fix GL+VK buffer creation, ColorBuffer cleanup, and Android AHB refcounting`**：修复 GL+VK 共存下 `BufferVk::create` 传入 `vulkanOnly=false` 必败、修复 `cleanupProcGLObjects_locked` 在 `guestManagedColorBufferLifetime=true` 时跳过 `m_procOwnedColorBuffers` 回收导致的 ColorBuffer 泄漏，并补齐 `VirtioGpuResource` 与 `dupColorBufferExtMemoryHandle` 的对称 `AHardwareBuffer_acquire`/`release`；
- **`host: enable Android AHB-to-EGLImage interop, headless GLES AHB export, and overlay usage`**：在 Android 宿主通过 `EGL_ANDROID_image_native_buffer` + `ColorBufferGl::importAndroidHardwareBuffer`（含 `eglSetImageInfoANDROID` 与 blit 后 `glFlush`）打通 GL-VK 零拷贝互操作，为无 Vulkan 设备的纯 GLES `ColorBuffer` 分配导出 `COMPOSER_OVERLAY` AHB，并为 Vulkan 彩色格式 AHB 附加 `AHARDWAREBUFFER_USAGE_COMPOSER_OVERLAY`（带回退重试）；
- **`host/vulkan: guard unmapped memory range sync and fall back vkQueueSubmit2 to vkQueueSubmit`**：在 `vkFlushMappedMemoryRanges`/`vkInvalidateMappedMemoryRanges` 过滤宿主未映射的直接映射 blob 范围，并在缺少 `vkQueueSubmit2`/`vkQueueSubmit2KHR` 的 Vulkan 1.1 宿主上自动降级到 `vkQueueSubmit`；
- **`host/vulkan: allow injected libvulkan handle and handle size=0 deferred AHB layouts`**：在 `VulkanDispatchImpl` 增加 `setVulkanLibraryHandle(void*)` 接受 `libadrenotools` 返回的 memfd 隔离 `libvulkan.so` 句柄，并在 `on_vkGetImageSubresourceLayout{,2}` 将 deferred AHB stride 补齐条件扩至 `rowPitch == 0 || size == 0`（修复 Mesa Turnip `fdl_pitch` 对未绑定 AHB 图像返回 `rowPitch=1, size=0` 导致 Wayland dmabuf 导入失败的问题）。

### `3rdparty/oboe-rs`（2 个提交）

- **`Support Oboe 1.11.2 with thread-safe callback contexts`**：将内嵌 `sys/oboe` 升级至 Google Oboe 1.11.2、重新生成 Android 绑定并修正回调上下文所有权；
- **`build: add native Bazel module building standalone liboboe.so`**：新增原生 Bzlmod 定义（`MODULE.bazel`、`BUILD.bazel`、`defs.bzl`、`sys/BUILD.bazel`），直接以 Bazel 并行编译上游 Google Oboe 1.11.2 为独立 16 KB 对齐的 `liboboe.so`（动态链接 `libc++_shared.so`），取代 Cargo `build.rs` 静态编入。

### 升级 Docker Engine 系列与 Arcane

1. 在 `moby` 以新 `docker-v*` tag 重放补丁，再按新 `moby/go.mod` 要求的版本分别重放 `buildkit`、`platforms` 与 `sys` 补丁。
2. 在各 Go 子模块分别验证 `GOOS=linux` 与 `GOOS=android GOARCH=arm64 CGO_ENABLED=1` 双平台编译。
3. 在主仓执行 `go mod tidy`、运行统一质量门与设备验收；旧分支头推成 `archive/*` tag 后同提交更新主仓子模块指针与锁文件。
