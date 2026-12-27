# 术语速查

[文档目录](../README.md) · [总体架构](../architecture/overview.md)

不必先记住所有缩写。下面按阅读场景解释常用词；具体参数和限制由右侧专题文档维护。

```mermaid
flowchart TB
    Program["guest：容器里的 Linux 程序"] --> Syscall["syscall：请求内核服务"]
    Program --> DBT["DBT（shim）：运行时翻译指令"]
    Syscall --> Sentry["Sentry：用户态 Linux 内核"]
    Sentry & DBT --> Host["host：承载运行的 Android 设备"]
```

## 运行程序与网络

| 术语 | 含义 | 继续阅读 |
|---|---|---|
| Rosetta / ASL | `ASL` 为组织及内部子系统、框架、契约与 guest 表面的统一名称；`Rosetta` 仅作旗舰 App 产品名、分发产物与宿主 WebUI 进程名（`rosetta-webui`） | [设计原则](../architecture/overview.md#设计原则) |
| guest / host | guest 是容器内运行的 Linux 程序及其视图；host 是承载它的 Android 系统 | [运行指南](running.md) |
| rootfs | 容器根目录内容（如 `/bin`、`lib`、`etc`），由设备目录或容器镜像层提供 | [运行期资产与 rootfs](../subsystems/kernel/assets-and-rootfs.md) |
| OCI bundle | 宿主机上的容器启动配置目录，核心文件 `config.json` 描述命令、根目录与挂载 | [写 OCI bundle](running.md#写-oci-bundle) |
| ELF | Linux 可执行文件与共享库的标准二进制格式 | [x86 / x86_64 兼容层](../subsystems/execution/x64-compat.md) |
| ISA / A64 / x86 / x64 | 指令集简称：A64 指 AArch64/arm64，x86 指 32 位 i386，x64 指 64 位 x86_64 | [执行引擎概览](../subsystems/execution/overview.md) |
| `xta64` | X86/X64 to A64 兼容层：Linux 侧含 `boot` 与 `xta64-{x64,x86}`，Wine 侧含 `asl.xtajit64.dll`（ARM64EC）与 `asl.xtajit.dll`（WoW64） | [x86 / x64 兼容层](../subsystems/execution/x64-compat.md) · [Wine 仿真器](../subsystems/execution/wine-compat.md) |
| syscall | 客体向内核请求服务的系统调用，由 Sentry 提供 Linux 语义 | [总体架构](../architecture/overview.md) |
| stdio | 标准输入 stdin、标准输出 stdout 与错误输出 stderr | [DevTools 协议](../subsystems/devtools/protocol.md) |
| TTY / PTY | 终端与伪终端，处理终端属性、窗口大小与前台进程组 | [内核装配](../subsystems/kernel/capabilities.md#真实-pty-fd) |
| `hostinet` / `netring` / NAT 网关 | `hostinet` 直通宿主内核网络栈；`netring` 是 2 MiB `memfd` 跨进程虚拟网卡环；NAT 网关以 App UID socket 转发容器出网与端口 | [容器网络](../subsystems/kernel/network.md) |
| Fat APE | Cosmopolitan Libc 构建的双架构跨平台单文件格式，`devtools` CLI 用它覆盖 macOS/Linux/Windows | [DevTools CLI 概览](../subsystems/devtools/overview.md) |

## 进程、权限与通信

| 术语 | 含义 | 继续阅读 |
|---|---|---|
| Sentry | gVisor 用户态内核；每个容器或共享网络栈的多容器沙箱运行独立 Sentry | [内核能力](../subsystems/kernel/capabilities.md) |
| executor / Employee | executor 是执行 guest 指令的角色；Employee 是承载固定角色的 Android Service 进程 | [角色与进程树](../subsystems/process/architecture.md) |
| Supervisor | 唯一前台服务 `SupervisorService`，负责 Employee 进程树、级联回收与动态 FGS 租约，不感知容器业务 | [角色与进程树](../subsystems/process/architecture.md) |
| `EmployeeLaunchPolicy` | Employee 服务启动策略：`OnDemand`（`sentry`/`executor`/`graphics`/`tpm`）、`Persistent`（`engine`）与 `SharedSingleton`（`audio`/`bluetooth`/`codec`/`camera`/`inference`） | [服务与进程树](../subsystems/process/architecture.md) |
| `ForegroundLease` | 服务经 `EmployeeService.acquireForegroundService` 向 Supervisor 动态租借的 `FOREGROUND_SERVICE_TYPE_*` 掩码，释放后保留 5 s 宽限期并在认养时重放 | [服务与进程树](../subsystems/process/architecture.md) |
| `EmployeeHost` | Supervisor 交给 Employee 的身份句柄，用于派生子进程、唤醒共享单例、报告退出码与租借 FGS 类型 | [角色与进程树](../subsystems/process/architecture.md) |
| `ContainerDriver` | `framework/container` 的容器扩展装配 SPI，解耦 `SentryService`/`EngineService` 与各可选子系统 | [仓库布局](../architecture/modules.md) |
| `ProcessContext` | 进程级宿主 `Application` 访问入口，并统一处理 Split APK 资产与资源热刷新，禁止静态缓存 `Context` | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `AssetSlices` | `framework/foundation` 零 AppFuse EROFS 切片底座（配 `ApkErofsLocator` 纯 JVM 解析 `lib/arm64-v8a/libasl.erofs.*.so` 的 ZIP64/LFH/ELF64 `PT_NOTE`），直映 APK / Split 或 `nativeLibraryDir` 的 16 KiB 对齐载荷，极端回退 `cache/asset-fd/` | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `ErofsArchive` | 基于纯 Rust `erofs-rs` 的宿主只读 EROFS 读取器，经 `AssetSlices` 与 `mapEntryByteBuffer`（零拷贝 `MappedByteBuffer` / direct 回退）供 Compose 字体与 WebView 读取 `fonts.erofs` | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| `ZstdBundles` | Split APK 内固实 `.tar.zst` 载荷（如 QNN Skel）的按需原子解压、APK 指纹校验与卸载孤儿回收框架 | [存储布局](../architecture/storage-layout.md) |
| `SystemCleaner` | `framework/foundation` 跨版本原生句柄回收器：API 33+ 委托系统 `SystemCleaner`，API 29–32 走 `ReferenceQueue` 无常驻线程清理 | [原生绑定边界](../subsystems/ipc/native-bindings.md) |
| `StartupEngine` | 按进程路由的声明式并发启动 DAG 框架，支持单飞缓存与传递失效 | [App 与启动架构](../architecture/app-ui.md) |
| AMS / FGS | Android 活动管理服务 / 前台服务；FGS 是系统进程保活要求，不代表 guest 在前台 | [角色与进程树](../subsystems/process/architecture.md) |
| Binder / `@BinderService` / `BinderReplyRouter` | Android IPC / 纯 Kotlin 协程 Binder RPC 注解 / O(1) `BinderProxy` 回包多路复用与双向取消路由器 | [Binder RPC](../subsystems/ipc/binder.md) |
| `BinderDiscovery` | `framework/binder/discovery` 提供的无 Broker 同 UID 去中心化动态端点发现机制 | [Binder RPC](../subsystems/ipc/binder.md) |
| `gobind` | Kotlin ↔ Go 双 Action 绑定管线（Protobuf IR + JNA + KotlinPoet），支持双向 `suspend` 协程与值类型 | [Kotlin ↔ Go](../subsystems/ipc/native-bindings.md#kotlin--gogobind--jna) |
| `UniFFI` | Kotlin ↔ Rust 绑定（10 个宿主库）：3 零 Tokio 同步（`foundation/rust/jni`、`executor/rust`、`graphics/rust/client`）；2 内置 Tokio 同步（`tpm`/`inference`）；5 Tokio 异步（`audio`/`bluetooth`/`camera`/`codec`/`graphics/rust/server`） | [Kotlin ↔ Rust](../subsystems/ipc/native-bindings.md#kotlin--rustuniffi-033-与-aidl-ndk-binder) |
| gRPC / Protobuf | 远程调用与结构化序列化协议；schema 单源维护于 `contracts/proto/`（`asl/`、`gobind/ir.proto`、`grpcjsb/frame.proto`） | [Protobuf 契约](../subsystems/ipc/native-bindings.md#protobuf-与二进制-abi-契约) |
| FD / PFD | 文件描述符是进程内整数句柄；`ParcelFileDescriptor` 用于跨 Binder 传递 FD，跨进程数字不通用 | [Binder RPC](../subsystems/ipc/binder.md) |
| `platform/asl` / stub | Sentry 面向 Hosted executor 的原生 gVisor 执行平台；stub 是 executor 承载的高位逻辑协议区 | [asl 执行平台](../subsystems/kernel/asl-platform.md) |
| Context / Frame | Context 是 `platform/asl` 通过 `ContextSlot` 交接的线程现场；Frame 是 `shim` 保存 guest 寄存器的结构 | [Hosted 执行](../subsystems/execution/hosted.md) |
| 认养 | Supervisor 重启后核对身份并重连仍存活的原 Employee，不销毁重建角色 | [生命周期与复用](../subsystems/process/lifecycle.md) |

## 显示、媒体、推理与硬件扩展

| 术语 | 含义 | 继续阅读 |
|---|---|---|
| `ASurfaceControl` / Tier 1 & Tier 2 | Android 硬件图层 API：Tier 1 最多 8 个客体 AHB 直交 HWC 扫描输出；超层或覆盖时回落 Tier 2 单 Pass GLES 合成 | [显示架构](../subsystems/graphics/architecture.md) |
| `Kumquat` / `gfxstream` | 宿主多线程 GPU 服务端协议与无头 GLES/Vulkan 渲染引擎，承接 `/dev/dri/renderD128` 命令并导出 AHB | [显示架构](../subsystems/graphics/architecture.md) |
| `DMA-BUF` / `drm_syncobj` | Linux 跨进程零拷贝图形/视频缓冲句柄与显式时间线同步原语 | [显示架构](../subsystems/graphics/architecture.md) |
| `AhbPool` / `AhbBroker` | `framework/media` 的持久池化跨进程 AHB 租借协议与撮合器，供显示、编解码与摄像头零拷贝共享帧 | [硬件视频编解码](../subsystems/media/codec.md) |
| `Zink` / `MobileGlues` | 客体桌面 OpenGL 双后端：默认 MobileGlues（GL 4.0 over GLES 3.2）；显式设 `ASL_GL_BACKEND=zink` 时走 Mesa Zink（GL 4.6 over Vulkan） | [客体渲染栈](../subsystems/graphics/rendering.md) |
| `V4L2` / `VA-API` | 客体视频与摄像头标准接口：`/dev/video0..N` 摄像头、`/dev/video32` 硬解、`/dev/video33` 硬编及 `libasl.codec.vaapi.so` 驱动 | [硬件视频编解码](../subsystems/media/codec.md) · [摄像头](../subsystems/media/camera.md) |
| `AAudio Fast Track` / `asl_input` | Oboe 低延迟音频通路：回放 `asl_output` 优先 MMAP Exclusive/Fast Track，采集 `asl_input` 走低延迟 `VoiceRecognition` | [音频系统](../subsystems/media/audio.md) |
| `vTPM` / `KeyStoreEnvelope` | `TpmService` 提供的软件 TPM 2.0，其状态、热快照与 WebUI 凭据（`files/webui-secrets.enc`）共用 AndroidKeyStore AES-256-GCM 共享信封 | [虚拟 TPM 2.0](../subsystems/devices/tpm.md) |
| `InferenceService` / `KServe v2` | 按需共享单例宿主加速推理服务，通过标准 KServe v2（Triton）gRPC 与 `dev.asl.Shm1` 零拷贝 `/dev/shm` 对接容器 | [宿主加速推理](../subsystems/inference/overview.md) |
| `hostfonts` / `AndroidCaCertStore` | 零常驻 FD 系统字体只读 VFS（`/mnt/asl/opt/fonts/system`）/ 零权限读取系统与用户 CA 束的信任库适配器（`dev.asl.ca-certs`） | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |

## 文件与内存

| 术语 | 含义 | 继续阅读 |
|---|---|---|
| inode / dentry | inode 表示文件对象；dentry 表示目录项名字到 inode 的映射，改名不更换 inode | [decorfs 概览](../subsystems/decorfs/overview.md) |
| UID/GID、mode | 用户/组身份与文件权限位；guest 视图与 Android 实际身份分离 | [decorfs 概览](../subsystems/decorfs/overview.md) |
| xattr / capability / ACL | 扩展属性、Linux 细粒度权限能力与访问控制列表，三者分属不同权限数据 | [decorfs 概览](../subsystems/decorfs/overview.md) |
| DAC | 按所有者与权限位判定访问许可的传统 UNIX 权限模型 | [decorfs 概览](../subsystems/decorfs/overview.md) |
| l2s | link2symlink：底层用软链接承载多路径引用，对 guest 呈现硬链接语义 | [decorfs 概览](../subsystems/decorfs/overview.md) |
| SH / EX、flock | 共享锁、排他锁与基于 FD 的文件锁调用；读者可共享，写者排他 | [decorfs 内部架构](../subsystems/decorfs/internals.md) |
| 桶 / 租约序号 / `attrEpoch` / Scrub | decorfs 将 inode 散列至 256 个桶；`lease` 供无锁读冲突检测，`attrEpoch` 供 `Exclusive` 缓存 O(1) 校验，两级 Scrub 兜底修复 | [并发协调](../subsystems/decorfs/internals.md#并发协调) |
| memfd / tmpfs | 内核管理的匿名内存文件与内存文件系统，不对应普通磁盘副本目录 | [内核能力](../subsystems/kernel/capabilities.md) |
| COW | 写时复制：共享页面仅在需要独立写入时分配副本 | [内核能力](../subsystems/kernel/capabilities.md) |
| WAL | SQLite 先写预写日志再合并主库的事务日志模式，`supervisor.db` 默认启用 | [存储布局](../architecture/storage-layout.md) |
| PSS / RSS | 按共享比例分摊的物理内存 / 进程驻留内存；多进程的 RSS 不可直接相加 | [性能测量方法](../testing/performance.md) |

## 翻译与验证

| 术语 | 含义 | 继续阅读 |
|---|---|---|
| DBT / JIT | 动态二进制翻译 / 运行时即时编译；`shim` 用 DBT 执行 guest，guest 自身也可能含 JIT | [执行引擎概览](../subsystems/execution/overview.md) |
| ABI | 二进制调用约定，规定参数寄存器、栈对齐与结构体布局 | [代码生成](../subsystems/execution/codegen.md) |
| Artifact / Executable / Arena | 编译产物（机器码与恢复信息）/ 当前进程可执行视图 / 存放机器码的内存区 | [缓存与一致性](../subsystems/execution/cache-and-coherence.md) |
| 执行入口 / bridge | 执行入口是 A64 程序经 `/dev/xta64` 获得的进入函数；bridge 将 x86/x64 库调用转接至 A64 库 | [x86 / x64 兼容层](../subsystems/execution/x64-compat.md) |
| PC / SP / GPR | 当前指令指针 / 栈指针 / 通用寄存器 | [代码生成](../subsystems/execution/codegen.md) |
| RFLAGS / NZCV | x86/x64 状态标志寄存器 / A64 负、零、进位、溢出四标志 | [故障与中断恢复](../subsystems/execution/recovery.md) |
| SIMD / lane | 单指令多数据向量运算 / 向量中的单个元素槽位 | [x86 / x64 前端](../subsystems/execution/x64-frontend.md) |
| 热路径 / 冷路径 | 高频执行主链路 / 编译、首次导入、未命中等低频路径 | [缓存与一致性](../subsystems/execution/cache-and-coherence.md) |
| baseline / target / shard / body | 固定回归集 / 单个测试目标 / 上游分片 / 具体 GTest 子用例 | [上游测试接入](../testing/upstream-tests.md) |
| Hosted 测量 | 独立测试驱动直连 Sentry 与执行端，不覆盖 Android APK、Binder 与 FGS 路径 | [性能测量方法](../testing/performance.md) |

## 实现专题中的常见缩写

| 术语 | 含义 | 继续阅读 |
|---|---|---|
| VFS | 虚拟文件系统接口，统一文件、目录、挂载与打开句柄操作 | [decorfs 概览](../subsystems/decorfs/overview.md) |
| TPIDR / FS / GS | A64 线程指针寄存器 / x86/x64 段寄存器，承载线程局部存储基址 | [代码生成](../subsystems/execution/codegen.md) |
| FPCR / FPSR / MXCSR | A64 浮点控制与状态寄存器 / x86/x64 SSE 浮点控制与状态寄存器 | [x86 / x64 前端](../subsystems/execution/x64-frontend.md) |
| XMM / YMM / NEON | x86/x64 的 128/256 位向量寄存器及 A64 向量指令体系 | [x86 / x64 前端](../subsystems/execution/x64-frontend.md) |
| NaN / QNaN / SNaN | 非数值 / 安静 NaN / 触发异常语义的 NaN；payload 为 NaN 编码携带载荷 | [x86 / x64 前端](../subsystems/execution/x64-frontend.md) |
| TSO / fence / DMB | x86 强访存顺序模型 / 内存屏障 / A64 数据内存屏障指令 | [x86 / x64 前端](../subsystems/execution/x64-frontend.md) |
| LSE / LL-SC / CAS | A64 原子指令扩展 / 加载链接-条件存储循环 / 比较并交换原子操作 | [x86 / x64 前端](../subsystems/execution/x64-frontend.md) |
| IC / DC / DSB / ISB | 指令缓存维护 / 数据缓存维护 / 数据同步屏障 / 指令同步屏障 | [缓存与一致性](../subsystems/execution/cache-and-coherence.md) |
| canonical 地址 | 符合线性地址位宽符号扩展规范的地址形式，不代表已映射或可访问 | [代码生成](../subsystems/execution/codegen.md) |
| #GP / #XM / ESR | x86 通用保护异常 / SIMD 浮点异常 / A64 异常综合征寄存器 | [故障与中断恢复](../subsystems/execution/recovery.md) |
| deferred / 物化 | 暂缓计算的标志记录 / 按需从记录求出实际标志值 | [故障与中断恢复](../subsystems/execution/recovery.md) |
| 准入 / 撤销 / 回收 | 将翻译入口写入跳转表 / 移除入口 / 待执行者离开后释放资源 | [缓存与一致性](../subsystems/execution/cache-and-coherence.md) |
| bank / scratch / helper | 寄存器现场组 / 临时工作寄存器 / 生成码调用的 Rust 辅助函数 | [代码生成](../subsystems/execution/codegen.md) |
| SPI / KSP / FFI | 服务提供者发现接口 / Kotlin 符号处理器 / 跨语言外部函数接口 | [原生绑定边界](../subsystems/ipc/native-bindings.md) |
