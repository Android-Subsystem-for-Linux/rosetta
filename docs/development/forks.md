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
| `3rdparty/gvisor` | `release-20261207.0-1057-g6ef94a750`（`go` 合并点 `6ef94a750`，上游 `release-20261214.0` 快照 `f1cf95c5`；子模块 gitdir 最新 tag 为 `release-20261207.2`，不含 `release-20261214.0` tag） | 17 | 宿主兼容、cpuid、binfmt、overlay、hostinet 扩展、进程名/优先级通知、UDS/tmpfs/eventfd 零拷贝、动态 sysfs（含 `DynamicDirProvider`）/uevent、`RawSockAddr`、内核 release 覆写、受限 ARM64 地址窗口 ASLR 钳位、EROFS 非零偏移区间挂载与 4 KiB / 16 KiB 宿主页双兼容（`hostarch` 双轨、`pgalloc` 相位对齐与 `subreleased16k`、`mm` 选址/`ProtectIfMapped`/不可变相位重对齐缓存、`vdso` 16 KiB 合并） |
| `3rdparty/moby` | `docker-v29.10.1-26-gd47b472234`（`d47b472234`；子模块 gitdir 最新 tag 为 `docker-v29.10.1`，不含 `docker-v29.10.2` tag；containerd `2.4.x`） | 6 | App UID/GID、Linux 平台、嵌入式 containerd/BuildKit/checkpoint、合并 FS、netstack/DNS、进程与单调统计、标签转发 |
| `3rdparty/buildkit` | `v0.35.1-12-g44bd8481a`（`44bd8481a`；子模块 gitdir 最新 tag 为 `v0.35.1`，不含 `v0.35.2` tag） | 2 | 无宿主 mount 分层快照/导出（含 `SnapshotFS` 缓存与非 root `Chown`）、Android 平台探测与资源采样适配 |
| `3rdparty/platforms` | `v1.0.0-rc.5`（`94edf53`） | 1 | Android 默认容器 OS 为 `linux` |
| `3rdparty/sys` | `mount/v0.3.5`（`8d586cf`） | 1 | Android 禁用 `mount(2)`/`umount2(2)` 防 seccomp 终止 |
| `3rdparty/mobileglues` | MobileGlues `2.0.1`（`e341beb`） | 6 | 隐藏 EGL/GLX 桩、GLSL/SPIRV-Cross 兼容、32 MiB GLSL 缓存、FBO/RBO 补全、热路径/`no_error`/`buffer_storage` 与原生 Bzlmod 构建 |
| `3rdparty/gfxstream` | `google/gfxstream`（`d13e5bf9`） | 12 | Android Vulkan/驱动注入与 API 版本保真、Android `DmaBuf` 零拷贝、EGL 共享组隔离、AHB/Mesa `glcpp`、2 MiB ASG 合批与 `eventfd`、真 `sync_file` Out-Fence、GLES 3.2 与热路径优化 |
| `3rdparty/mesa` | `mesa/mesa`（`a5976c17`） | 4 | 测试开关、Linux virtgpu Vulkan/WSI/DRM syncobj 与真 `sync_file` Out-Fence、ASG Dekker 同步与 `eventfd` 唤醒、客体 `VK_EXT_map_memory_placed` |

---

## gVisor 补丁系列

