# 术语速查

[文档目录](../README.md) · [总体架构](../architecture/overview.md) · [运行指南](running.md)

按阅读场景速查高频缩写与专有名词；具体契约与参数由右侧权威文档维护。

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
| **Rosetta / ASL** | `ASL` 为组织及内部框架、子系统、契约与 guest 表面的统一名称；`Rosetta` 仅作对外旗舰 App 产品名与分发产物前缀 | [设计原则](../architecture/overview.md#设计原则) |
| **guest / host** | guest 是容器内运行的 Linux 程序及其视图；host 是承载它的 Android 系统 | [运行指南](running.md) |
| **rootfs / OCI bundle** | rootfs 是设备上的容器根目录内容；OCI bundle 是宿主机上含 `config.json` 的配置目录 | [写 OCI bundle](running.md#写-oci-bundle) |
| **ISA / A64 / x86 / x64** | 指令集简称：A64 = ARM64/AArch64，x86 = 32 位 i386，x64 = 64 位 x86_64 | [执行引擎概览](../subsystems/execution/overview.md) |
| **`xta64`** | X86/X64 to A64 兼容层：Linux 侧含 Box64/Box32 加载器，Wine 侧含 `asl.xtajit{64,}.dll` 仿真 DLL | [x64 兼容层](../subsystems/execution/x64-compat.md) · [Wine 仿真器](../subsystems/execution/wine-compat.md) |
| **4 KiB / 16 KiB 子页虚拟化** | 16 KiB 宿主页内核上透明运行 4 KiB 客体页的三层方案（gVisor 相位对齐 + Executor 子页 PTE/`AliasPool` + DBT Soft-MMU） | [子页虚拟化](../subsystems/execution/subpage-virtualization.md) |
| **syscall / stdio / TTY / PTY** | 系统调用 / 标准输入输出错误流 / 终端与伪终端 | [内核能力](../subsystems/kernel/capabilities.md) |
| **`hostinet` / `netring` / NAT 网关** | `hostinet` 直通宿主网络栈；`netring` 为 2 MiB 共享内存虚拟网卡环；NAT 网关以 App UID socket 转发流量 | [容器网络](../subsystems/kernel/network.md) |
| **Fat APE** | Cosmopolitan 单文件双架构格式，`devtools` 宿主 CLI 借此免编译覆盖 macOS / Linux / Windows | [DevTools 总览](../subsystems/devtools/overview.md) |

---

## 进程、资产与跨语言通信

| 术语 | 含义 | 权威文档 |
|---|---|---|
| **Supervisor / Employee** | 唯一前台服务 `SupervisorService` 与按角色实例化的独立 Android Service 进程池（`:employee0..511`） | [服务与进程树](../subsystems/process/architecture.md) |
| **`EmployeeLaunchPolicy` / `ForegroundLease`** | 角色启动策略（`OnDemand` / `Persistent` / `SharedSingleton`）与向 Supervisor 动态租借的 FGS 类型掩码 | [服务与进程树](../subsystems/process/architecture.md) |
| **`EmployeeHost` / 认养** | Supervisor 交给 Employee 的回调句柄；Supervisor 重启后核验并重连存活原 Employee 而不销毁重建 | [生命周期与复用](../subsystems/process/lifecycle.md) |
| **`ContainerDriver` / `StartupEngine`** | 解耦内核与可选扩展的装配 SPI / 按进程路由的声明式并发冷启动 DAG 框架 | [模块职责](../architecture/modules.md) · [App 与启动架构](../architecture/app-ui.md) |
| **`ProcessContext`** | 进程级宿主 `Application` 与 Split 资产热刷新访问入口，避免静态缓存 `Context` | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| **EROFS / `AssetSlices` / `ErofsArchive`** | 16 KiB 无压缩只读镜像格式 / 零 AppFuse 直映 APK 内 `.so` 封装 EROFS 的切片底座 / 纯 Rust EROFS 读取器 | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |
| **`ZstdBundles` / `SystemCleaner`** | Split 内 `.tar.zst` 固件按需原子解压回收框架 / 跨 API 29–37 统一原生句柄清理器 | [存储布局](../architecture/storage-layout.md) · [原生绑定](../subsystems/ipc/native-bindings.md) |
| **Binder / `@BinderService` / `BinderDiscovery`** | Android IPC / 协程 Binder RPC 注解与代码生成 / 同 UID 无 Broker 动态端点发现 | [Binder RPC](../subsystems/ipc/binder.md) |
| **`gobind` / `UniFFI` / P2P D-Bus** | Kotlin ↔ Go（JNA）、Kotlin ↔ Rust（零手写 JNI）与无 `dbus-daemon` 点对点 D-Bus（支持 FD 传递）三套跨语言桥接 | [原生绑定](../subsystems/ipc/native-bindings.md) |
| **`platform/asl` / stub / Context / Frame** | Sentry 面向 Hosted executor 的原生执行平台 / executor 高位共享协议区 / 线程交接现场与寄存器帧 | [asl 执行平台](../subsystems/kernel/asl-platform.md) · [Hosted 执行](../subsystems/execution/hosted.md) |

---

## 图形、媒体、外设与推理

| 术语 | 含义 | 权威文档 |
|---|---|---|
| **Tier 1 / Tier 2（`ASurfaceControl`）** | Tier 1 将客体 AHB 直交 HWC 硬件直扫；超层或覆盖时回落 Tier 2 单 Pass GLES 合成 | [图形架构](../subsystems/graphics/architecture.md) |
| **`Kumquat` / `gfxstream` / DMA-BUF / `drm_syncobj`** | 宿主多线程 GPU 协议与渲染引擎 / 零拷贝图形缓冲句柄与显式时间线同步原语 | [图形架构](../subsystems/graphics/architecture.md) |
| **`AhbPool` / `AhbBroker`** | `framework/media` 持久池化跨进程 AHB 零拷贝共享协议，供显示、编解码与摄像头复用 | [硬件编解码](../subsystems/media/codec.md#跨进程-ahb-缓冲池ahbpool) |
| **MobileGlues / Mesa Zink** | 客体桌面 OpenGL 双后端：默认 MobileGlues（GL 4.0 over GLES），显式设 `ASL_GL_BACKEND=zink` 走 Zink（GL 4.6 over Vulkan） | [客体渲染栈](../subsystems/graphics/rendering.md) |
| **V4L2 / VA-API / AAudio Fast Track** | 客体视频与摄像头标准接口 / Oboe 低延迟 MMAP Exclusive 音频通路 | [编解码](../subsystems/media/codec.md) · [音频](../subsystems/media/audio.md) |
| **vTPM / `KeyStoreEnvelope` / KServe v2** | TEE 加密软件 TPM 2.0 / 共享 AndroidKeyStore AES-256-GCM 密文封装 / 标准 Triton 加速推理 gRPC 协议 | [vTPM](../subsystems/devices/tpm.md) · [加速推理](../subsystems/inference/overview.md) |
| **`hostfonts` / `AndroidCaCertStore`** | 零常驻 FD 只读系统字体 VFS / 零权限同步系统与用户 CA 根证书的信任库适配器 | [运行期资产](../subsystems/kernel/assets-and-rootfs.md) |

---

## 文件、内存、翻译与验证

| 术语 | 含义 | 权威文档 |
|---|---|---|
| **inode / dentry / xattr / DAC / l2s** | 文件对象 / 路径名映射 / 扩展属性 / 传统 UNIX 权限模型 / 用软链接模拟硬链接（link2symlink） | [decorfs 概览](../subsystems/decorfs/overview.md) |
| **SH / EX / 桶 / `attrEpoch` / Scrub** | 共享锁与排他锁 / decorfs 256 桶分区 / `Exclusive` 缓存 O(1) 校验代际 / 两级异步一致性修复 | [decorfs 内部](../subsystems/decorfs/internals.md) |
| **memfd / tmpfs / COW / WAL / PSS / RSS** | 匿名内存文件 / 内存文件系统 / 写时复制 / SQLite 预写日志 / 按比例分摊物理内存与进程驻留内存 | [内核能力](../subsystems/kernel/capabilities.md) · [测量方法](../testing/performance.md) |
| **DBT / Artifact / Arena / bridge** | 动态二进制翻译 / 编译产物 / 机器码内存区 / x86/x64 调已包装 A64 库的转接层 | [执行引擎概览](../subsystems/execution/overview.md) · [缓存与一致性](../subsystems/execution/cache-and-coherence.md) |
| **PC / SP / GPR / RFLAGS / NZCV / TPIDR / FS / GS** | 指令指针、栈指针、通用寄存器、标志寄存器与线程局部存储段基址 | [代码生成](../subsystems/execution/codegen.md) |
| **FPCR / MXCSR / XMM / YMM / NEON / TSO / LSE / IC / DC / DSB / ISB** | 浮点控制状态、向量寄存器、强内存序、ARMv8 原子指令与指令/数据缓存同步屏障 | [x86/x64 前端](../subsystems/execution/x64-frontend.md) · [缓存与一致性](../subsystems/execution/cache-and-coherence.md) |
| **deferred / 物化 / canonical / `#GP` / `#XM` / ESR** | 延迟标志计算与按需物化 / 规范线性地址 / x86 保护与浮点异常 / A64 异常综合征 | [故障恢复](../subsystems/execution/recovery.md) |
| **baseline / target / shard / body / Hosted 测量** | 固定回归集、目标、分片与 GTest 用例 / 直连 Sentry 与执行端的独立基准模式 | [一致性套件](../testing/conformance.md#gvisor-上游系统调用测试) · [测量方法](../testing/performance.md) |
