# 上游子模块分支与补丁维护

[文档目录](../README.md) · [第三方依赖](third-party.md) · [asl 执行平台](../subsystems/kernel/asl-platform.md) · [容器引擎](../subsystems/engine/overview.md) · [术语表](../guide/glossary.md)

**`3rdparty/` 中 8 个组织 fork 子模块统一维护 `rosetta` 工作分支，树内仅保留无法在树外实现的最小接入点。** 通用工作流、英文提交风格与 `archive/*` 归档规则见 [3rdparty/AGENTS.md](../../3rdparty/AGENTS.md)。

```mermaid
flowchart TB
    U["1. 选定上游固定基线（tag 或合并点）"] --> P["2. 按正交主题重放最小树内补丁"]
    P --> D["3. 审计差异并验证 Linux / Android 双平台编译"]
    D --> T["4. 运行统一质量门与真机基线零回退验收"]
```

---

## 当前分支基线总览

| 子模块 | 上游基线 | 补丁数 | 树内补丁核心范围 |
|---|---|---:|---|
| `3rdparty/gvisor` | `6ef94a750`（`release-20261214.0` `go` 合并点） | 18 | 宿主兼容、cpuid、binfmt、overlay、hostinet、进程名/优先级、UDS/tmpfs/eventfd 零拷贝、动态 sysfs/uevent、`RawSockAddr`、release 覆写、受限窗口 ASLR、非零偏移 EROFS、4 KiB / 16 KiB 双页兼容与 `sendmsg` 标志兼容 |
| `3rdparty/moby` | `d47b472234`（`docker-v29.10.1` + 26，containerd `2.4.x`） | 6 | App UID、嵌入式 containerd/BuildKit/checkpoint、合并 FS、netstack/DNS、进程/统计与标签转发 |
| `3rdparty/buildkit` | `44bd8481a`（`v0.35.1` + 12） | 2 | 无宿主 mount 分层快照/导出（`SnapshotFS`）与 Android 平台/资源采样适配 |
| `3rdparty/platforms` | `v1.0.0-rc.5`（`94edf53`） | 1 | Android 默认容器 OS 为 `linux` |
| `3rdparty/sys` | `mount/v0.3.5`（`8d586cf`） | 1 | Android 禁用 `mount(2)`/`umount2(2)` 防 seccomp 终止 |
| `3rdparty/mobileglues` | MobileGlues `2.0.1`（`e341beb`） | 6 | 隐藏 EGL/GLX 桩、GLSL 兼容与 32 MiB 缓存、FBO/RBO 补全、热路径/`buffer_storage` 与原生 Bzlmod |
| `3rdparty/gfxstream` | `google/gfxstream`（`d13e5bf9`） | 12 | Vulkan 驱动注入与 API 保真、Android `DmaBuf`/AHB、EGL 共享组隔离、Mesa `glcpp`、2 MiB ASG、`sync_file` Out-Fence 与 GLES 3.2 热路径 |
| `3rdparty/mesa` | `mesa/mesa`（`a5976c17`） | 5 | 测试开关、Linux virtgpu Vulkan/WSI/syncobj/`sync_file`、ASG Dekker 同步、`VK_EXT_map_memory_placed` 与非 PCI DRM 节点 WSI 匹配 |

---

## gVisor 补丁系列

文件系统（[decorfs](../subsystems/decorfs/internals.md)）与执行平台（[asl 执行平台](../subsystems/kernel/asl-platform.md)）全部留在树外，`pkg/sentry/fsimpl/gofer` 保持上游零定制。