文件系统全部在树外 [decorfs](../subsystems/decorfs/internals.md#原生-vfs-实现与-exclusive-缓存)，执行平台全部在树外 `runtime/sentry/go/pkg/sentry/platform/asl`（见 [asl 执行平台](../subsystems/kernel/asl-platform.md)），`pkg/sentry/fsimpl/gofer` 保持上游零定制。

| 提交 | 内容 | 为什么在树内 |
|---|---|---|
| `hostcompat: add Android/Linux host syscall compatibility` | 新增 `pkg/hostcompat`，统一处理 `statx`/`preadv2`/`pwritev2`/`membarrier`/`mmap_min_addr` 的 Android 许可与回退；树内仅替换包前缀。 | 树外 `fsimpl/decorfs` 与树内调用点共用（中立宿主 `framework/decorfs` 保持零 gVisor 依赖），见 [hostcompat](../subsystems/kernel/hostcompat.md)。 |
| `cpuid: read host auxv and cpuinfo on Android` | Android 读取 auxv 与 cpuinfo，向 guest 暴露 HWCAP（`/proc/self/auxv` 需可转储，见 [Employee 启动](../subsystems/process/lifecycle.md#启动)）。 | 上游按 `GOOS != linux` 早退。 |
| `mm: only advertise [vsyscall] in maps and smaps on amd64` | arm64 不输出 `[vsyscall]`。 | 与 Linux 行为对齐。 |
| `loader: add a kernel-scoped binary format handler` | Kernel 级 binfmt 接缝；procfs 提供空目录 `/proc/sys/fs/binfmt_misc`。 | binfmt 实现在树外；子用户命名空间挂 proc 依赖底层目录可见性。 |
| `tcpip: let stacks opt out of the saved dangling endpoint set` | 新增 `stack.Options.ExcludeFromSave`，排除不随内核保存的栈关闭的 TCP 端点。 | 该集合为 `tcpip` 包全局状态，树外 [NAT 网关](../subsystems/kernel/network.md#资源与生命周期)无法自行排除。 |
| `ipv6: handle received address unreachable and prohibited errors` | 将 ICMPv6 代码 3/1 交传输层按主机不可达报告，对齐 ICMPv4。 | 网关借此向容器转告 Android 的 `EHOSTUNREACH`/`EACCES`。 |
| `overlay: support OCI whiteouts and dentry caching` | 支持 `OCIWhiteouts`（`.wh.X`，跳过最底层探查）与 `MaxCachedDentries`（4096 项有界 LRU 缓存）。 | App UID 不能建 0:0 字符设备；多层镜像路径查找随层数放大。 |
| `kernel: expose optional address space process naming and priority notifications` | 可选 `ProcessNameObserver` 与 `ProcessPriorityObserver` 在创建、继承调度类、exec、改名/改 nice 与退出时上报进程名与 `(groupID, scheduler, niceness)`。 | 进程名、调度属性与线程组状态在树内；宿主命名与降权合批在树外 `platform/asl` 实现。 |
| `unix: export host file descriptors and promote sealed tmpfs files on demand` | 经 `HostRightsExporter` 与 `RightsPreparer` 在锁外按需将 tmpfs 提升为宿主 memfd（仅真 `memfd_create` 同步 seal），保留 `EWOULDBLOCK` 重试的 `Control.Rights`；`MmapCachedFile` 优先 `MAP_SHARED`，写封存 `EPERM` 时回退 `MAP_PRIVATE` 并禁止 `mprotect`。 | 通过 `SCM_RIGHTS` 导出 Wayland 共享内存、`/dev/shm`、dma-buf 与同步文件；未导出 tmpfs 保持原路径。 |
| `eventfd: poll imported host eventfds before blocking reads and writes` | 对外部导入的宿主 eventfd（`!sentryOwnedHostfd`）在读写前以 `fdnotifier.NonBlockingPoll` 探测就绪，未就绪返回 `ErrWouldBlock`。 | 避免持 `efd.mu` 阻塞宿主线程，且不篡改共享对端（如 PulseAudio `srbchannel`）的 `O_NONBLOCK`。 |
| `sysfs/netlink: support dynamic sysfs files, subtrees, and NETLINK_KOBJECT_UEVENT multicast` | 为 `fsimpl/sys` 新增 `CustomDir`/`CustomSysfs` 只读 `Dynamic` 回调与 `DynamicDirProvider`（`EntryValid`/`Lookup`/`List`、`CustomDir.DynamicProvider`、`CustomSysfs.DevCharProvider`，按条目代际失效动态目录/文件/符号链接子树）；在 `socket/netlink` 放行 `NETLINK_KOBJECT_UEVENT` 组 1/2 组播订阅并导出 `BroadcastMulticast`。 | 支撑树外 `virtgpu`/`vinput`/USB 实时暴露 `/sys/class/drm/card0-DSI-1/*`、`/sys/devices/platform/asl-usb` 与 `/sys/dev/char/189:*` 并向 `libudev` 投递热插拔 uevent。 |
| `hostinet: support pluggable interface queries, address rewriting, outbound socket binding, and restricted /proc/net` | 为 `hostinet.Stack` 新增 `InterfaceProvider`、`AddrRewriter` 与 `SocketBinder`（配 `Socket.boundNet` 原子缓存），以及 `/proc/net/if_inet6` 受阻时的 `AF_INET6` 探测回退。 | Android App UID 受 SELinux 限制无法使用 `NETLINK_ROUTE` 与 `/proc/net/*`，且多网络路由须对宿主 socket 调用 `android_setsocknetwork`。 |
| `abi/linux: add RawSockAddr for out-of-tree socket families` | 在 `pkg/abi/linux/socket.go` 新增 `RawSockAddr` / `NewRawSockAddr` 通用包装；蓝牙 UAPI 常量全部保留在树外 `extensions/bluetooth/`。 | `linux.SockAddr` 含未导出标记方法，树外协议族需该接缝序列化自定义 `sockaddr`。 |
| `kernel/version: allow early-boot override of Linux release string` | 在 `pkg/sentry/kernel/version` 新增 `SetRelease`（校验非空、长度 `<= linux.UTSLen` 且不含 `\x00`/`\r`/`\n`），允许启动早期覆写内核 `release` 字符串。 | `uname(2)` 与 procfs（`/proc/version`、`/proc/cmdline`、`/proc/sys/kernel/osrelease`）统一读取未导出包变量 `release`，树外 `boot` 需该接缝注入 `4.19.0-gvisor-standard-ASL`。 |
| `arch/arm64: clamp mmap and PIE randomization on constrained address windows` | 在 `pkg/sentry/arch/arch_arm64.go` 消除受限地址窗口与 `RLIMIT_STACK=infinity` 下 `NewMmapLayout` 的无符号下溢与边界 panic，将受限窗口的 `maxRand` 连续钳位、并将 `PIELoadAddress` 回退随机范围钳位至上游 `minMmapRand64`（1 GiB）及可用区上界内，同时保护 `mmapRand(0)`；常规栈限下满窗 VA39/VA48/VA52 行为不变。 | `NewMmapLayout` 与 `PIELoadAddress` 依赖 `package arch` 私有全局参数且无树外 `Platform` 钩子。 |
| `erofs: support non-zero image offset and size` | 在 `pkg/erofs` 新增 `state:"nosave"` 的 `baseOff`、`BaseOffset()` 与 `OpenImageRange(src, off, size)`（校验页对齐与区间边界，`OpenImage` 委托 `0, 0`，零 `*_state_autogen.go` 改动）；在 `fsimpl/erofs` 新增 `ioff`/`isize` 挂载选项（`ifd` 解析后立即由 cleanup 托管关闭）、修正 `useReadForIO` `hostfd.Preadv2` 偏移，并在包内新增 `ImageRange` / `WithRestoreImageRanges`（`afterLoad` 关闭异常 FD 并经 `fstatfs` 重算 `useReadForIO`，零 `vfs/context.go` 改动）；同步在 `ptrace`/`systrap` `subprocess.go` 的 `SYS_MMAP` 路径叠加 `BaseOffset()`。 | `Image` 与 `fsimpl/erofs` 为树内只读挂载实现，需直接映射 APK / Split 内 16 KiB 对齐的 `lib/arm64-v8a/libasl.erofs.*.so` 载荷区间并支持跨偏移 checkpoint/restore，彻底消除 Android AppFuse 死锁风险。 |
| `hostarch,pgalloc,mm: decouple 4 KiB guest pages from 16 KiB host kernels` | 在 `pkg/hostarch` 锁定 ARM64 客体 `PageSize=4096` 并新增运行时 `HostPageSize`（放行 `4096`/`16384`/`65536`）；在 `pkg/sentry/pgalloc`（含新文件 `hostpage.go`）新增 `AllocOpts.{Align,Phase}`（由 `mm`/`fsutil`/`tmpfs`/`erofs` 透传）、`subreleased16k` 宿主页空洞归并回收与跨页大小 `LoadFrom` 对账、宿主页对齐的 `mincore`/`MADV_POPULATE_WRITE` 与 `MemoryFile.PhaseCache`；在 `pkg/sentry/{arch,mm,platform,memmap,fsimpl/{erofs,tmpfs}}` 实现 16 KiB 对齐 ASLR/`MapStack`/栈 CoW、同余选址与匿名 `MRemapMayMove` 保相位、可选 `ProtectIfMappedAddressSpace` 降权与提权 `mapASLocked`，以及面向 EROFS 与 `F_SEAL_WRITE\|F_SEAL_SHRINK` memfd 的 48 MiB LRU 共享不可变相位重对齐缓存（`mm/phase_cache.go`，注册 `EvictableMemoryUser`）；在 `pkg/erofs`、`pkg/sentry/hostmm` 与 `pkg/sentry/loader/vdso.go` 按 `HostPageSize` 对齐偏移校验、`IMAWorkAroundForMemFile` 与连续 `[vvar+vdso]` 分配。 | `hostarch.PageSize` 在多包 `init` 期即被读取，而页分配、VMA/PMA 选址、CoW、`mprotect`/`fork` 降权与 vDSO 装载全在 gVisor 树内完成，无法仅靠树外平台解决。 |

### 升级 gVisor

1. 在子模块找到目标 release 在 `go` 分支上的首个合并点并新建分支，按序 cherry-pick 全部补丁。
2. 更新 `tools/stateify` 的 gVisor 版本与 `bazel/overlays/remote_deps.MODULE.bazel` 中的 `gvisor_upstream.tests` 提交；执行 `upstream` 时由 Bazel 直接交叉编译测试件与冻结策略。
3. 运行 `bazel test --build_tests_only //...`、`bazel build //app:rosetta_debug //app:rosetta_android_test` 及完整设备 baseline，经 `upstream-compare` 确认零回退；旧分支头打 `archive/*` tag 后同提交更新主仓指针。

---

## Docker Engine 系列补丁

Android App 无 root、不能 `chown`/`mount` 或拉起 shim 进程，且 Android seccomp 遇到 `mount(2)`/`umount2(2)` 会直接终止进程。Go 的 `android` 目标会同时匹配 `_linux.go`，因此补丁给被替换的 Linux 文件加上 `!android` 约束，Android 实现放在 `_android.go` 中，保持 Linux 上游行为不变。

### `3rdparty/moby`

| 提交 | 内容与原因 |
|---|---|
| `daemon: use the app identity and Linux container platform on Android` | `rootids.Pair` 返回 App UID/GID，套接字权限 `0660`；`platform.OS` 固定将 `linux` 作为镜像与容器平台。 |
| `daemon: embed containerd runtime, buildkit executor, and checkpoint support on android` | 嵌入 containerd、BuildKit 与 checkpoint；Android 无 `mount(2)` 时创建 `--ipc=shareable` 宿主 `shm` 目录；禁用宿主 `mount`/`runc`/`docker-init` 与 `os/exec`（避开 Android 10 `pidfd_open` seccomp）；隔离刷新 checkpoint GC 根。 |
| `daemon: access merged container filesystems through embedder on android` | 经 `snapshotter.SetContainerFS` 让用户解析、导出、`Changes`、卷初始化与 `docker cp` 通过嵌入方访问合并文件系统，运行中容器直走 Sentry RPC。 |
| `libnetwork: run container networks through the embedder on android` | 经 `SetDrivers` 与 `osl.SetNetwork` 接入 Sentry netstack；禁用 netlink 防 SELinux 拒接后 GC finalizer 误关复用 FD；新增 `NetworkNamespace.DialHost` 透传容器网络绑定与上游 DNS 拨号。 |
| `daemon: report container processes, stats, and cgroup capabilities on android` | `ContainerTop`、基于 `CLOCK_MONOTONIC` 的 CPU/内存统计与 `CgroupUnified: true` 走运行时数据，不执行宿主 `ps` 或读取被 SELinux 拦截的 `/proc/stat`、`/sys/fs/cgroup`。 |
| `daemon: allow android embedders to forward container labels to OCI annotations` | 新增 `SetAnnotationLabelFilter`，按前缀将容器标签转为 OCI annotations（显式 `HostConfig.Annotations` 优先）。 |

### `3rdparty/buildkit`、`platforms` 与 `sys`

| 子模块 | 补丁主题 | 内容与原因 |
|---|---|---|
| `buildkit`（2） | 分层快照与导出 | `android: access layered snapshots and export blobs through embedder without host mounts`：经嵌入 `asl` differ、文件操作与 `contenthash` `SnapshotFS`（复用 BoltDB 缓存与 `HandleChange`）绕开宿主 `mount`/`chown`，适配 `FROM scratch` 与非 root `EPERM`。 |
| `buildkit` | 平台探测、网络与资源采样 | `android: adapt archutil, network providers, and resource sampling for Android`：返回注册平台、禁用 Linux `proxyprovider` 并改用空资源采样，避开 `chroot`、`umount2` 与 SELinux。 |
| `platforms`（1） | 默认 OS | `Use linux as the default OS on android`（同步对齐 Android 平台单测预期）。 |
| `sys`（1） | 禁用宿主挂载 | `mount: do not call mount(2) or umount2(2) on android`：`Unmount`/`RecursiveUnmount` 返回 nil，`Mount` 返回 `EPERM`。 |

---

## 图形栈子模块补丁

### `3rdparty/mobileglues`

| 提交 | 内容与原因（共 6 项） |
|---|---|
| `egl,glx,init: isolate hidden EGL dispatch, lazy-init from $ORIGIN config, export GLX 1.0-1.4 stubs, and accept EGL 1.5 desktop attributes` | `-DMG_NO_PUBLIC_EGL` 隔离隐藏 EGL 分派与惰性初始化、`$ORIGIN` 读取配置、导出 GLX 1.0–1.4 桩（零 `LD_PRELOAD` 支撑 Qt6/KWin/GStreamer）与 EGL 1.5 属性兼容。 |
| `glsl,shader: support GL_OES_EGL_image, legacy GLSL lowering, SPIRV-Cross identifier recovery, and original shader source queries` | 单串 `glShaderSource`、`GL_OES_EGL_image` 惰性失效、GLSL `< 140` 降级、还原 Qt 6 `qsb` 标识符（附 `reserved_identifiers_test`）与原始着色器源码查询。 |
| `config,glsl/cache: enable 32 MiB persistent GLSL cache in writable XDG dir` | 分离只读配置与 `$XDG_CACHE_HOME/mobileglues` 32 MiB 持久化着色器缓存，补齐线程互斥、进程隔离临时文件与阶段键。 |
| `gl: support GL_EXT_framebuffer_object, 1D/3D FBO, default-framebuffer GL_BACK, glDepthRange, and unsized RBO formats` | 默认帧缓冲映射 `GL_BACK`、`glDepthRange`、17 项 `GL_EXT_framebuffer_object`、1D/3D FBO、非定长 RBO 格式映射与 Release 去冗余 `glGetError`（附 `framebuffer_shuffle_test`）。 |
| `gl,egl: eliminate redundant synchronous GLES queries, forward EGL_KHR_create_context_no_error, and gate glBufferStorage` | 缓存着色器/程序上限与每上下文像素存储镜像（附 `pixel_size_test`）、Release 跳过无用 `glGetError()`、透传 `EGL_KHR_create_context_no_error` 与门控 `GL_ARB_buffer_storage`。 |
| `build: remove perfetto submodule and add native Bazel targets with portable TLS linking` | 移除嵌套 perfetto，接入 Bzlmod 产出 Linux/Android `libmobileglues.so`（隐藏 EGL、便携动态 TLS、Android 16 KB 对齐）、宿主 `glslangValidator` 与 4 项无 GPU 单测。 |

### `3rdparty/gfxstream`

| 提交 | 内容与原因（共 12 项） |
|---|---|
| `build,common: scope Linux xcb dependency and add thread-safe Android env overrides` | 限定 Linux xcb 依赖，Android 改用互斥保护的进程内环境变量覆盖表。 |
| `host/vulkan: support injected drivers, Vulkan 1.1 fallback, deferred AHB layouts, and Qualcomm struct I/O lowering` | 支持注入外部 `libvulkan.so`、Vulkan 1.1 `vkQueueSubmit2` 降级、延迟 AHB 布局补全与 Qualcomm（`0x5143`）结构体接口展开。 |
| `host/egl: isolate host native share groups, support no-config/stencil-free configs, and report context failures` | 按客体 `ShareGroup` 隔离宿主原生 EGL 共享组（解除 Adreno 32 上下文上限），支持跨组 `EGLImage`/`EGLSyncKHR` 互操作（附 `share_group_test`）。 |
| `host/gl: share Android AHB across GL/Vulkan and back non-blob B8G8R8A8 with RGBA8 AHB` | 打通 GL/Vulkan 零拷贝 AHB 共享并透传 `acquireFenceFd`；非 blob `B8G8R8A8`/`B8G8R8X8` 由 NDK `R8G8B8A8_UNORM` AHB 支撑，命中 Tier 1 HWC 直扫。 |
| `gl: preprocess GLSL via Mesa glcpp, fix Adreno struct varyings, enable NativeTextureDecompression, and harden GLES validation` | 接入 `@mesa//:mesa_glcpp_standalone` 完成 `samplerExternalOES` 改写与 Adreno 结构体 varying 降级（附 2 项单测），修复 ETC2/ASTC 元数据并启用硬件压缩纹理直通。 |
| `virtgpu,gles: lock frontend state, preserve AHB refs, and enable async buffer updates` | `VirtioGpuFrontend` `mStateMutex` 锁外销毁、异步 `glBufferData` 与 AHB 引用计数平衡。 |
| `asg: enable GLES virtio-gpu-asg with 2 MiB rings, bounded spin, Type-1 batching, lock-free pings, and eventfd wakeup` | 启用 GLES ASG、2 MiB/256 KiB 环与 Type-1 批量消费、`shared_lock` + `mActivePings` 无锁通知、200/500 µs（唤醒延至 600 µs）有界自旋及持久 `eventfd` 唤醒（附 `ring_stream_sync_test`）。 |
| `sync,egl: export real kernel sync_file out-fences for GLES and Vulkan and fix EGL sync handling` | EGL 同步校验与异步销毁 `rcDestroySyncKHRAsync`；仅对 `EGL_SYNC_NATIVE_FENCE_ANDROID` 导出真内核 `sync_file` Out-Fence，进程内 `EGL_SYNC_FENCE_KHR` 保持轻路径。 |
| `host/gl: pool RGBA8 AHBs and use async native fences for external YUV AHB import` | `NativeGlBlitter` 6 槽 RGBA8 AHB 复用池与外部 YUV 导入异步 `EGL_ANDROID_native_fence_sync` 释放围栏（活跃视频槽复用单次 fence + `glFlush()`）。 |
| `gles: upgrade GLES channel to 3.2, pass through native extensions, and bind GLESv2 locally` | 端到端升级至 ES 3.2（33 核心 + 23 扩展入口），透传 17 项原生扩展（`GL2Encoder.h` 新增 18 个布尔标志，含 `drawElementsBaseVertex` `OES`/`EXT` 双标志与 11 项 `GL_EXT_disjoint_timer_query` `*EXT` 入口修复 `wlroots`/`phoc`），通告 `EXT_unpack_subimage`/`OES_mapbuffer` 并以 `-Wl,-Bsymbolic-functions` 本地绑定。 |
| `gles,egl: optimize draw/state hot paths, support GL_KHR_no_error, and add zero-copy AHB GL_EXT_buffer_storage` | VAO 位图、`HybridComponentManager`、单锁与去冗余查询、透传 `GL_KHR_no_error` 及硬件一致性探针门控的零拷贝 AHB `GL_EXT_buffer_storage`（64 缓冲 / 256 MiB，附 2 项单测）。 |
| `host/vulkan: preserve injected ICD apiVersion on older loaders, fix null pApplicationInfo, and allow Android DmaBuf zero-copy` | Android 10–12 系统 1.1 `libvulkan.so` 加载 1.3+ 注入 ICD 时保留物理设备 `apiVersion`；`on_vkCreateInstance` 在 `pApplicationInfo == nullptr` 时合成 1.1+ 信息并为其余 `on_vkGetPhysicalDevice*2` 补齐 core/`KHR` 空指针回退；Android 外部内存支持 `{AndroidAHB, DmaBuf}` 零拷贝。 |

### `3rdparty/mesa`

| 提交 | 内容与原因（共 4 项） |
|---|---|
| `gfxstream/guest: disable VK_DRIVER_FILES modification for testing` | 沿用上游 `PATCH.0001`，避免客体加载器改写 `VK_DRIVER_FILES`。 |
| `gfxstream/vulkan,wsi,loader: enable Linux virtgpu Vulkan, DRM syncobj, dmabuf sync, and real sync_file out-fences` | 将 `DrmVirtGpuDevice` capset 硬校验泛化至全部 `capset != kCapsetNone`、补齐 `src/loader/loader.c`（`HAVE_ZINK && !GALLIUM_VIRGL` 时将 `virtio_gpu` 映射为 `zink`）与 `src/util/u_thread.h`（AArch64 下禁用 glibc `initial-exec` TLS 模型）、Wayland/X11 WSI 原生 `dmabuf` 与 `drm-syncobj`、`DMA_BUF_IOCTL_SYNC`、外部 `SYNC_FD` 重置门控与真内核 `sync_file` Out-Fence 导出。 |
| `gfxstream/asg: harden AddressSpaceStream Dekker sync, bounded userspace spin, Type-1 batching, and eventfd wakeup` | Dekker `SEQ_CST` 握手、500 µs 有界自旋、小包写合批与 1 MiB 大包分块、`SEQ_CST` CAS 去重 ping 及 `VIRTGPU_WAIT_ASG_EVENT` 持久 `eventfd` 等待。 |
| `gfxstream/guest: implement VK_EXT_map_memory_placed for deferred mappings` | 在 `deferredMapping && !kParamCreateGuestHandle` 模式下通告并实现 `VK_EXT_map_memory_placed`（含 `memoryMapPlaced`、`memoryUnmapReserve` 与 `minPlacedMemoryMapAlignment`），复用 `MAP_FIXED` virtgpu blob 映射与 `PROT_NONE` 占位解除映射，支撑 Wine 11 WoW64 32 位地址空间映射。 |

### 升级 Docker Engine 系列

1. 在 `moby` 以新 `docker-v*` tag 重放补丁，再按新 `moby/go.mod` 要求的版本依次重放 `buildkit`、`platforms` 与 `sys` 补丁。
2. 在各 Go 子模块分别验证 `GOOS=linux` 与 `GOOS=android GOARCH=arm64 CGO_ENABLED=1` 双平台编译。
3. 按需更新仓库根 `go.mod` / `go.sum`（因 `.pb.go` 仅在 Bazel 输出树生成且 `tests/hosted/*/overlay/*.go` 为叠加源码，禁止在仓库根裸跑 `go mod tidy`），运行统一质量门与设备验收；旧分支头打 `archive/*` tag 后同提交更新主仓指针与锁文件。
