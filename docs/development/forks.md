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
| `3rdparty/gvisor` | `release-20261214.0`（`go` 合并点 `6ef94a750`，master `f1cf95c5`） | 13 | 宿主兼容、cpuid、binfmt、overlay、hostinet 可插拔网卡/地址改写/出站 socket 绑定、进程名与优先级通知、UDS/tmpfs/eventfd 零拷贝导出、动态 sysfs 与 `NETLINK_KOBJECT_UEVENT` 广播及通用 `RawSockAddr` 接缝 |
| `3rdparty/moby` | `docker-v29.10.2`（`d47b472`；containerd `2.4.x`） | 6 | App UID/GID、Linux 容器 OS、嵌入式 containerd/BuildKit/checkpoint 与 `--ipc=shareable`、合并 FS、netstack 与容器级上游 DNS 拨号、进程/单调 CPU 统计、cgroup v2 与标签转发 |
| `3rdparty/buildkit` | `v0.35.2`（`44bd848`） | 2 | 无宿主 mount 分层访问/导出（含 `FROM scratch`、`contenthash` `SnapshotFS` 持久化缓存与非 root `Chown` 适配）、Android 平台探测/资源采样与禁用 Linux `proxyprovider` |
| `3rdparty/platforms` | `v1.0.0-rc.5`（`94edf53`） | 1 | Android 默认容器 OS 为 `linux`（含 Android 单测对齐） |
| `3rdparty/sys` | `mount/v0.3.5`（`8d586cf`） | 1 | Android 禁用 `mount(2)`/`umount2(2)` 防 seccomp 终止 |
| `3rdparty/arcane` | `v3.4.0`（`576a007`） | 3 | 后端品牌/启动与服务修复、前端 Rosetta 仪表盘（含 `grpcjsb` 桥接、权限入口、编解码/摄像头独立开关与 3 语离线 i18n）、原生 `rules_js` Bazel 构建与 `dist_source`/`frontend_overlay` |
| `3rdparty/mobileglues` | MobileGlues `2.0.1`（`e341beb`） | 6 | 隐藏 EGL 分派/惰性初始化/`$ORIGIN` 配置与 GLX 1.0–1.4 桩、GLSL/SPIRV-Cross 兼容与 `GL_OES_EGL_image`、32 MiB 可写 GLSL 缓存、`GL_EXT_framebuffer_object`/默认帧缓冲映射、热路径同步查询消除/`GL_KHR_no_error`/`GL_ARB_buffer_storage` 门控与原生 Bzlmod 构建 |
| `3rdparty/gfxstream` | `google/gfxstream`（`d13e5bf9`） | 11 | Android Vulkan 1.1/驱动注入/AHB 共享、隔离原生 EGL 共享组、Mesa `glcpp` 与 Adreno 降级/压缩纹理直通、`virtio-gpu-asg` 2 MiB 合批与对称 `eventfd` 唤醒、真 `sync_file` Out-Fence、RGBA8 AHB 池与异步外部 YUV 围栏、端到端 GLES 3.2/本地符号绑定及热路径/`GL_KHR_no_error`/`GL_EXT_buffer_storage` |
| `3rdparty/mesa` | `mesa/mesa`（`a5976c17`） | 3 | 上游测试开关补丁、Linux virtgpu Vulkan/Wayland·X11 WSI/DRM syncobj/外部围栏同步重置与真 `sync_file` Out-Fence、ASG 500 µs 纯用户态自旋/Dekker 同步/写合批与持久 `eventfd` 唤醒 |

---

## gVisor 补丁系列

