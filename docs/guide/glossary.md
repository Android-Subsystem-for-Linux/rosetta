# 术语速查

[文档目录](../README.md) · [总体架构](../architecture/overview.md)

不必先记住所有缩写。下面按阅读场景解释常用词；具体参数和限制由链接指向的专题维护。

```mermaid
flowchart TB
    Program["guest：容器里的 Linux 程序"] --> Syscall["syscall：请求内核服务"]
    Program --> DBT["DBT（shim）：运行时翻译指令"]
    Syscall --> Sentry["Sentry：用户态 Linux 内核"]
    Sentry & DBT --> Host["host：承载运行的 Android 设备"]
```

## 运行程序

| 术语 | 含义 | 继续阅读 |
|---|---|---|
| Rosetta / ASL | `ASL`（Android Subsystem for Linux）是组织、全部内部子系统/框架/原生库（`libasl.*.so`）、契约（`dev.asl.*`、`x-asl-token`）与 guest 表面的统一名称；`Rosetta` 仅作为对外旗舰 App 产品名、UI 文案、分发产物、内置 `rosetta-ui` 与外部 Git 坐标 | [设计原则](../architecture/overview.md#设计原则) |
| guest / host | guest 是容器里的 Linux 程序及其视图；host 是实际承载它的 Android 系统 | [运行](running.md) |
| rootfs | 程序看到的根目录内容，例如 `/bin`、`lib`、`etc`；实际输入是设备上的目录或容器引擎的镜像层 | [运行期资产与 rootfs](../subsystems/kernel/assets-and-rootfs.md) |
| OCI bundle | 启动配置目录，核心文件是 `config.json`，描述命令、根目录和挂载 | [配置示例](running.md#写-oci-bundle) |
| ELF | Linux 可执行文件和共享库的常用格式 | [x86_64 兼容层](../subsystems/execution/x64-compat.md) |
| ISA / A64 / x64 | ISA 是指令集；本文 A64 指 AArch64/arm64，x64 指 x86_64 | [执行引擎概览](../subsystems/execution/overview.md) |
| syscall | 系统调用，例如打开文件、创建线程；由 Sentry 提供 Linux 语义 | [总体架构](../architecture/overview.md) |
| stdio | 标准输入 stdin、标准输出 stdout、错误输出 stderr | [DevTools 协议](../subsystems/devtools/protocol.md) |
| TTY / PTY | 终端 / 伪终端，用于终端属性、窗口大小和前台进程组等行为 | [内核装配](../subsystems/kernel/capabilities.md#真实-pty-fd) |
| NAT 网关 / 发布端口 | 容器 eth0 经 Sentry 内的网关以 App 的 socket 出网 / 把 Android 上的监听端口转给 guest 服务 | [容器网络](../subsystems/kernel/network.md) |
| Fat APE | Actually Portable Executable：由 Cosmopolitan Libc 编译的双架构跨平台单文件可执行格式，`devtools` 宿主 CLI 使用它同时支持 macOS/Linux/Windows | [DevTools CLI 概览](../subsystems/devtools/overview.md) |

## 进程与通信

| 术语 | 含义 |
|---|---|
| Sentry | gVisor 的用户态内核；每个容器（或共享网络栈的多容器沙箱）有自己的 Sentry |
| executor / Employee | executor 是执行 guest 指令的工种；Employee 是承载某个固定工种的 Android Service 进程 |
| Boss | 唯一 FGS，管理 Employee 进程树：创建、停止、级联回收与常驻工种；不认识容器 |
| 常驻工种 | Factory 声明了 `persistentArguments` 的工种，Boss 保持它的一个以 TradeKey 命名的顶层实例，死亡后退避重启；当前是 `engine` 与可选的 `audio` |
| `EmployeeHost` | Boss 交给每个 Employee 的对象；Employee 凭它创建和停止自己的子进程、报告退出码、取得 APK 资源 FD |
| `StartupEngine` | 内部并发启动 DAG 框架，按进程隔离初始化任务并支持传递失效与冷启动 Profile 预热 |
| AMS / FGS | Android 的进程与组件管理服务 / 前台服务；FGS 是 Android 的服务生命周期要求，不等于 guest 在前台运行 |
| Binder / `@BinderService` / `BinderReplyRouter` | Android IPC 机制 / `framework/binder` 的纯 Kotlin 协程 Binder RPC 声明注解 / 客户端进程级单例回包路由器（O(1) `BinderProxy` 多路复用与双向取消） |
| `goasync` / `UniFFI` | Kotlin ↔ Go 双向协程异步绑定层 / Kotlin ↔ Rust 绑定生成器（`foundation`、`shim`、`display/client` 与 `tpm` 为同步导出；`audio`、`camera`、`codec` 与 `display` 为 Tokio 异步导出） |
| gRPC / Protobuf | 远程调用框架 / 结构化消息的定义与编码方式；schema 单源维护在 `contracts/proto/`，见 [Protobuf 契约](../subsystems/ipc/native-bindings.md#protobuf-契约与多语言生成) |
| FD / PFD | 文件描述符是当前进程的整数句柄；`ParcelFileDescriptor` 是 Android 跨 Binder 传递它的包装。不同进程的同一个数字不一定指同一文件 |
| `platform/asl` / stub | `asl` 是 Sentry 面向 Hosted executor 的原生 gVisor 执行平台；stub 是高位逻辑协议区（`StubStart..StubEnd`），由 executor 进程承载执行 |
| Context / Frame | Context 是 `platform/asl` 通过 `ContextSlot` 交接的线程现场；Frame 是 shim 保存和恢复 guest 寄存器等状态的结构 |
| 认养 | 管理服务恢复后，核对身份并重新连接仍存活的原 Employee，不重新创建工种 |

## 图形、显示与音频

| 术语 | 含义 |
|---|---|
| `ASurfaceControl` / Tier 1 & Tier 2 | Android NDK 硬件图层 API：Tier 1 将最多 8 个客体 AHB 直接交给 HWC `DEVICE` 扫描输出免 GPU 合成；超层或指定覆盖时降级到 Tier 2 单 Pass GLES 合成（`NativeEglPresenter`） |
| `Kumquat` / `gfxstream` | 宿主多线程 GPU 服务端协议与无头 GLES/Vulkan 渲染引擎，经 `/dev/dri/renderD128` 承接客体图形命令并导出 `AHardwareBuffer` |
| `DMA-BUF` / `drm_syncobj` | Linux 内核跨进程零拷贝图形/视频缓冲句柄与显式时间线同步原语，贯穿客体渲染、视频硬解与 Wayland 呈现 |
| `Zink` / `MobileGlues` | 客体桌面 OpenGL 双路径：默认 MobileGlues（GL 4.0 over GLES 3.2，经 gfxstream 转发到宿主原厂驱动）；容器设置 `ASL_GL_BACKEND=zink` 且宿主 Vulkan 满足 Zink 必需特性时运行 Mesa Zink（GL 4.6 over Vulkan） |
| `V4L2 M2M` / `VA-API` | Linux 硬件视频解码设备节点（`/dev/video0`）与用户态加速接口（`asl_drv_video.so`），经 Android `MediaCodec` + `AImageReader` 零拷贝输出 `NV12`/`P010` |
| `AAudio Fast Track` / 自适应水线 | Oboe 在 Android AudioFlinger 打开的低延迟浮点直通音轨（`AUDIO_OUTPUT_FLAG_FAST`），配合无锁 SPSC 环缓冲与动态水线避免欠载 |

## 文件与内存

| 术语 | 含义 |
|---|---|
| inode / dentry | inode 表示文件对象；dentry 表示目录中的名字与对象的关联。改名不等于更换 inode |
| UID/GID、mode | 用户/组身份，以及文件权限位；guest 身份与 Android 的实际身份不同 |
| xattr / capability / ACL | 扩展属性 / Linux 的细分权限能力 / 访问控制列表；三者不是同一种权限数据 |
| DAC | 按所有者和权限位决定访问是否允许的机制 |
| l2s | link2symlink：内部用软链接组织名字，对 guest 呈现硬链接语义 |
| SH / EX、flock | 共享锁 / 排他锁，以及使用 FD 的文件锁调用；多个读者可共享，写者排他 |
| 桶 / 租约序号 / `attrEpoch` / Scrub | decorfs 按真实 dev/ino 将 inode 分到 256 个桶，仅跨槽元数据变更取参与桶 `flock`；租约序号（`lease`）让读者免锁识别并发写者，`attrEpoch` 供 `Exclusive` VFS 缓存 O(1) 判新鲜，两级 Scrub 负责最终一致性修复，见[并发协调](../subsystems/storage/internals.md#并发协调) |
| memfd / tmpfs | 内核管理的匿名内存文件 / 内存文件系统；它们不是普通磁盘文件的副本目录 |
| COW | 写时复制：共享页面只在需要独立写入时复制 |
| WAL | SQLite 先写日志再合并数据库的工作方式；`boss.db` 使用它 |
| PSS / RSS | 按共享比例分摊的物理内存 / 进程映射中的驻留内存；多个进程的 RSS 不能直接相加 |

## 翻译与验证

| 术语 | 含义 |
|---|---|
| DBT / JIT | 动态二进制翻译 / 运行时生成代码；shim 用前者执行 guest 指令，guest 自己也可能使用 JIT |
| ABI | 二进制调用约定，包括参数位置、寄存器保存和结构布局 |
| Artifact / Executable / Arena | 编译结果（代码加恢复信息）/ 它在当前进程中的执行视图 / 保存这些机器码的代码区 |
| 执行入口 / bridge | 执行入口是 A64 程序经 `/dev/shim` 取得、用来进入 x64 的普通函数；bridge 是把 x64 库调用接到 A64 库函数的入口 |
| PC / SP / GPR | 当前指令地址 / 栈指针 / 通用寄存器 |
| RFLAGS / NZCV | x64 的状态标志 / A64 的负、零、进位、溢出四个标志 |
| SIMD / lane | 一条指令处理多个数据元素 / 向量中的一个元素位置 |
| 热路径 / 冷路径 | 高频执行的路径 / 编译、首次导入、未命中等较少发生的路径；“冷”不表示不会发生 |
| baseline / target / shard / body | 固定的回归测试集合 / 一个测试目标 / 上游定义的分片 / 一条具体 GTest 子项 |
| Hosted 测量 | 由独立测试驱动连接 Sentry 和执行器；不会自动覆盖 Android APK、Binder 和前台服务的完整路径 |

## 实现专题中的常见缩写

| 术语 | 含义 |
|---|---|
| VFS | 虚拟文件系统接口，统一文件、目录、挂载和打开句柄的操作 |
| TPIDR / FS / GS | A64 线程标识寄存器 / x64 段寄存器；这里用于表达 guest 线程局部数据地址 |
| FPCR / FPSR / MXCSR | A64 浮点控制 / 浮点状态寄存器 / x64 SSE 浮点控制与状态寄存器 |
| XMM / YMM / NEON | x64 的 128 位 / 256 位向量寄存器，以及 A64 的向量指令体系 |
| NaN / QNaN / SNaN | 非数值结果 / 安静 NaN / 触发异常语义的 NaN；载荷 payload 是 NaN 编码中携带的位 |
| TSO / fence / DMB | x86 普通访存顺序模型 / 内存屏障 / A64 数据内存屏障指令 |
| LSE / LL-SC / CAS | A64 原子指令扩展 / 独占读写循环 / 比较并交换；用于实现并发原子更新 |
| IC / DC / DSB / ISB | 指令缓存维护 / 数据缓存维护 / 完成数据同步 / 同步后续取指 |
| canonical 地址 | 符合所声明线性地址位宽的符号扩展形式；不等于地址已映射或可以访问 |
| #GP / #XM / ESR | x86 通用保护异常 / SIMD 浮点异常 / A64 异常原因寄存器 |
| deferred / 物化 | 尚未立即计算的标志记录 / 从记录求出实际标志值；在区域扫描中 deferred 也可指尚未补齐的控制边，以对应类型为准 |
| 准入 / 撤销 / 回收 | 将产物入口加入跳转表 / 移除入口 / 等执行者离开后释放资源，三者不是同一步 |
| bank / scratch / helper | 一组寄存器现场 / 临时寄存器 / 从生成码调用的辅助函数 |
| SPI / KSP / FFI | 通过注册发现实现的服务接口 / Kotlin 符号处理器 / 跨语言调用接口 |
