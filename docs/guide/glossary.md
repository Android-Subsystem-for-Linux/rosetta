# 术语速查

[文档目录](../README.md) · [总体架构](../architecture/overview.md) · [运行指南](running.md)

按阅读场景速查高频缩写与专有名词；更详细的接口约定与参数以右侧权威文档为准。

```mermaid
flowchart TB
    Program["guest：容器内的 Linux 程序"] --> Syscall["syscall：请求内核服务"]
    Program --> DBT["DBT（shim）：内存内动态翻译指令"]
    Syscall --> Sentry["Sentry：用户态 Linux 内核"]
    Sentry & DBT --> Host["host：承载运行的 Android 设备"]
```

---

## 运行程序、架构与网络

| 术语 | 含义 | 权威文档 |
|---|---|---|
| **Rosetta / ASL** | `ASL` 是组织名，也是内部框架、子系统、契约和容器内可见界面的统一前缀；`Rosetta` 只用作对外旗舰 App 的产品名和分发包前缀 | [设计原则](../architecture/overview.md#设计原则) |
| **guest / host** | guest 指容器里运行的 Linux 程序及其看到的环境；host 指承载它的 Android 手机系统 | [运行指南](running.md) |
| **rootfs / OCI bundle** | rootfs 是设备上的容器根目录内容；OCI bundle 是宿主机上包含 `config.json` 的配置目录 | [写 OCI bundle](cli-and-oci.md#写-oci-bundle) |
| **ISA / A64 / x86 / x64** | 指令集简称：A64 = ARM64/AArch64，x86 = 32 位 i386，x64 = 64 位 x86_64 | [执行引擎概览](../subsystems/execution/overview.md) |
| **`xta64`** | X86/X64 to A64 兼容层：Linux 侧含 Box64/Box32 加载器，Wine 侧含 `asl.xtajit{64,}.dll` 仿真 DLL | [x64 兼容层](../subsystems/execution/x64-compat.md) · [Wine 仿真器](../subsystems/execution/wine-compat.md) |
| **4 KiB / 16 KiB 子页虚拟化** | 在 16 KiB 页大小的 Android 内核上，让普通 4 KiB Linux 程序照常运行的三层方案（gVisor 相位对齐 + Executor 子页 PTE/`AliasPool` + DBT Soft-MMU） | [子页虚拟化](../subsystems/execution/subpage-virtualization.md) |
| **syscall / stdio / TTY / PTY** | 系统调用 / 标准输入输出错误流 / 终端与伪终端 | [内核能力](../subsystems/kernel/capabilities.md) |
| **`hostinet` / `netring` / NAT 网关** | `hostinet` 直通宿主网络栈；`netring` 是 2 MiB 共享内存虚拟网卡环；NAT 网关以 App UID socket 转发流量 | [容器网络](../subsystems/kernel/network.md) |
| **Fat APE** | Cosmopolitan 单文件双架构格式，让 `devtools` 电脑端 CLI 不用本地编译就能同时运行在 macOS、Linux 和 Windows 上 | [DevTools 总览](../subsystems/devtools/overview.md) |

---

## 进程、资产与跨语言通信

| 术语 | 含义 | 权威文档 |
|---|---|---|
| **Supervisor / Employee** | 唯一前台服务 `SupervisorService` 与按 `EmployeeType` 实例化的独立 Android Service 进程池（`:employee0..511`） | [服务与进程树](../subsystems/process/architecture.md) |
| **`EmployeeLaunchPolicy` / `ForegroundLease`** | Employee 的启动策略（`OnDemand` 按需 / `Persistent` 常驻 / `SharedSingleton` 共享单例），以及向 Supervisor 动态申请（租借）的前台服务（FGS）类型掩码 | [服务与进程树](../subsystems/process/architecture.md) |
| **`EmployeeHost` / 认养** | Supervisor 交给 Employee 的回调句柄；“认养”指 Supervisor 重启后核验并重新接管仍在运行的旧 Employee，不必销毁重建 | [生命周期与复用](../subsystems/process/lifecycle.md) |
| **`ContainerDriver` / `StartupEngine`** | 解耦内核与可选扩展的装配 SPI / 按进程路由的声明式并发冷启动 DAG 框架 | [模块职责](../architecture/modules.md) · [App 与启动架构](../architecture/app-ui.md) |
| **`ProcessContext`** | 进程级宿主 `Application` 与 Split 资产热刷新访问入口，避免静态缓存 `Context` | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| **EROFS / `AssetSlices` / `ErofsArchive`** | 16 KiB 无压缩只读镜像格式 / 直接映射 APK 内 `.so` 封装的 EROFS（无需 AppFuse）的切片底座 / 用 Rust 编写的纯原生 EROFS 读取器 | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| **`SystemCleaner`** | 跨 API 29–37 统一原生句柄清理器（API 33+ 委托系统 `SystemCleaner`，API 29–32 用协程回收） | [原生绑定](../subsystems/ipc/native-bindings.md) |
| **Binder / `@BinderService` / `BinderDiscovery`** | Android IPC / 协程 Binder RPC 注解与代码生成 / 同 UID 无 Broker 动态端点发现 | [Binder RPC](../subsystems/ipc/binder.md) |
| **`gobind` / `UniFFI` / P2P D-Bus** | 三套跨语言桥接：Kotlin ↔ Go 用 `gobind`（基于 JNA），Kotlin ↔ Rust 用 `UniFFI`（零手写 JNI），进程间非实时扩展用无 `dbus-daemon` 的点对点 D-Bus（支持传递文件描述符 FD） | [原生绑定](../subsystems/ipc/native-bindings.md) |
| **`platform/asl` / stub / Context / Frame** | Sentry 面向 Hosted executor 的原生执行平台 / executor 高位共享协议区 / 线程交接现场与寄存器帧 | [asl 执行平台](../subsystems/kernel/asl-platform.md) · [Hosted 执行](../subsystems/execution/hosted.md) |

---

## 图形、媒体、外设与推理

| 术语 | 含义 | 权威文档 |
|---|---|---|
| **Tier 1 / Tier 2（`ASurfaceControl`）** | Tier 1 把容器的 AHB 缓冲直接交给硬件合成器（HWC）直扫输出；图层过多或被覆盖时自动退回到 Tier 2 单 Pass GLES 合成 | [图形架构](../subsystems/graphics/architecture.md) |
| **`Kumquat` / `gfxstream` / DMA-BUF / `drm_syncobj`** | 宿主多线程 GPU 协议与渲染引擎 / 零拷贝图形缓冲句柄与显式时间线同步原语 | [图形架构](../subsystems/graphics/architecture.md) |
| **`AhbPool` / `AhbBroker`** | `framework/media` 持久池化跨进程 AHB 零拷贝共享协议，供显示、编解码与摄像头复用 | [硬件编解码](../subsystems/media/codec.md#跨进程-ahb-缓冲池ahbpool) |
| **MobileGlues / Mesa Zink** | 容器内桌面的两套 OpenGL 后端：默认 MobileGlues（基于 GLES 实现 GL 4.0），显式设 `ASL_GL_BACKEND=zink` 时改用 Zink（基于 Vulkan 实现 GL 4.6） | [客体渲染栈](../subsystems/graphics/rendering.md) |
| **V4L2 / VA-API / AAudio Fast Track** | 客体视频与摄像头标准接口 / Oboe 低延迟 MMAP Exclusive 音频通路 | [编解码](../subsystems/media/codec.md) · [音频](../subsystems/media/audio.md) |
| **vTPM / `KeyStoreEnvelope` / KServe v2** | TEE 加密软件 TPM 2.0 / 共享 AndroidKeyStore AES-256-GCM 密文封装 / 标准 Triton 加速推理 gRPC 协议 | [vTPM](../subsystems/devices/tpm.md) · [加速推理](../subsystems/inference/overview.md) |
| **`hostfonts` / `AndroidCaCertStore`** | 空闲时不占常驻文件句柄（FD）的只读系统字体 VFS / 无需特殊权限即可同步系统与用户 CA 根证书的信任库适配器 | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |

---

## 文件、内存、翻译与验证

| 术语 | 含义 | 权威文档 |
|---|---|---|
| **inode / dentry / xattr / DAC / l2s** | 文件对象 / 路径名映射 / 扩展属性 / 传统 UNIX 权限模型 / 用软链接模拟硬链接（link2symlink） | [decorfs 概览](../subsystems/decorfs/overview.md) |
| **SH / EX / 桶 / `attrEpoch` / Scrub** | 共享锁与排他锁 / decorfs 256 桶分区 / `Exclusive` 缓存做 O(1) 校验的版本号（代际） / 两级异步一致性修复 | [decorfs 内部](../subsystems/decorfs/internals.md) |
| **memfd / tmpfs / COW / WAL / PSS / RSS** | 匿名内存文件 / 内存文件系统 / 写时复制 / SQLite 预写日志 / 按比例分摊物理内存与进程驻留内存 | [内核能力](../subsystems/kernel/capabilities.md) · [测量方法](../testing/performance.md) |
| **DBT / Artifact / Arena / bridge** | 动态二进制翻译 / 编译产物 / 机器码内存区 / x86/x64 调已包装 A64 库的转接层 | [执行引擎概览](../subsystems/execution/overview.md) · [缓存与一致性](../subsystems/execution/cache-and-coherence.md) |
| **PC / SP / GPR / RFLAGS / NZCV / TPIDR / FS / GS** | 指令指针、栈指针、通用寄存器、标志寄存器与线程局部存储段基址 | [代码生成](../subsystems/execution/codegen.md) |
| **FPCR / MXCSR / XMM / YMM / NEON / TSO / LSE / IC / DC / DSB / ISB** | 浮点控制状态、向量寄存器、强内存序、ARMv8 原子指令与指令/数据缓存同步屏障 | [x86/x64 前端](../subsystems/execution/x64-frontend.md) · [缓存与一致性](../subsystems/execution/cache-and-coherence.md) |
| **deferred / 物化 / canonical / `#GP` / `#XM` / ESR** | 延迟计算标志位与需要时再算出真实值（物化） / 规范线性地址 / x86 保护与浮点异常 / A64 异常综合征 | [故障恢复](../subsystems/execution/recovery.md) |
| **baseline / target / shard / body / Hosted 测量** | 固定回归集、目标、分片与 GTest 用例 / 直连 Sentry 与执行端的独立基准模式 | [一致性套件](../testing/conformance.md#gvisor-上游系统调用测试) · [测量方法](../testing/performance.md) |