文件系统全部在树外 [decorfs](../subsystems/decorfs/internals.md#原生-vfs-实现与-exclusive-缓存)，执行平台全部在树外 `runtime/core/go/sentry/pkg/sentry/platform/asl`（见 [asl 执行平台](../subsystems/kernel/asl-platform.md)），`pkg/sentry/fsimpl/gofer` 保持上游零定制。

| 提交 | 内容 | 为什么在树内 |
|---|---|---|
| `hostcompat: add Android/Linux host syscall compatibility` | 新包 `pkg/hostcompat`：statx、preadv2/pwritev2、membarrier、mmap_min_addr 的 Android 许可与回退；树内调用点只替换包前缀 | 树外 `fsimpl/decorfs` 与必要树内调用点共用（中立宿主引擎 `framework/decorfs` 内化 API 29 `statx` 保持零 gVisor 依赖），见 [hostcompat](../subsystems/kernel/hostcompat.md) |
| `cpuid: read host auxv and cpuinfo on Android` | Android 读取 auxv 与 cpuinfo，向 guest 暴露 HWCAP（`/proc/self/auxv` 要求可转储，见 [Employee 生命周期](../subsystems/process/lifecycle.md#启动)） | 上游按 `GOOS != linux` 早退 |
| `mm: only advertise [vsyscall] in maps and smaps on amd64` | arm64 不输出 `[vsyscall]` | 与 Linux 行为对齐 |
| `loader: add a kernel-scoped binary format handler` | Kernel 级 binfmt 接缝；procfs 提供 `/proc/sys/fs/binfmt_misc` 并保持永久为空 | 具体 binfmt 实现在树外；子用户命名空间挂 proc 依赖底层目录可见性 |
| `tcpip: let stacks opt out of the saved dangling endpoint set` | `stack.Options.ExcludeFromSave`：排除不随内核保存的栈关闭的 TCP 端点 | 该集合为 `tcpip` 包全局状态，树外 [NAT 网关](../subsystems/kernel/network.md#资源与生命周期)无法自行排除 |
| `ipv6: handle received address unreachable and prohibited errors` | 将 ICMPv6 代码 3/1 交给传输层按主机不可达报告，对齐 ICMPv4 | 网关用两者转告 Android 的 `EHOSTUNREACH`/`EACCES` |
| `overlay: support OCI whiteouts and dentry caching` | `OCIWhiteouts`（`.wh.X`，跳过最底层下层 whiteout 探查）与 `MaxCachedDentries`（4096 项有界 LRU 缓存，逐出先于插入） | App UID 不能建 0:0 字符设备；多层镜像查路径按层数放大 |
| `kernel: expose optional address space process naming and priority notifications` | 可选 `ProcessNameObserver` 与 `ProcessPriorityObserver` 在 task 创建/克隆继承调度类/恢复/exec/leader 改名、改 nice 或调度类/组退出时上报地址空间进程名与原始 `(groupID, scheduler, niceness)` | 进程名、调度类、niceness 与线程组生命周期状态在树内；宿主命名交付与 Android 降权合批策略在树外 `platform/asl` 实现 |
| `unix: export host file descriptors and promote sealed tmpfs files on demand` | 通过 `HostRightsExporter` 和 `RightsPreparer` 在锁外按需将 tmpfs 文件提升为宿主 memfd（仅对真 `memfd_create` 文件同步 seal，跳过普通文件默认 `F_SEAL_SEAL` 哨兵），保留 `EWOULDBLOCK` 重试时的 `Control.Rights`；`MmapCachedFile`（含 `RegenerateMappings`）对只读块优先 `MAP_SHARED` 以保留上游原地 `mprotect` 升级，仅在写封存返回 `EPERM` 时回退 `MAP_PRIVATE` 并经 `mapping.private` 禁止对其 `mprotect`，`host.ConfigureMMap` 执行写封存约束 | 通过 `SCM_RIGHTS` 导出 Wayland 共享内存、`/dev/shm`、dma-buf 与同步文件，未导出的 tmpfs 文件沿用原有路径 |
| `eventfd: poll imported host eventfds before blocking reads and writes` | 对外部导入的宿主 eventfd（`!sentryOwnedHostfd`）在 `hostReadLocked`/`Signal` 读写前用 `fdnotifier.NonBlockingPoll` 探测就绪，未就绪返回 `ErrWouldBlock` | 避免持 `efd.mu` 阻塞宿主线程且不篡改共享给宿主对端（如 PulseAudio `srbchannel` `fdsem`）的 `O_NONBLOCK` 标志 |
| `sysfs/netlink: support dynamic sysfs files and NETLINK_KOBJECT_UEVENT multicast` | 在 `fsimpl/sys` 为 `CustomDir` 增补 `Dynamic` 只读动态文件回调（合并而非覆盖已有子目录）；在 `socket/netlink` 放行 `NETLINK_KOBJECT_UEVENT` 组 1/2 组播订阅、保留 `GetSockName`/`RecvMsg` 多播组掩码并导出 `BroadcastMulticast` | 支撑树外 `virtgpu`/`vinput` 实时暴露 `/sys/class/drm/card0-DSI-1/{modes,edid,enabled}` 并向未修改 `libudev` 投递 DRM 热插拔 uevent |
| `hostinet: support pluggable interface queries, address rewriting, outbound socket binding, and restricted /proc/net` | 为 `hostinet.Stack` 新增可选 `InterfaceProvider`（导出 `ExtractRoutes`、跳过受阻 `/proc/net/dev`）、`AddrRewriter`（覆盖 `Connect`/`SendMsg`/`RecvMsg`/`GetPeerName`）与 `SocketBinder`（配 `Socket.boundNet` `atomicbitops.Uint64` 缓存，于 `Connect` 首次建连与带目标地址 `SendMsg` 前回调），以及 `/proc/net/if_inet6` 不可读时的 `AF_INET6` socket 探测回退 | Android App UID 被 SELinux 禁止 `NETLINK_ROUTE` 与 `/proc/net/{dev,if_inet6}`，且多网络路由须按容器对宿主 socket fd 调用 `android_setsocknetwork` 并在 `hostinet.Socket` 上缓存已绑句柄 |
| `abi/linux: add RawSockAddr for out-of-tree socket families` | 在 `pkg/abi/linux/socket.go` 新增通用 `RawSockAddr` / `NewRawSockAddr` 包装（实现 `linux.SockAddr` 与 `marshal.Marshallable`）；蓝牙 UAPI 常量与地址结构全部保留在树外 `extensions/bluetooth/` | `linux.SockAddr` 包含未导出标记方法 `implementsSockAddr()`，树外协议族仅需这一通用接缝即可序列化自定义 `sockaddr` |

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
| `daemon: embed containerd runtime, buildkit executor, and checkpoint support on android` | 嵌入 containerd 运行时、BuildKit 执行器与 checkpoint（`pb.Caps.Init` 放在树外 `runtime/engine/go/engine.go`）；Android 无 `mount(2)` 创建 `--ipc=shareable` 宿主 `shm` 目录；禁用宿主 `mount`/`runc`/`docker-init` 与 `os/exec`（避免 Android 10 `pidfd_open` seccomp 终止）；唯一 ingest ref 与所有权隔离刷新 checkpoint GC 根 |
| `daemon: access merged container filesystems through embedder on android` | `daemon/snapshotter.SetContainerFS` 让用户解析、导出、`Changes`、卷初始化与 `docker cp` 通过嵌入方访问合并文件系统（运行中容器直走 Sentry RPC 免挂卷） |
| `libnetwork: run container networks through the embedder on android` | 经 `libnetwork.SetDrivers` 与 `osl.SetNetwork` 接入 Sentry netstack；禁用 netlink（避免 SELinux 拒绝 `bind(2)` 后 `vishvananda/netlink` GC finalizer 误关复用 FD）；修复路由删除与 `resolver_android` 失败路径套接字关闭，并新增 `osl.NetworkNamespace.DialHost` 让自定义网桥 `127.0.0.11` 内嵌解析器按发起查询容器命名空间透传网络绑定与上游 DNS 拨号 |
| `daemon: report container processes, stats, and cgroup capabilities on android` | `ContainerTop`、基于 `CLOCK_MONOTONIC` 的单调系统 CPU/内存统计与 `CgroupUnified: true` 的 `pkg/sysinfo` 走运行时数据，不执行宿主 `ps` 或读取被 SELinux 拦截的 `/proc/stat`/`/sys/fs/cgroup` |
| `daemon: allow android embedders to forward container labels to OCI annotations` | 提供 `daemon.SetAnnotationLabelFilter` 钩子由调用方按前缀将容器标签转为 OCI annotations（显式 `HostConfig.Annotations` 优先） |

### `3rdparty/buildkit`、`platforms` 与 `sys`

| 子模块 | 补丁主题 | 内容与原因 |
|---|---|---|
| `buildkit`（2） | 分层快照与导出 | `android: access layered snapshots and export blobs through embedder without host mounts`：经嵌入 `asl` differ、文件操作与 `contenthash` `SnapshotFS`（复用 BoltDB 基数树缓存与 `source/local` `HandleChange`）绕开宿主 `mount`/`chown`（支持 `FROM scratch`、`ssh`/`http`/`containerblob` `Chown` `EPERM` 适配与 secret 可读权限） |
| `buildkit` | 平台探测、网络与资源采样 | `android: adapt archutil, network providers, and resource sampling for Android`：返回注册平台、禁用 Linux `proxyprovider` 并改用空资源采样，避开 `chroot`、`umount2`、无用 RSA 密钥生成与 SELinux |
| `platforms`（1） | 默认 OS | `Use linux as the default OS on android`（同步修正 Android 下默认平台单测预期） |
| `sys`（1） | 禁用宿主挂载 | `mount: do not call mount(2) or umount2(2) on android`：`Unmount`/`RecursiveUnmount` 返回 nil，`Mount` 返回 `EPERM` |

### `3rdparty/arcane`

| 提交 | 内容与原因 |
|---|---|
| `backend: brand as Rosetta, speed up startup, and fix container/image services` | Rosetta 品牌与默认管理员名；持本地 loopback UDP 探测套接字跨 `prepareStore()` 清理过期 SQLite Francis 租约（消除强杀后 150 s 阻塞且防启动竞态）；精简冷启动 I/O 与有效登录路径的 Argon2id 占位哈希；补全 `ContainerTop -ef` 回退、经 `cgroup.CurrentContainerID()` 保护 `rosetta-ui` 免自杀/自暂停、多标签识别 API ≥ 1.53 远程镜像并修复容器/镜像服务资源处理 |
| `frontend: integrate the Rosetta dashboard with grpcjsb bridge, offline i18n, toggles, permissions, and mobile layouts` | Light/Dark/OLED 主题、移动端与短高横屏（`max-height: 499px`）安全区布局、`/settings/rosetta` 本地配置/镜像源探活/App 权限入口、独占 KMS 显示状态卡、显示/音频/编解码/摄像头独立开关、基于 `GrpcJsbTransport` + `@protobuf-ts/runtime{,-rpc}` 的类型化 `bridge.ts`、受保护容器按钮禁用与首屏交接；锁定 `@inlang/plugin-*` 离线插件并将 `locale-picker` 收窄为 `en`/`zh-CN`/`zh-TW`；老 WebView 后处理外置到 `tools/webview-compat/` |
| `build: add native Bazel targets with rules_js frontend build and overlay` | 定义服务端、前端（`aspect_rules_js` + 标准 v9.0 `pnpm-lock.yaml`）与 CLI 的 [Bazel 构建](#arcane-构建)，白名单隔离 3 份翻译 JSON，并暴露 `backend/frontend` 的 `dist_source` 与只读 `frontend_overlay` `label_flag` |

---

## 图形栈子模块补丁

### `3rdparty/mobileglues`

| 提交 | 内容与原因（共 6 项） |
|---|---|
| `egl,glx,init: isolate hidden EGL dispatch, lazy-init from $ORIGIN config, export GLX 1.0-1.4 stubs, and accept EGL 1.5 desktop attributes` | `-DMG_NO_PUBLIC_EGL` 经 `mg_egl_dispatch` 路由隐藏 EGL 与 `std::call_once` 惰性初始化、`$ORIGIN` 发现只读配置、补全标准 GLX 1.0–1.4 桩（零 `LD_PRELOAD` 支撑 Qt6/KWin/GStreamer）与 EGL 1.5 桌面上下文属性兼容 |
| `glsl,shader: support GL_OES_EGL_image, legacy GLSL lowering, SPIRV-Cross identifier recovery, and original shader source queries` | 单串 `glShaderSource`、`GL_OES_EGL_image`（零同步查询惰性失效纹理元数据）、GLSL `< 140` 降级、还原 Qt 6 `qsb` `_<数字>`/`_m<数字>` uniform 标识（附 `reserved_identifiers_test`）与原始着色器源码查询 |
| `config,glsl/cache: enable 32 MiB persistent GLSL cache in writable XDG dir` | 分离只读配置与可写 `$XDG_CACHE_HOME/mobileglues` 32 MiB 持久化着色器缓存，复用上游流式 SHA-256 并补齐线程互斥、进程/线程隔离临时文件与阶段键 |
| `gl: support GL_EXT_framebuffer_object, 1D/3D FBO, default-framebuffer GL_BACK, glDepthRange, and unsized RBO formats` | 默认帧缓冲映射 `GL_BACK`、`glDepthRange`、17 项 `GL_EXT_framebuffer_object`、1D/3D FBO、非定长 RBO 格式映射与 Release 去 `glTexStorage2D` 冗余 `glGetError`（附 `framebuffer_shuffle_test`） |
| `gl,egl: eliminate redundant synchronous GLES queries, forward EGL_KHR_create_context_no_error, and gate glBufferStorage` | 缓存着色器/程序/常量上限与每上下文 `gl_state_s` 像素存储镜像（附 `pixel_size_test`）、Release 跳过无用 `glGetError()` 排空、按后端能力透传 `EGL_KHR_create_context_no_error` 与门控 `GL_ARB_buffer_storage` → `GL_EXT_buffer_storage` |
| `build: remove perfetto submodule and add native Bazel targets with portable TLS linking` | 移除嵌套 perfetto，接入 Bzlmod 产出 Linux/Android `libmobileglues.so`（隐藏 EGL/便携动态 TLS/Android 16 KB 对齐）、宿主 `glslangValidator` 与 4 项无 GPU 单测 |

### `3rdparty/gfxstream`

| 主题分组 | 补丁提交与核心改动（共 11 项） |
|---|---|
| **Android 适配与 Vulkan 驱动** | • `build,common: scope Linux xcb dependency and add thread-safe Android env overrides`：限定 Linux xcb 依赖，Android 改用互斥保护的进程内环境变量覆盖表<br/>• `host/vulkan: support injected drivers, Vulkan 1.1 fallback, deferred AHB layouts, and Qualcomm struct I/O lowering`：支持注入外部 `libvulkan.so`、Vulkan 1.1 `vkQueueSubmit2` 降级、延迟 AHB 布局补全及 Qualcomm（`0x5143`）结构体接口展开 |
| **EGL 共享组、AHB 与着色器兼容** | • `host/egl: isolate host native share groups, support no-config/stencil-free configs, and report context failures`：按客体 `ShareGroup` 隔离宿主原生 EGL 共享组（解除 Adreno 32 上下文硬上限）与跨组 `EGLImage`/`EGLSyncKHR` 互操作（附 `share_group_test`）<br/>• `host/gl: share Android AHB across GL/Vulkan and back non-blob B8G8R8A8 with RGBA8 AHB`：打通 GL/Vulkan 零拷贝 AHB 共享；内部 `ColorBuffer::import` 显式透传 `acquireFenceFd`；非 blob `B8G8R8A8`/`B8G8R8X8` 改由标准 NDK `R8G8B8A8_UNORM` AHB 支撑命中 HWC Tier 1 直扫<br/>• `gl: preprocess GLSL via Mesa glcpp, fix Adreno struct varyings, enable NativeTextureDecompression, and harden GLES validation`：接入 `@mesa//:mesa_glcpp_standalone` 做 `samplerExternalOES` 改写与 Adreno 结构体 varying 降级（附 2 项单测），修复 ETC2/ASTC 元数据并开启硬件压缩纹理直通<br/>• `host/gl: pool RGBA8 AHBs and use async native fences for external YUV AHB import`：`NativeGlBlitter` 6 槽 RGBA8 AHB 复用池与外部 YUV 导入异步 `EGL_ANDROID_native_fence_sync` 释放围栏（带活跃视频槽位复用单次 native fence + 单次 `glFlush()`） |
| **ASG 共享环与显式同步** | • `virtgpu,gles: lock frontend state, preserve AHB refs, and enable async buffer updates`：`VirtioGpuFrontend` `mStateMutex` 锁外销毁、异步 `glBufferData` 与 AHB 引用平衡<br/>• `asg: enable GLES virtio-gpu-asg with 2 MiB rings, bounded spin, Type-1 batching, lock-free pings, and eventfd wakeup`：启用 GLES ASG、2 MiB/256 KiB 环与 Type-1 批量消费、`shared_lock` + `mActivePings` 无锁通知与 RingBlob 生命周期保护、200/500 µs（唤醒延至 600 µs）纯用户态自旋及持久 `eventfd` 唤醒（Dekker `SEQ_CST` + Type-1 快路径，附 `ring_stream_sync_test`）<br/>• `sync,egl: export real kernel sync_file out-fences for GLES and Vulkan and fix EGL sync handling`：EGL 同步校验与异步销毁 `rcDestroySyncKHRAsync`、GLES/Vulkan 原生 `sync_file` Out-Fence 仅对 `EGL_SYNC_NATIVE_FENCE_ANDROID` 导出、进程内 `EGL_SYNC_FENCE_KHR` 保持轻路径并透传 `EGL_SYNC_FLUSH_COMMANDS_BIT_KHR` |
| **GLES 3.2 与热路径优化** | • `gles: upgrade GLES channel to 3.2, pass through native extensions, and bind GLESv2 locally`：端到端升级至 ES 3.2（33 项核心 + 23 项扩展入口）、透传 17 项原生扩展（含全部 11 项 `GL_EXT_disjoint_timer_query` `*EXT` 入口、状态跟踪与 `glUtilsParamSize`，修复 `wlroots`/`phoc` GLES2 启动崩溃）、通告 `EXT_unpack_subimage`/`OES_mapbuffer` 并以 `-Wl,-Bsymbolic-functions` 本地绑定 `libGLESv2_emulation.so`<br/>• `gles,egl: optimize draw/state hot paths, support GL_KHR_no_error, and add zero-copy AHB GL_EXT_buffer_storage`：VAO 位图、`HybridComponentManager`、`useProgram`/`BindTexture` 单锁与去冗余查询、透传 `GL_KHR_no_error` 及硬件一致性探针门控的零拷贝 AHB `GL_EXT_buffer_storage`（64 缓冲 / 256 MiB；探针复用 `GLDispatch`，附 `external_object_manager_test` 与 `gl_shared_group_test`） |

### `3rdparty/mesa`

| 提交 | 内容与原因（共 3 项） |
|---|---|
| `gfxstream/guest: disable VK_DRIVER_FILES modification for testing` | 沿用上游 `PATCH.0001`，避免客体加载器改写 `VK_DRIVER_FILES` |
| `gfxstream/vulkan,wsi,loader: enable Linux virtgpu Vulkan, DRM syncobj, dmabuf sync, and real sync_file out-fences` | 补齐 `CAPSET_GFXSTREAM_VULKAN` 硬校验、Wayland/X11 WSI 原生 `zwp_linux_dmabuf_v1` 与 `wp_linux_drm_syncobj_v1`、`DMA_BUF_IOCTL_SYNC` 一致性、外部 `SYNC_FD` 围栏同步重置门控、经 `vkGetFenceFdKHR` + `GFXSTREAM_ACQUIRE_SYNC(kShareableOut)` 导出真内核 `sync_file` 及设备销毁回收 |
| `gfxstream/asg: harden AddressSpaceStream Dekker sync, bounded userspace spin, Type-1 batching, and eventfd wakeup` | Dekker `SEQ_CST` 握手、500 µs 纯用户态自旋、小包写合批与 1 MiB 大包分块、`SEQ_CST` CAS 去重 ping 及 `VIRTGPU_WAIT_ASG_EVENT` 持久 `eventfd` 阻塞等待（客体 `ring_buffer` 统一复用 `gfxstream` 实现） |

### Arcane 构建

[Arcane 的 Bzlmod 模块](../../3rdparty/arcane/MODULE.bazel) 通过 `local_path_override` 接入。执行 `bazel build //app/arcane:ui_image` 时，主仓 transition 将 `@arcane//backend/frontend:dist_source` 切向 `//app/arcane:ui_dist`（由 `tools/webview-compat` 对 `@arcane//backend/frontend:raw_dist` 执行 Chromium 74+ 离线后处理）再嵌入 `@arcane//backend/cmd:arcane`。

| 所有者 | 构建职责 |
|---|---|
| Arcane 前端 | 从 `package.json` 选择 pnpm，按执行平台和锁文件准备离线依赖，在独立目录构建纯净 SvelteKit `raw_dist`（沙盒白名单仅传入 `en`/`zh-CN`/`zh-TW` 三份翻译），并经 `dist_source` `label_flag` 接收外部后处理后的静态目录 stage 为 `backend/frontend/dist` 供 Go `embedsrcs` 嵌入。 |
| `tools/webview-compat` | 独立离线处理任意 SvelteKit `dist`（Tailwind v4 CSS 降级、Chromium 74 ESM 校验、polyfill/主题色 IIFE 与能力探测加载器），零侵入 Arcane 源码。 |
| Arcane 后端 | Gazelle 按 `go.work` 解析三个 Go 模块。单独的依赖图保留上游 Docker 依赖和 quic-go 替换，复用统一 Go 工具链与 Protobuf。每个包由 `rules_go` 独立编译，链接时写入版本与修订号。 |
| 主仓 | [app/arcane](../../app/arcane/BUILD.bazel) 选择 Linux ARM64 优化配置、接入 `webview_compat_dist`（传入 `theme_style_id = "arcane-app-theme"`），组装 OCI 目录、证书、环境变量和入口。Debug 和 Release 共用同一镜像。 |

### 升级 Docker Engine 系列与 Arcane

1. 在 `moby` 以新 `docker-v*` tag 重放补丁，再按新 `moby/go.mod` 要求的版本分别重放 `buildkit`、`platforms` 与 `sys` 补丁。
2. 在各 Go 子模块分别验证 `GOOS=linux` 与 `GOOS=android GOARCH=arm64 CGO_ENABLED=1` 双平台编译。
3. 按需更新仓库根 `go.mod` / `go.sum`（因 `.pb.go` 仅在 Bazel 输出树生成且 `tests/hosted/*/overlay/*.go` 为叠加源码，禁止在仓库根裸跑 `go mod tidy`），运行统一质量门与设备验收；旧分支头推成 `archive/*` tag 后同提交更新主仓子模块指针与锁文件。