| 提交 | 内容摘要 | 为什么必须在树内 |
|---|---|---|
| `hostcompat: add Android/Linux host syscall compatibility` | 新增 `pkg/hostcompat` 封装 `statx`/`preadv2`/`pwritev2`/`membarrier`/`mmap_min_addr` 回退，见 [hostcompat](../subsystems/kernel/hostcompat.md) | 树内与树外 `fsimpl/decorfs` 共用统一兼容层 |
| `cpuid: read host auxv and cpuinfo on Android` | Android 下读取 auxv/cpuinfo 向 guest 暴露 HWCAP | 上游按 `GOOS != linux` 早退 |
| `mm: only advertise [vsyscall] in maps and smaps on amd64` | arm64 不输出 `[vsyscall]` | 对齐 Linux 行为 |
| `loader: add a kernel-scoped binary format handler` | Kernel 级 binfmt 接缝与空 `/proc/sys/fs/binfmt_misc` | binfmt 实现在树外，子命名空间 proc 依赖底层目录 |
| `tcpip: let stacks opt out of the saved dangling endpoint set` | `stack.Options.ExcludeFromSave` 排除非保存栈的关闭端点 | `tcpip` 包全局状态，树外[网关](../subsystems/kernel/network.md)无法操作 |
| `ipv6: handle received address unreachable and prohibited errors` | ICMPv6 代码 3/1 交传输层按不可达上报 | 网关借此向容器转告宿主 `EHOSTUNREACH`/`EACCES` |
| `overlay: support OCI whiteouts and dentry caching` | 支持 `.wh.X` 与 4,096 项有界 LRU dentry 缓存 | App UID 无法建 0:0 字符设备，多层查找需缓存 |
| `kernel: expose optional address space process naming and priority notifications` | `ProcessNameObserver` / `ProcessPriorityObserver` 上报进程名与调度优先级 | 进程名与线程组状态在树内，宿主合批在树外 `platform/asl` |
| `unix: export host file descriptors and promote sealed tmpfs files on demand` | 按需将 tmpfs 提升为宿主 memfd 导出 `SCM_RIGHTS`（写封存回退 `MAP_PRIVATE`） | 支撑 Wayland 共享内存、`/dev/shm`、dma-buf 与 sync_file |
| `eventfd: poll imported host eventfds before blocking reads and writes` | 对外部导入宿主 eventfd 先 `NonBlockingPoll` 探测再读写 | 避免持 `efd.mu` 阻塞宿主线程或篡改对端 `O_NONBLOCK` |
| `sysfs/netlink: support dynamic sysfs files, subtrees, and NETLINK_KOBJECT_UEVENT multicast` | `fsimpl/sys` 动态回调与 `DynamicDirProvider`；放行 `NETLINK_KOBJECT_UEVENT` 组播 | 支撑树外 `virtgpu`/`vinput`/USB 实时暴露 sysfs 与热插拔 uevent |
| `hostinet: support pluggable interface queries, address rewriting, outbound socket binding, and restricted /proc/net` | `InterfaceProvider`、`AddrRewriter`、`SocketBinder` 与 `AF_INET6` 回退 | Android SELinux 拦截 `NETLINK_ROUTE`/`/proc/net/*`，且需 `android_setsocknetwork` |
| `abi/linux: add RawSockAddr for out-of-tree socket families` | 新增 `RawSockAddr` 通用包装 | `linux.SockAddr` 含未导出标记方法，树外蓝牙协议族需该接缝 |
| `kernel/version: allow early-boot override of Linux release string` | 新增 `SetRelease` 覆写内核 `release` 字符串 | `uname` 与 procfs 读未导出变量 `release`，树外注入 `4.19.0-gvisor-standard-ASL` |
| `arch/arm64: clamp mmap and PIE randomization on constrained address windows` | 受限地址窗口与 `RLIMIT_STACK=infinity` 下连续钳位 `NewMmapLayout` / `PIELoadAddress` 随机范围 | 依赖 `package arch` 私有全局参数，无树外钩子 |
| `erofs: support non-zero image offset and size` | `OpenImageRange`、`ioff`/`isize` 挂载与跨偏移恢复，直映 APK 内 16 KiB 对齐 EROFS 载荷，见[运行期资产](../subsystems/kernel/assets-and-rootfs.md) | 树内 `pkg/erofs` 与 `fsimpl/erofs` 挂载实现，消除 Android AppFuse 依赖 |
| `hostarch,pgalloc,mm: decouple 4 KiB guest pages from 16 KiB host kernels` | 解耦客体 4 KiB 与宿主页大小（`HostPageSize`、`pgalloc` 相位分配与 `subreleased16k`、`mm` 同余选址/48 MiB `PhaseCache`/`ProtectIfMappedAddressSpace`、`[vvar+vdso]` 合并），完整设计见[子页虚拟化 Layer 1](../subsystems/execution/subpage-virtualization.md#layer-1-sentry-与-gvisor-双页兼容) | `hostarch.PageSize` 在多包 `init` 读取，页分配/VMA/CoW/vDSO 全在树内 |
| `syscalls/linux: ignore receive-only MSG_CMSG_CLOEXEC in SendMsg and SendMMsg` | `SendMsg` / `SendMMsg` 校验前剥离仅接收标志 `MSG_CMSG_CLOEXEC`（对齐 Linux 内核忽略语义，防 `hostinet`/`plugin` 拒收），修通 Firefox 内置 `wayland-proxy` 原生启动 | 系统调用标志白名单在树内 `pkg/sentry/syscalls/linux/sys_socket.go` |

### 升级 gVisor

1. 在子模块定位目标 release 在 `go` 分支的首个合并点并建分支，按序 cherry-pick 全部补丁。
2. 同步 `tools/stateify` 版本与 `bazel/overlays/remote_deps.MODULE.bazel` 中的 `@gvisor_upstream_tests` 提交。
3. 运行 `bazel test --build_tests_only //...`、`//app:rosetta_{debug,android_test}` 及完整设备 baseline，经 `upstream-compare` 确认零回退；旧分支头打 `archive/*` tag 后同提交更新主仓指针。

---

## Docker Engine 系列补丁

Go 的 `android` 目标同时匹配 `_linux.go`，因此补丁给被替换文件加 `!android` 约束，Android 适配置于 `_android.go`，保持 Linux 上游行为不变。

### `3rdparty/moby`

| 提交 | 内容与原因 |
|---|---|
| `daemon: use the app identity and Linux container platform on Android` | `rootids.Pair` 返回 App UID/GID，固定 `platform.OS` 为 `linux` |
| `daemon: embed containerd runtime, buildkit executor, and checkpoint support on android` | 嵌入 containerd、BuildKit 与 checkpoint，禁用宿主 `mount`/`runc`/`os/exec`（避开 Android 10 `pidfd_open` seccomp） |
| `daemon: access merged container filesystems through embedder on android` | 经 `snapshotter.SetContainerFS` 让导出/`Changes`/`docker cp` 访问合并文件系统（运行中容器直走 Sentry RPC） |
| `libnetwork: run container networks through the embedder on android` | 接入 Sentry netstack、禁用 netlink 并经 `DialHost` 透传多网络路由与上游 DNS |
| `daemon: report container processes, stats, and cgroup capabilities on android` | `ContainerTop`、基于 `CLOCK_MONOTONIC` 的统计与 `CgroupUnified` 走运行时数据，避开 SELinux 拦截的 `/proc/stat` 与 `/sys/fs/cgroup` |
| `daemon: allow android embedders to forward container labels to OCI annotations` | `SetAnnotationLabelFilter` 按 `dev.asl.*` 前缀转发容器标签至 OCI annotations |

### `3rdparty/buildkit`、`platforms` 与 `sys`

| 子模块 | 补丁主题 | 内容与原因 |
|---|---|---|
| `buildkit`（2） | 分层快照与平台适配 | 无宿主 mount 的 `asl` differ / `SnapshotFS` 快照导出；返回注册平台、禁用 Linux `proxyprovider` 与空资源采样 |
| `platforms`（1） | 默认 OS | `android` 下默认容器 OS 为 `linux` |
| `sys`（1） | 禁用宿主挂载 | `android` 下禁用 `mount(2)`/`umount2(2)` 防 seccomp 终止 |

### 升级 Docker Engine 系列

1. 在 `moby` 基于新 `docker-v*` tag 重放补丁，再按 `moby/go.mod` 要求依次重放 `buildkit`、`platforms` 与 `sys`。
2. 在各 Go 子模块验证 `GOOS=linux` 与 `GOOS=android GOARCH=arm64 CGO_ENABLED=1` 双平台编译。
3. 按需更新根 `go.mod`/`go.sum`（因 `.pb.go` 仅存于 Bazel 输出树，禁止裸跑 `go mod tidy`），通过质量门与设备验收后更新主仓指针。

---

## 图形栈子模块补丁

### `3rdparty/mobileglues`

| 提交（共 6 项） | 内容与原因 |
|---|---|
| `egl,glx,init: isolate hidden EGL dispatch...` | `-DMG_NO_PUBLIC_EGL` 隐藏 EGL 分派、`$ORIGIN` 配置、GLX 1.0–1.4 桩（零 `LD_PRELOAD`）与 EGL 1.5 属性兼容 |
| `glsl,shader: support GL_OES_EGL_image...` | `GL_OES_EGL_image` 惰性失效、旧版 GLSL 降级与 Qt6 `qsb` 标识符恢复 |
| `config,glsl/cache: enable 32 MiB persistent GLSL cache...` | `$XDG_CACHE_HOME/mobileglues` 32 MiB 持久化着色器缓存与进程隔离临时文件 |
| `gl: support GL_EXT_framebuffer_object...` | 默认帧缓冲 `GL_BACK`、`glDepthRange`、17 项 `EXT_framebuffer_object`、1D/3D FBO 与非定长 RBO |
| `gl,egl: eliminate redundant synchronous GLES queries...` | 缓存每上下文像素存储镜像、Release 去冗余 `glGetError()`、透传 `EGL_KHR_create_context_no_error` 与门控 `glBufferStorage` |
| `build: remove perfetto submodule and add native Bazel targets...` | 接入原生 Bzlmod 产出 Linux/Android `libmobileglues.so`（16 KiB 对齐）、`glslangValidator` 与无 GPU 单测 |

### `3rdparty/gfxstream`

| 提交（共 12 项） | 内容与原因 |
|---|---|
| `build,common: scope Linux xcb dependency...` | 限定 Linux xcb，Android 改用线程安全进程内环境覆盖表 |
| `host/vulkan: support injected drivers, Vulkan 1.1 fallback...` | 支持外部 `libvulkan.so` 注入、Vulkan 1.1 `vkQueueSubmit2` 降级、延迟 AHB 布局与 Qualcomm 结构体接口展开 |
| `host/egl: isolate host native share groups...` | 按客体 `ShareGroup` 隔离宿主 EGL 共享组（解除 Adreno 32 上下文上限），保留跨组 `EGLImage`/`EGLSyncKHR` |
| `host/gl: share Android AHB across GL/Vulkan...` | GL/Vulkan 零拷贝 AHB 共享与 `acquireFenceFd`；`B8G8R8A8`/`X8` 由 `R8G8B8A8_UNORM` AHB 支撑命中 Tier 1 直扫 |
| `gl: preprocess GLSL via Mesa glcpp...` | `@mesa//:mesa_glcpp_standalone` 预处理、Adreno varying 降级与硬件压缩纹理直通 |
| `virtgpu,gles: lock frontend state...` | `VirtioGpuFrontend` 锁外销毁、异步 `glBufferData` 与 AHB 引用计数平衡 |
| `asg: enable GLES virtio-gpu-asg...` | 2 MiB ASG 环、Type-1 合批、无锁 ping、有界自旋与持久 `eventfd` 唤醒 |
| `sync,egl: export real kernel sync_file out-fences...` | 异步销毁 sync；仅对 `EGL_SYNC_NATIVE_FENCE_ANDROID` 导出真内核 `sync_file` Out-Fence |
| `host/gl: pool RGBA8 AHBs...` | `NativeGlBlitter` 6 槽 RGBA8 AHB 复用池与外部 YUV 导入异步围栏 |
| `gles: upgrade GLES channel to 3.2...` | 升级 ES 3.2、透传 17 项原生扩展（含 `EXT_disjoint_timer_query` 与 `OES_mapbuffer`）及 `-Wl,-Bsymbolic-functions` 本地绑定 |
| `gles,egl: optimize draw/state hot paths...` | VAO 位图、`HybridComponentManager`、透传 `GL_KHR_no_error` 与零拷贝 AHB `GL_EXT_buffer_storage` |
| `host/vulkan: preserve injected ICD apiVersion...` | 旧系统 Vulkan 加载器保留注入 ICD `apiVersion`、`pApplicationInfo == nullptr` 合成与 Android `{AndroidAHB, DmaBuf}` 零拷贝 |

### `3rdparty/mesa`

| 提交（共 5 项） | 内容与原因 |
|---|---|
| `gfxstream/guest: disable VK_DRIVER_FILES modification for testing` | 避免客体加载器改写 `VK_DRIVER_FILES` |
| `gfxstream/vulkan,wsi,loader: enable Linux virtgpu Vulkan...` | 泛化 capset 校验、`virtio_gpu→zink` 映射、禁用 glibc `initial-exec` TLS、WSI `dmabuf`/`drm-syncobj` 与真内核 `sync_file` Out-Fence |
| `gfxstream/asg: harden AddressSpaceStream Dekker sync...` | Dekker `SEQ_CST` 握手、有界自旋、小包合批/1 MiB 分块与 `VIRTGPU_WAIT_ASG_EVENT` |
| `gfxstream/guest: implement VK_EXT_map_memory_placed...` | `deferredMapping` 下支持 `VK_EXT_map_memory_placed`（含 `memoryUnmapReserve`），支撑 Wine 11 WoW64 32 位地址映射 |
| `gfxstream/guest/vulkan: match non-PCI virtio-gpu DRM nodes...` | `LINUX_GUEST_BUILD` 下按字符设备主/次设备号匹配 `wsi_device.drm_info`，修通非 PCI virtio-gpu 的 X11 DRI3 Vulkan WSI 呈现 |
