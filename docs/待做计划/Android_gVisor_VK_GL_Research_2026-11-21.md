# Android gVisor 图形加速可行性调研

systrap 后端下的 Vulkan 与桌面 OpenGL  
兼顾无 Vulkan 手机的 GLES 硬件渲染

调研日期  2026年11月21日    ·    版本 1.0

## 结论

**建议采用按设备能力分级、VK 与 GL 独立选路的架构。gfxstream 是 Vulkan 路线的优先验证对象，也是 GLES 路线的候选组件；它与 GL4ES 的组合尚不能被确认是覆盖各种手机的现成最优解。**

已找到真实的源码基础：gfxstream 无 VM 的 Kumquat 通道、GLES-only 测试、Android 原生 EGL/GLES 后端，以及 gVisor systrap 的普通共享内存映射。但也定位到明确缺口：双向 FD、GPU 资源语义、Linux 窗口接入、Android 呈现，以及仅 GLES2 手机的后端覆盖。[S04–S19]

| 设备条件 | 建议验证的能力 | 当前结论 |
| --- | --- | --- |
| Vulkan 可用 | guest VK；GL 优先考察 Zink，也可独立走 GLES | 须验证虚拟 ICD 的功能、内存与 Zink 要求 |
| 无 Vulkan且 GLES3 合格 | Mesa VirGL 或 GL4ES＋gfxstream GLES | 不依赖 Vulkan 的路径有源码基础；尚未跑通本组合 |
| 仅 GLES2 | GL4ES＋真正支持 GLES2 的转发后端 | 存在明确覆盖缺口；需要单独开发与验证 |

**固定前提：你已经完成 gVisor 的 Android 移植，后端使用 systrap。**本报告不重新论证运行时能否启动，也不要求改用 KVM。GL 指桌面 OpenGL；宿主 GLES 是实现工具，不是对 GL 需求的替换。

本次完成的是公开资料与固定源码审计，未编译你的项目、未连接手机、未执行端到端或性能测试。因此可以给出有依据的候选路线、已定位阻塞和准入顺序，不能保证“实施不会再遇到问题”，也不能给出未经测量的性能百分比。

## 01 需求边界与前述判断的修正

产品目标为：在具备相应能力的手机上提供 guest Vulkan 和桌面 GL；手机没有 Vulkan 时，仍有基于原生 GLES 的 GL 硬件加速路线。无 Vulkan 手机不要求硬件执行 Vulkan。高性能和跨厂商适配优先于统一采用一个组件。

未指定的桌面 GL 版本、应用集合与最低 Android 版本，作为验收变量保留。报告不擅自把需求扩大成“任意手机完整 GL4.6”，也不把少数旧游戏可运行等同于全部桌面 GL 可用。同 ISA 执行作为图形开销比较基线；若应用另需 CPU 指令集转译，应单独计量。

| 前述判断或常见推断 | 审计后的结论 | 依据 |
| --- | --- | --- |
| 把宿主 /dev 挂入即可 GPU 直通 | gVisor 仍需实现 ioctl、FD、地址空间和 mmap 语义；挂载路径本身不完成代理。 | S14–S16、S32 |
| gfxstream 只提供 VK，或 GLES 必须有 VK | 有原生 GLES 路径，Vulkan 初始化受开关控制。 | S04–S08 |
| Linux guest 必须有真实 virtio GPU | Kumquat 提供无 VM 通道；无需据名称推断真实 virtio 设备。 | S04、S12、S13 |
| GL4ES 接 gfxstream 就覆盖所有手机 | GL4ES 有功能范围限制；现有 native GLES 后端要求 ES3。 | S01–S03、S07 |
| 共享内存可用就等于 GPU 零拷贝 | CPU 共享页、GPU 分配、AHB、native fence 是不同对象。 | S15–S20、S29 |
| 有 Vulkan 就能让 Zink 提供所需 GL | 必须检查 guest ICD 的实际特性；VK 和 GL 可独立选路。 | S21 |
| 现成 NDK 目标等于现成 Android APK | Bazel 入口存在，但 native-window 选择落入 stub，仍有接入工作。 | S09、S10 |
| 已有案例能证明当前最优 | 公开个案缺少本项目同机同语义对照，不能形成通用速度排名。 | S26–S28、S31 |

### 本报告的证据等级

**源码确认**：能定位到函数、构建目标或测试代码。**外部实践**：作者或上游公开的实现与结果，使用环境不等同于本项目。**设计建议**：由证据推导的接入方案。**待实测**：编译、驱动兼容、功能正确性、呈现和性能，均需目标机验证。文中的验证步骤全部是建议，未标记为已执行。

## 02 建议架构与后端选择

以 Android 宿主图形服务承接原生 Vulkan / EGL / GLES，guest 安装匹配 Linux ABI 的图形前端。共享内存承担命令与暂存数据，控制通道承担建连、资源句柄和通知；Surface 及最终显示资源优先由宿主管理。这是待验证的总体设计，不是已经提供的完整发行包。

| 应用入口 | guest 路径 | 宿主执行 | 选择条件 |
| --- | --- | --- | --- |
| Vulkan | gfxstream Vulkan ICD＋Kumquat | gfxstream → 系统 Vulkan | 虚拟 VK 功能、映射、同步与呈现通过 |
| 桌面 GL | Mesa Zink → 同一虚拟 VK | 同上 | guest ICD 满足目标 GL 的 Zink profile |
| 桌面 GL | Mesa virpipe / VirGL → vtest 或适配通道 | virglrenderer → 系统 EGL/GLES | GLES3 与实际所需扩展合格 |
| 旧桌面 GL 应用 | GL4ES → gfxstream guest GLES/EGL → Kumquat | gfxstream → 系统 EGL/GLES | GL4ES 覆盖应用；宿主满足 ES3 及 EGL 条件 |
| 仅 GLES2 设备上的有限 GL | GL4ES → 专门适配的 GLES2 proxy | 系统 EGL/GLES2 | 独立原型通过；目前无已验证的通用组合 |

### 选择逻辑

- 先检查 Vulkan 路线能提供什么，再独立检查 GL 采用哪个后端。若 VK 可用但不满足 Zink，仍可提供 VK，GL 使用已通过验证的 GLES 路线。
- 没有 Vulkan 时，直接选择 GLES 路线；不把 ANGLE→Vulkan 或 Zink 当成该档的必备环节。
- GLES3 档至少保留 VirGL 与 GL4ES＋gfxstream 的对照原型。前者优先考察通用桌面 GL 兼容，后者考察目标旧 GL 应用的兼容和性能。这个顺序不是速度排名。
- GL 后端宜在进程启动时选择。GL4ES 与 Mesa 的同名 libGL/EGL 分发需要清晰安装与装载规则；不承诺在任意存活 context 中透明切换。

若应用需要 GL/VK 之间共享图像、外部内存或同步对象，要单独验证对应扩展和句柄互操作。VK 与 GL 各自能画图，不等于两者可直接共享资源。跨厂商统一的目标是使用公开图形 API；设备能力检测、驱动兼容措施和测试矩阵仍然必要。[S07、S21、S29]

## 03 gfxstream GLES 已确认的基础与缺口

### 无 Vulkan 路线确有源码基础

固定 gfxstream 版本中，renderer flags 决定 features.Vulkan；FrameBuffer 的 Vulkan dispatch 与 VkEmulation 初始化位于该功能分支。原生 EGL-on-EGL 后端能够装载系统 libEGL.so、libGLESv2.so 并绑定 GLES。因此，从架构和初始化分支看，宿主 Vulkan 不是 GLES 转发的必需条件。[S06、S07]

测试 gfxstream_end2end_gl_tests.cpp 存在 with_gl=true、with_vk=false 参数，涵盖 pbuffer、window surface、swap 等；配套设置 VIRTGPU_KUMQUAT=1 并启动 gfxstream-gles capset。默认测试环境保持 host 驱动配置，ANGLE→Vulkan 是另选环境。这比只找到库名更强，但仍不是本次在无 Vulkan 安卓手机上跑成功的记录。[S04、S05]

### 现有组件能够复用

| 组件 | 已核实入口 | 仍需落地 |
| --- | --- | --- |
| guest 编解码 | libEGL_emulation.so、libGLESv2_emulation.so 的 Bazel 目标及测试源码中的动态装载 | 目标发行版与 CPU ABI、依赖打包、应用装载 |
| 无 VM 通道 | Kumquat，VirtGpu 抽象下的 userspace IPC | gVisor 双向 FD、实际 blob 类型、同步与清理 |
| Android backend | NDK 工具链配置和 //host:gfxstream_backend | 实际编译、ELF 依赖、API level、宿主进程接入 |
| Android native window | Soong 使用真实 Android 实现；公共 ANativeWindow 调用 | Bazel Android 选择需接入该实现，或提供自己的 presenter |

### 已有两个具体限制

**宿主 GLES3 门槛。**EglOsEglDisplay::queryConfigs 要求 EGL_OPENGL_ES3_BIT，createContext 固定请求版本 3。外层 GLES2 枚举和 validateGles2Context 不能抵消下层要求。原样不能把仅 GLES2 手机列为覆盖；只修改版本数字也不是完整适配。[S07]

**构建入口与显示入口不等价。**检查到的 Bazel native-window 目标在 Android 上落入 stub，createSubWindow 返回 0；Soong 另有 native_sub_window_android.cpp。问题可定位，有复用实现，但尚未证明完整 APK 或服务已可运行。[S09、S10]

原生 GLES 还要求具体 EGL 能力，例如 EmulationGl 检查 EGL_KHR_gl_texture_2D_image。首次原型应记录真实驱动与扩展，并保证没有意外使用 ANGLE Vulkan 或软件渲染。[S08]

## 04 桌面 GL 兼容范围与 GLES2 覆盖

### GL4ES 解决什么

GL4ES 的定位是把桌面 GL1.5/2.1 风格调用转换到 GLES1.1/2.0，包含固定管线与部分 shader 适配。其 loader 允许通过 LIBGL_GLES、LIBGL_EGL 指定下游库，因而接入 Linux 版 gfxstream guest 库有真实接口基础。[S01–S03]

它仍有 shader 转换、FBO、纹理和读回等功能限制。版本字符串或“某游戏可运行”不能证明完整 OpenGL 版本符合性，更不能推导出 GL3/4 全覆盖。把 IPC 做得更快不会补齐上层缺失语义。[S01、S02]

### 连接两个库以后还有窗口层

gfxstream guest eglCreateWindowSurface 使用 ANativeWindow helper、gralloc buffer、dequeue/queue 和 fence；测试中的 emulated native window 并不等于生产 Linux X11 Window。需要 GLX/EGL drawable 到远端 surface/resource 的映射，或相应平台桥接。guest glibc 库与 host Bionic 系统驱动分属两侧，不以直接交叉 dlopen 解决 ABI 问题。[S11、S12]

### 仅 GLES2 的手机不能被现有组合自动覆盖

| 组件 | 本次确认的边界 | 对 GLES2 档的结论 |
| --- | --- | --- |
| GL4ES | 确有 GLES2 输出 | 可作为桌面 GL 兼容前端 |
| gfxstream 原生 EGL/GLES | 配置和 context 均要求 ES3 | 原样不能充当 ES2 后端 |
| 当前检查的 virglrenderer | 初始化必需 UBO；特性表给出 GLES3 门槛 | 不能依据旧 GLES2 文档认定可用 |
| 当前 Gladio server | 明确创建 GLES3 context | 不能作为 ES2 兜底 |

**可研究的补齐方向是 GL4ES＋真正的 GLES2 转发后端。**在 host GLES2 context 中执行 shader 与绘制，GPU 仍负责渲染，不因缺少 Vulkan 自动变成软件渲染。可选择审计改造 gfxstream 的 GLES2 子集，或实现受限 proxy；两者都是额外工程，当前未有本组合的成功验证。

该后端必须覆盖目标程序实际使用的数组/指针编码、对象生命周期、buffer 与纹理、查询回包、错误与同步、多线程 current context、窗口生命周期。所谓最小实现只能针对明确应用集合；不能借此承诺任意现代 GL。若“各种手机”包括 GLES2-only，这一分支应在主线投入前完成准入原型。[S01、S07、S24、S25]

## 05 无 Vulkan 时的候选比较

无 Vulkan、GLES3 合格的设备，应同时审查 API 兼容和传输成本。单纯追求所有设备都使用一个 renderer，会掩盖不同 GL 前端的能力差异。以下是优先验证次序，不是未经测试的性能名次。

| 方案 | 选择它的理由 | 主要限制与工作 |
| --- | --- | --- |
| Mesa virpipe / VirGL → Android virglrenderer | Mesa guest 路径真实存在；Termux 有原生 GLES 的 Android NDK 打包实践，适合先考察泛用桌面 GL | 宿主特性限制 GL 能力；仍要验证 gVisor FD、vtest 传输、纹理发布与高效显示 |
| GL4ES → gfxstream GLES | 已有 GLES 编解码与 Kumquat，可与 VK 路线复用部分基础设施；适合目标旧 GL 应用 | GL4ES 语义范围、gfxstream ES3 下限、GLX/WSI 及 Android 平台接入 |
| Gladio → Android GLES server | 公开 client/server 和 Winlator 集成，具备旧游戏方面的实践价值 | 针对特定应用；ES3、GLX/X11/JNI 集成；默认同步语义须审计 |
| GL4ES → 定制 GLES proxy | 可围绕明确应用和 GLES2 设备做精简；host 直接 GPU 呈现有设计空间 | 需要长期维护 API 语义和协议；没有证据证明先自写就更快或更省 |
| ANGLE 等 GLES 实现 | 可用于特定驱动兼容和对照 | 本身不把任意桌面 GL 变为完整实现，也不自动提供 gVisor 跨界通道 |

### VirGL 的证据与边界

Termux 的 virglrenderer-android 打包定义提供 1.3.0 的 NDK 构建与 virgl_test_server_android 产物；相应 patch 默认采用 EGL surfaceless＋GLES。其可选 ANGLE 模式不代表原生 GLES 路线必需 Vulkan。[S23]

检查到的 vrend_renderer.c 在缺少 feat_ubo 时初始化返回 EINVAL，特性表将 UBO 关联到 GLES3。旧文档中的 GLES2 描述不足以证明当前纯 GLES2 host 可用。通过初始化也不等于支持目标完整 GL 等级，必须以真实 caps 和应用验证为准。[S24]

### 为什么不能凭游戏 FPS 选择 Gladio

所查 Gladio server 默认定义 SKIP_GL_FINISH，handler 因而跳过实际 glFinish 后回复 client。其 README 面向旧 OpenGL 游戏，并说明 WineD3D 兼容有限。比较之前必须恢复或对齐同步语义、画质和工作量；固定 GL3.3 字符串与默认 FPS 都不能单独证明完整兼容或更低开销。[S25]

## 06 Vulkan 与 Zink 路线

### 优先验证 gfxstream Vulkan

有可用系统 Vulkan 的设备，可以以 guest gfxstream ICD＋Kumquat＋host gfxstream 为 Vulkan 原型起点；在这条虚拟 ICD 之上再验证 Mesa Zink，向桌面 GL 应用提供符合实际能力的接口。Kumquat 的无 VM 接入避免了“必须先造真实 virtio-gpu 内核设备”这个错误前提。[S12、S13、S21]

实际 guest VK 支持范围取决于宿主驱动、gfxstream 的编码与解码、特性暴露、内存和同步实现，不能透传未经验证的所有宿主扩展。若某些 VK 功能不满足 Zink 对目标 GL 等级的要求，保留可用 VK，并让 GL 走合格 GLES 路线。

### Zink 的检查对象必须是 guest ICD

Mesa 文档把 Zink 的 GL 功能等级与实际 Vulkan driver 能力关联，并提供 VP_ZINK_requirements.json 与 zink_check_requirements。宿主能创建 VkInstance、显示 Vulkan 版本号，均不是充分条件；应对最终 guest ICD 运行相应版本的检查，再验证目标 shader、格式和同步行为。[S21]

### 最容易被低估的是内存语义

- 分别处理 device-local 图像、host-visible buffer、持久映射、非 coherent 内存的 flush/invalidate，以及 GPU 完成后 CPU 读回。
- 普通 memfd 适合命令与暂存数据，但不能直接当成任意 VkDeviceMemory。是否可共享由导出句柄类型、宿主驱动和映射/缓存语义共同决定。
- AHardwareBuffer 是 Android 资源互操作机制，不是任意 Vulkan 分配的通用替代。保持显示图像在 host 可简化呈现，但无法免除应用所需 vkMapMemory 语义。
- 首次离屏测试同时覆盖上传、绘制、结果读取和资源销毁；只跑一个不映射的 triangle 会漏掉关键阻塞。

### Venus 保留为满足条件时的对照组

Mesa 的 Android Venus 要求包括 Vulkan1.1、VK_EXT_external_memory_dma_buf、VK_EXT_image_drm_format_modifier、VK_EXT_queue_family_foreign；文档还明确其 vkMapMemory 路径依赖实现行为，不保证所有满足扩展的驱动都可用。vtest 能避免真实 virtio 内核驱动要求，但不能消除内存条件。[S22]

因此不应先验宣称 Venus 一定不可用或更慢。先按驱动扩展和内存行为筛选，再对合格设备比较。对于跨手机的产品，gfxstream 和 Venus 都需明确支持列表及失败回退；本报告没有两者在本项目中的同机测试结果。

## 07 systrap 下的通道与 FD 边界

**普通 CPU 共享映射与可桥接通知在上游有明确实现路径，未发现这一层阻断图形代理的必然障碍。**实际 GPU 资源、协议 FD 与呈现仍须分别准入。下述上游行为用于核对你的 port，不代表你已移植的版本一定仍有相同缺口。

### 普通 host memfd 可真正共享

核实的路径是：host 通过 SCM_RIGHTS 发送普通文件 FD，Sentry 使用 host.NewFD 接收，host 文件 ConfigureMMap / Translate 返回可映射 backing，再由 systrap MapFile 取得 DataFD 并执行 host MAP_SHARED 映射。因此 CPU 命令 ring 和普通 staging 可共用实际页面，无需每次 guest 内存读写都让 Sentry 复制。[S15]

这不表示系统调用免费：通知、阻塞等待、FD 操作仍经过相应边界。批量提交、共享 ring 和正确通知能降低频率；应以测量确定批大小及等待策略，避免每个 GL 调用一次往返。

### 上游 FD 接收与发送并不对称

固定 gVisor 的 HostSender.Send 在 controlMessages.Rights 非空时返回错误，意味着 host UDS 的 guest→host SCM_RIGHTS 不是现成透明路径。另一方面，EventFileDescription.HostFD 已能把内部 eventfd 转为真实 host-backed eventfd，保留计数；内部转换存在不代表 sendmsg 已接通它。[S14、S16]

核查到的 Kumquat vendored client 在 transfer_to_host / transfer_from_host 中创建 event pair，guest 保留 waiter，将 signaler 随 CmdWithHandle 发给 host；Linux 实现采用 eventfd 和 SCM_RIGHTS。因此不能笼统假设协议所有 FD 都只由 host 单向分配。[S17]

**版本边界：**该 client 来源于 gfxstream 所固定 rutabaga 内的 vendored Mesa；gfxstream Bazel 另固定一份 AOSP Mesa。本次未取得后者精确 client 文件，不能声称两份实现逐行相同。最终构建前须核对实际 client 的 FD 方向与类型。[S12、S17]

### 推荐接入方式

- 先在既有 port 上核对受控 eventfd 导出与 host-backed FD 传递；优先复用现成协议，限定对象类型、复制/关闭和失败清理。
- 若不采用 FD 导出，host 分配通知对象、guest 只回传资源 ID 是可设计的替代，但会改协议，不能说现有 Kumquat 原样支持。
- 准入测试必须覆盖建连、create、map、transfer、fence、destroy，以及对端异常退出；socket ping 远远不够。

## 08 内存类型与同步不能混为一谈

| 对象 | 可复用基础 | 必须单独确认 |
| --- | --- | --- |
| 普通 CPU 共享文件 | host regular file → systrap MAP_SHARED | 页生命周期、大小/权限、关闭与重映射；老系统替代对象是否仍为 regular file |
| eventfd 通知 | host eventfd 导入；内部 HostFD 转换 | guest→host 发送桥接、epoll、计数与关闭语义 |
| GPU blob 或 DMA-BUF | renderer 可能导出实际资源 handle | FD 类型、mmap、ioctl、缓存和资源寿命；不是任意普通文件 |
| AHB / native_handle | Android 有正式 EGL/VK 互操作 API | 可能包含多个 FD 与元数据；跨进程传递和导入协议 |
| EGL native fence / sync_file | 用于 GPU 或显示完成依赖 | 与 eventfd 不是同一对象；导入导出、等待、所有权 |
| guest 与 host futex | 可共享被检查的数据页 | 双方等待队列不同，不能假设跨边界 wait/wake 互通 |

上游 generic host ConfigureMMap 只接受 S_IFREG；收到某个 GPU FD 并不让其自动拥有完整 mmap 或 ioctl 行为。ashmem 字符设备、DMA-BUF 和 native fence 的处理也不能从普通 memfd 类推，需按实际对象接入。[S15、S16]

gVisor guest futex 通过 Sentry 的 futex.Manager 等待和唤醒，native host 则进入 Linux 等待队列。共享页面不自动合并两套队列。跨边界 pthread process-shared 条件变量也不能据此假设可用。此限制针对设计中的同步选择，不意味着已确认的 Kumquat eventfd 路径有 futex 缺陷。[S20]

### AHB 支持需要沿整条链审查

gfxstream 中存在 Android AHB 外部内存后端；Android 官方也有 AHardwareBuffer 的跨进程与 EGL/Vulkan 互操作 API。但所查 rutabaga handle 可区分 AHB 元数据与一般 GPU handle，Kumquat 的某些资源导出路径仍转换到一般 handle。不能从 renderer 支持 AHB 推导出当前 Kumquat＋gVisor 已完整序列化和导入 AHB。[S18、S19、S29]

应针对最终锁定版本逐条记录：谁分配、传的是何种对象、谁可 mmap、谁负责 cache flush、何时 GPU 完成、何时可复用和关闭。尽量让显示用 AHB 留在宿主，guest 使用资源 ID；对真正需要 guest CPU 映射的 Vulkan 分配，仍需独立解决正确共享或受支持的显式传输。

替代实现必须保持 guest 暴露的 Vulkan memory properties，以及 map、flush、invalidate 和同步语义；不能把需要共享或 HOST_COHERENT 语义的映射任意改为提交时拷贝。

不要依赖从某款手机的 AHB native_handle 中取出“第一个 FD”就通用 mmap 的捷径。NDK 的公开资源接口与设备内部分配布局是不同抽象层；单机成功不足以证明可适配不同厂商。

## 09 Linux 窗口到 Android 屏幕

### 离屏成功还缺什么

Linux 应用使用 GLX/X11、EGL 或 Wayland 的窗口与 surface；Android 最终呈现使用 Surface / ANativeWindow。代理必须维持两侧 drawable、buffer、尺寸和完成状态之间的映射。测试 helper 能创建 window 不能证明桌面窗口已接入。[S10、S11]

建议首个显示原型采用单个 guest 窗口对应一个宿主目标，先证实完整帧生命周期，再扩展到完整桌面合成。避免一开始同时承担 X server、多个窗口、跨进程图像共享和 renderer 移植全部复杂度。

| 设计路径 | 适用价值 | 限制与验证 |
| --- | --- | --- |
| 宿主持有 EGLSurface 并呈现 | 不依赖 Vulkan；可让纹理/FBO 留在 GPU，必要时用 GPU 绘制到窗口 | 需 renderer 发布 color buffer 的接口、共享 context 或受支持图像导入；仍可能有一次 GPU blit |
| AHB＋SurfaceControl buffer 提交 | 满足系统版本和互操作能力时，可减少显示复制；AVF 公开实践可参考 | 需要 buffer 使用标志、格式与 acquire/release fence；不是所有旧 Android 的统一入口 |
| CPU 读回再传到窗口 | 便于早期验图或诊断 | 不作为高性能正常呈现路径；若生产必需，必须量化并重新评估路线 |

AHardwareBuffer 的 NDK API 从 API26 提供，ASurfaceControl 相关基础接口从 API29 提供，具体函数还要检查其自身版本标注。不能把较新的 AHB / SurfaceControl 链路作为旧手机必备前提；使用系统 EGLSurface 的 GPU 呈现是可评估的更宽覆盖方案。[S29、S30]

### 呈现协议必须定义的生命周期

- create / resize / destroy、窗口代次、buffer 空闲与占用状态，防止重用仍在显示或 GPU 写入的资源。
- acquire / render complete / present / release 的依赖与 fence 所有权，禁止用 CPU 通知直接冒充 GPU 已完成。
- Android Surface 丢失、后台恢复、context/device 丢失、renderer 崩溃时的取消和重建。
- guest GLX 或 Vulkan WSI 的 swap/present 完成语义；只收到协议 ACK 不等于显示完成。

Google 的 AVF 公开材料说明 Android host 的 gfxstream、AHB 和低复制显示已有工程实践；这是可复用设计的正证。其系统集成、VM 和权限条件不同，不能据此认定本项目的 systrap 服务或普通 APK 已原样打通。[S31]

## 10 性能证据与优化重点

### 目前不能给固定开销百分比

未找到足以证明“Android 手机＋用户 systrap port＋本报告完整链路”性能的同机同语义基准。本次也未实测。gfxstream 的 ring、线程与 Vulkan/GLES 编解码提供优化基础，实际结果仍受调用颗粒、GL 转换、GPU 资源、通知、同步与显示影响。[S34]

| 公开证据 | 可说明的事情 | 不能推出 |
| --- | --- | --- |
| gfxstream issue 201 | 作者在 ARM 定制 VMM / Android guest 场景报告过 Vulkan 配置变化引起明显差异 | 不是本项目、无完整原生手机基线；不能据此判定 Venus 或 gfxstream 通用更快 |
| gfxstream issue 198 | Windows 宿主个案说明内存类型与等待路径可能影响 CPU / FPS | 硬件和虚拟化路径不同，不能换算为 Android systrap 开销 |
| gfxstream issue 202 | 原生 GLES 功能与维护方向有明确讨论 | 作者的性能感受不是跨设备、同等语义的对照试验 |
| AVF 公开 Android 实践 | AHB、缓存一致性和避免显示复制具有工程价值 | 没有给出本方案的统一 native-vs-guest 性能证明 |

### 优先处理真实的大头

- 避免每个 draw 或状态设置都触发一次同步 RPC；保持命令批处理、对象句柄和可验证的状态缓存。
- 为上传、持久映射、读回分别设计路径；不能把所有资源都落到最保守、最慢的内存类型。
- 对 glGet、query、glFinish、fence wait 等同步点单独测量；不通过删除语义换取无法比较的 FPS。
- 正常显示让图像留在 GPU；把编码/解码、systrap 通知、driver CPU、GPU 渲染和合成等待分开观测。
- 手机需测持续负载的温度、功耗和掉帧；短时跑分不代表稳定体验。

一个量级示例：1920×1080 的 RGBA8 帧在 60fps 时，单份像素数据约 0.498 GB/s；若每帧 CPU 读回后再上传，仅这两次数据量就约 0.995 GB/s，尚不计额外复制、对齐与缓存开销。这是按像素尺寸计算的示例，不是设备实测带宽。

帧率由流水线瓶颈决定，不能简单把各阶段时间相加预测。GPU 很重的负载可能掩盖 CPU 编解码成本；小 draw、频繁查询、纹理流式上传则可能暴露它。必须按目标应用结构比较，不能只测一个场景。

## 11 先行验证与停止条件

以下验证用于尽早发现做不下去的环节，**本次均未执行**。不按固定周数承诺工期；每关以明确产物决定是否继续。已有 gVisor port 不在重新验证范围。

| 关卡 | 最小实验与通过证据 | 失败后的决定 |
| --- | --- | --- |
| G0 设备与原生能力 | 记录型号、GPU、Android/driver、GLES/EGL/VK 特性；建立原生等价图形负载基线 | 划分 VK、GLES3、GLES2 档，不用厂商品牌替代能力判断 |
| G1 宿主 renderer | Android 加载候选 renderer；GLES 路线关闭 VK/validation，确认系统 GLES 硬件驱动；离屏 shader/纹理正确 | 先排构建、EGL 扩展或 renderer 下限；不投入 guest 桌面接入 |
| G2 真实资源通道 | systrap guest 经实际 Kumquat / vtest：connect → create → map → transfer → fence → destroy；双向 FD、epoll 与异常退出 | 定位 port 的 FD 导出、对象包装和通知；仅 socket 成功不通过 |
| G3 API 语义 | 先 guest GLES/VK；再 GL4ES、VirGL、Zink；目标 shader、格式、查询、共享 context、映射与同步结果正确 | 停止不满足目标应用的前端；不靠改版本字符串进入下一关 |
| G4 Android 呈现 | 单窗口 GPU 呈现，明确无正常帧 CPU 往返；resize、后台恢复、丢失/销毁稳定 | 修 presenter / WSI；若仅能读回，量化后决定是否更换路线 |
| G5 性能与跨机型 | 同语义 A/B、持续负载、多 GPU 家族；保存帧时间、CPU/GPU、功耗与正确性记录 | 按应用选胜出路线；若目标不满足，收缩支持范围或继续专项优化 |

### 需要提前加上的两项

**GLES2 是硬需求时，G1 就做 GLES2 后端小样。**不要等主线完成后才发现现有 gfxstream / VirGL / Gladio 都要求 ES3。先验证有限应用的 GLES2 调用集、原生驱动和 GPU 呈现，再决定扩展或收缩覆盖。

**Vulkan 的 map/flush/invalidate 在 G2–G3 就验。**不要把所有映射内存问题留到复杂应用接入。包括需要 guest CPU 访问的实际 GPU blob，不能只用普通 memfd 模拟后宣布通过。

每关产物至少包含锁定的源码与构建参数、能力日志、最小复现程序、结果图像或数据校验、错误与资源清理日志。这样得到的是可复验结论，后续驱动更新也能定位回归。

## 12 验收矩阵与公平的性能比较

### 先确定可被验证的支持范围

每个设备档记录：暴露的 VK/GL 版本与扩展、目标应用集合、限制项、实际后端和可复现结果。没有目标机数据时，不填写“兼容全部手机”“接近原生百分比”或“完整某 GL 版本”。

| 测试维度 | 至少覆盖 | 要排除的误判 |
| --- | --- | --- |
| 设备能力 | 无 VK 的 GLES3 设备；仅 GLES2 设备若在范围内；VK 合格与 Zink 不合格分支 | 用新机上关闭 VK 的测试代替全部旧机驱动覆盖 |
| GPU 家族 | 目标市场实际存在的 Adreno、Mali，以及需要覆盖的 PowerVR / 其他家族 | 仅高通成功后称跨厂商 |
| API 正确性 | 固定管线、目标 GLSL、FBO/纹理格式、query/sync、共享 context、VK 映射 | 版本字符串、三角形或平均 FPS 代替功能符合性 |
| 负载类型 | draw-call / GPU / 上传 / 同步各自受限；目标真实应用 | 只用 GPU 重负载隐藏 CPU 转发成本 |
| 生命周期 | 多线程、同时使用 VK/GL、窗口变化、后台恢复、对端退出 | 只测正常一帧，不测资源回收与死锁 |
| 呈现与稳定 | 离屏与最终显示分开；长时帧时间、温度、内存/FD 增长 | 固定刷新率封顶 FPS 隐藏开销；短跑掩盖降频 |

### 对照分层

第一层用 host 原生 GLES/VK 的等价图形负载衡量设备上限；第二层在可行的同机环境中运行相同转译与 renderer，隔离 gVisor 通道成本；第三层才是完整 systrap guest。原生 Android 不能直接运行的 Linux 桌面程序，可使用同一渲染 trace / 场景，而不是把不同程序的 FPS 混比。

记录 P50/P95/P99 frame time、CPU 时间、GPU 时间与等待、上传/读回字节、唤醒次数、内存与 FD、温度/功耗；对比必须保持分辨率、画质、同步语义、帧数及热状态一致。GL4ES、Gladio 等兼容设置应随结果归档。

### 性能门槛是产品约定

在有原生基线后，对各应用约定可接受的 P95 帧时间、额外 CPU、功耗与持续运行稳定性。若团队要用一个比例作为阶段门槛，应明确它是目标而非本报告测得的收益。先通过正确性，再以这些预算挑选 VirGL、GL4ES＋gfxstream 或 VK/Zink。

## 13 实施边界与为什么不直接挂设备

### 建议拆成四个可独立验收的模块

| 模块 | 交付责任 | 明确边界 |
| --- | --- | --- |
| guest 图形前端 | 匹配 ABI 的 ICD、Mesa/Zink 或 GL4ES；启动时选择库；GLX/EGL/WSI | 按实际能力暴露接口；避免前端库装载冲突 |
| systrap 图形通道 | 受控 socket/FD、普通共享映射、eventfd 桥接及生命周期 | 不将任意 host GPU FD 视为可直接透传 |
| Android renderer | 系统 Vulkan/EGL/GLES 调用、能力探测、资源与同步 | 不依赖单厂商 ioctl；具体部署权限按现有 port 集成验证 |
| 宿主 presenter | Surface、窗口映射、buffer 发布、GPU 呈现与恢复 | 避免正常帧 CPU 读回；互操作和 fence 有明确协议 |

可以先复用 gfxstream/Kumquat 与 VirGL/vtest，把适配点封装在清晰边界。并不要求首版自写所有协议，也不要求多个服务始终常驻；实际进程拆分按库冲突、线程和资源寿命决定。普通 APK 可作为部署目标之一，但本次没有把你未说明的权限条件假定为已满足。

### 挂载 /dev 解决的是名称可见性

gVisor 接管 guest 系统调用与文件语义。即使设备节点在 guest 路径下出现，ioctl 内的用户指针、嵌套结构和 FD、mmap 与内存注册仍需按 Sentry/host 边界处理。NVIDIA nvproxy 正是识别受支持驱动 ABI、复制或转换这些参数并调用 host 驱动；它并不是只挂一个节点。[S32]

当前官方 gVisor 文档已列出 CUDA、Vulkan 和视频工作负载，不应继续笼统称 nvproxy“只支持 CUDA”。但它针对 NVIDIA 特定设备与驱动 ABI；不能自动解决 Android 不同 GPU 厂商。官方兼容说明也没有承诺任意硬件设备文件的通用透传。[S32、S33]

若逐厂商实现类似 KGSL 或其他设备代理，还要面对各驱动的内存、ioctl 和用户态依赖。对于你的跨手机目标，宿主原生 Vulkan/GLES 作为接口边界更有利于控制适配面。这个选择降低厂商专用内核 ABI 的依赖，不消除 API 特性差异和驱动缺陷。

## 14 立项建议与未闭合事项

### 建议推进到受控原型阶段

已确认足够多的真实组件与接入点，值得继续验证 API 级代理。建议把 Vulkan＋Zink 和无 Vulkan 的 GLES3 路线作为两项并行原型；GLES3 路线同时比较 Mesa VirGL 与 GL4ES＋gfxstream。仅 GLES2 若属于硬性覆盖要求，单独原型必须提前。

**不能批准的承诺是：现在直接采用 gfxstream＋GL4ES，就已得到所有手机通用、完整桌面 GL、低开销且当前最优的方案。**本次源码审计已找出反例与未接通边界。把这些问题提前变成准入条件，才有助于避免在窗口和产品层投入之后被底层阻塞。

| 未闭合事项 | 当前状态 | 最早关闭方式 |
| --- | --- | --- |
| 实际用户 port 的双向 FD | 未查看用户源码；上游有明确 guest→host rights 缺口 | 核对已有实现，G2 跑真实资源协议 |
| gfxstream 实际 AOSP Mesa client | 锁定 revision 与构建路径已查；精确 client 文件本次未取得 | 取最终依赖树，审计 FD 类型/方向与关闭路径 |
| Android 完整构建及加载 | 有 NDK 入口与可定位 window stub；未执行构建 | G1 产出 ELF/APK 或服务并在目标权限环境加载 |
| 无 VK 手机的目标 GL 应用 | 有原生 GLES 源码链；未做本组合实机验证 | G1–G3 证明真实驱动、功能与同步 |
| GPU 内存及最终显示 | AHB/backend 基础存在；全链路未证明 | G2 映射，G4 GPU 呈现与资源回收 |
| 仅 GLES2 的全链路 | 现成候选存在 ES3 下限；尚无已验证覆盖 | 单独 GLES2 proxy 或系统改造原型 |
| 低开销与最优选择 | 没有本项目同机同语义基准 | G5 以应用正确性与性能预算选路 |

### 上游维护也应进入决策

gfxstream issue 202 的维护者讨论表示，直接 GLES 3.2 扩展需要使用方承担实现与维护，并提到此前 GLES3.1 的残余 CTS 问题；更积极的方向是 ANGLE＋gfxstream Vulkan。这个方向无法覆盖你的无 Vulkan 档，因此选用 direct GLES 时要把测试和维护成本纳入长期方案。[S26]

最终支持矩阵应允许“同一手机 VK 用 gfxstream、GL 用另一路径”，并随验证结果收敛。所谓当前最佳选择，应是对明确机型与应用约束的可复现结论；目前的研究支持的是这一选型方法与候选集合。

## 附录 A 固定版本与复核入口

正文 [Sxx] 指向后续来源目录。源码链接优先固定 revision；在线文档与 issue 以 2026年11月21日查阅状态为准。不同项目的 pin 不可当成一个天然匹配的发布版本，落地时应记录最终依赖树及所有补丁。

| 组件 | 本次检查版本或 revision |
| --- | --- |
| gVisor | 5cb488520632dd31d4fde576fbb41a76224bb953 |
| gfxstream | 5c921810f47e4075b282ec505a13ff29f1afedf1 |
| gfxstream 锁定 Rutabaga | 9f22cc994019486a03086992609c0aa4769ae4b0 |
| gfxstream 锁定 AOSP Mesa | 6e4a77089e1db6cb6269ec694de3a1a131f96689 |
| GL4ES | 8b1a3da5d2331d0f88b70be25963182d46eed857 |
| virglrenderer 门槛源码 | 6a13f8f910f30b367d5ffa85684604ed355cf35a |
| Termux 打包定义 | d5ea51b1d85f1073192fb4b7d927476c063e29fd；包版本 1.3.0 |
| Gladio client | 3861b0a6ed290adce2658d01d07db3532d4641e2 |
| Winlator app / Gladio server | a030f552f452158a2db64fdb32b490fa19c0b48d |

### 首次编译可参考的入口

gfxstream 源码提供的候选入口为：bazel build --config=android_arm64 //host:gfxstream_backend。**本报告未执行该命令，不能视为构建已通过。**还需匹配 NDK、API level、依赖下载与 Android native-window 选择；guest 前端和 Rutabaga 服务需分别形成可加载产物。[S09、S10、S12]

### 复核时优先定位的符号

- gVisor：HostSender.Send、EventFileDescription.HostFD、host.ConfigureMMap、systrap.MapFile。
- gfxstream：FrameBuffer::Impl::Create、EglOsEglDisplay::queryConfigs / createContext、eglCreateWindowSurface、KumquatInstance。
- Rutabaga / client：transfer_to_host、transfer_from_host、CmdWithHandle、ResourceCreateBlob、export_blob。
- VirGL：feat_ubo 与 renderer 初始化；Gladio：SKIP_GL_FINISH 与 gd_handle_glFinish。

若未来版本修复了某项限制，应重新跑对应准入测试并更新矩阵，而不是直接继承本报告的通过或不通过判断。报告不把单个源码快照的缺口描述成永久架构限制。

## 附录 B 来源目录

以下均为项目官方仓库、作者仓库、官方文档或一手公开讨论。点击条目内链接可查看原始来源；具体源码版本见附录 A。issue 中的性能数字属于提交者报告，不视为本次复现实验。

### S01  GL4ES 的目标与功能限制

[README](https://github.com/ptitSeb/gl4es/blob/8b1a3da5d2331d0f88b70be25963182d46eed857/README.md)

### S02  GL4ES 配置与兼容选项

[USAGE](https://github.com/ptitSeb/gl4es/blob/8b1a3da5d2331d0f88b70be25963182d46eed857/USAGE.md)

### S03  GL4ES 的下游 GLES/EGL 装载入口

[src/gl/loader.c](https://github.com/ptitSeb/gl4es/blob/8b1a3da5d2331d0f88b70be25963182d46eed857/src/gl/loader.c)

### S04  gfxstream 无 VM GLES 测试与 Kumquat 接入

[GLES tests](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/tests/end2end/gfxstream_end2end_gl_tests.cpp)  ·  [E2E setup](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/tests/end2end/gfxstream_end2end_tests.cpp)  ·  [KumquatInstance](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/tests/end2end/kumquat_instance.cpp)

### S05  测试环境默认 host 与可选 ANGLE/Vulkan

[testenv BUILD](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/common/testenv/BUILD.bazel)  ·  [graphics_test_environment.cpp](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/common/testenv/graphics_test_environment.cpp)

### S06  Vulkan 功能开关与 GLES 初始化分支

[renderer feature flags](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/virtio_gpu_gfxstream_renderer.cpp)  ·  [frame_buffer.cpp](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/frame_buffer.cpp)

### S07  原生 EGL/GLES 后端及明确的 ES3 要求

[egl_os_api_egl.cpp](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/gl/glestranslator/egl/egl_os_api_egl.cpp)

### S08  GL 后端与 EGL 扩展条件

[emulation_gl.cpp](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/gl/emulation_gl.cpp)

### S09  Android NDK 与 host backend 构建入口

[MODULE.bazel](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/MODULE.bazel)  ·  [.bazelrc](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/.bazelrc)  ·  [host BUILD](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/BUILD.bazel)

### S10  Bazel stub 与现有 Android native window 实现

[Bazel source selection](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/native_window/BUILD.bazel)  ·  [stub](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/native_window/native_sub_window_stub.cpp)  ·  [Soong selection](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/native_window/Android.bp)  ·  [Android implementation](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/native_window/native_sub_window_android.cpp)

### S11  guest EGL 对 native window / buffer 的要求

[guest/egl/egl.cpp](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/guest/egl/egl.cpp)  ·  [guest EGL build](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/guest/egl/BUILD.bazel)  ·  [guest GLES build](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/guest/GLESv2/BUILD.bazel)

### S12  Mesa/Kumquat 构建图与实际依赖 pin

[Mesa build integration](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/third_party/mesa/BUILD.mesa.bazel)  ·  [Mesa pin](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/third_party/mesa/mesa.MODULE.bazel)  ·  [Rutabaga pin](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/third_party/rutabaga/rutabaga.MODULE.bazel)

### S13  Rutabaga/Kumquat 无 VM 用途与窗口限制

[项目 README（查阅日版本）](https://github.com/magma-gpu/rutabaga_gfx/blob/main/README.md)

### S14  gVisor host UDS 的 guest→host rights 限制

[transport/host.go](https://github.com/gvisor/gvisor/blob/5cb488520632dd31d4fde576fbb41a76224bb953/pkg/sentry/socket/unix/transport/host.go)

### S15  host FD 导入与 systrap 共享映射

[SCM_RIGHTS import](https://github.com/gvisor/gvisor/blob/5cb488520632dd31d4fde576fbb41a76224bb953/pkg/sentry/syscalls/linux/sys_socket.go)  ·  [host file / ConfigureMMap](https://github.com/gvisor/gvisor/blob/5cb488520632dd31d4fde576fbb41a76224bb953/pkg/sentry/fsimpl/host/host.go)  ·  [DataFD](https://github.com/gvisor/gvisor/blob/5cb488520632dd31d4fde576fbb41a76224bb953/pkg/sentry/fsutil/mmap_cached_file.go)  ·  [systrap MapFile](https://github.com/gvisor/gvisor/blob/5cb488520632dd31d4fde576fbb41a76224bb953/pkg/sentry/platform/systrap/subprocess.go)

### S16  host eventfd 导入与 HostFD 转换

[eventfd.go](https://github.com/gvisor/gvisor/blob/5cb488520632dd31d4fde576fbb41a76224bb953/pkg/sentry/fsimpl/eventfd/eventfd.go)

### S17  所查 vendored Kumquat client 的双向 eventfd

[transfer_to_host / transfer_from_host](https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/third_party/mesa3d/src/virtio/magma-gpu-rs/lib/virtgpu_kumquat/virtgpu_kumquat_impl.rs)  ·  [Linux event pair](https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/third_party/mesa3d/src/virtio/magma-gpu-rs/lib/util/sys/linux/event.rs)  ·  [SCM_RIGHTS transport](https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/third_party/mesa3d/src/virtio/magma-gpu-rs/lib/util/sys/linux/tube.rs)

### S18  gfxstream Vulkan Android AHB 外部内存

[external_memory.cpp](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/vulkan/external_memory.cpp)

### S19  Rutabaga 资源句柄与 Kumquat blob 导出

[Rutabaga handle types](https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/src/handle.rs)  ·  [Kumquat server resource handling](https://github.com/magma-gpu/rutabaga_gfx/blob/9f22cc994019486a03086992609c0aa4769ae4b0/kumquat/server/src/kumquat_gpu/mod.rs)

### S20  gVisor guest futex 等待与唤醒实现

[sys_futex.go](https://github.com/gvisor/gvisor/blob/5cb488520632dd31d4fde576fbb41a76224bb953/pkg/sentry/syscalls/linux/sys_futex.go)  ·  [futex.Manager](https://github.com/gvisor/gvisor/blob/5cb488520632dd31d4fde576fbb41a76224bb953/pkg/sentry/kernel/futex/futex.go)

### S21  Mesa Zink 的实际 Vulkan 能力要求

[Zink official documentation](https://docs.mesa3d.org/drivers/zink.html)

### S22  Mesa Venus 的 Android 条件及映射限制

[Venus official documentation](https://docs.mesa3d.org/drivers/venus.html)

### S23  Mesa virpipe 入口与 Android 原生 GLES VirGL 实践

[Mesa virpipe / vtest guest entry](https://chromium.googlesource.com/external/gitlab.freedesktop.org/mesa/mesa/+/6fe3905a6aeedd70743cd613a4f4c6b1b959c2b2/src/gallium/auxiliary/target-helpers/sw_helper.h)  ·  [Termux build.sh](https://github.com/termux/termux-packages/blob/d5ea51b1d85f1073192fb4b7d927476c063e29fd/packages/virglrenderer-android/build.sh)  ·  [native GLES / optional ANGLE defaults](https://github.com/termux/termux-packages/blob/d5ea51b1d85f1073192fb4b7d927476c063e29fd/packages/virglrenderer-android/0007-Ensure-EGL-GLES-ANGLE-help-and-socket-path.patch.beforehostbuild)

### S24  VirGL UBO 初始化门槛

[vrend_renderer.c fixed revision](https://chromium.googlesource.com/chromiumos/third_party/virglrenderer/+/6a13f8f910f30b367d5ffa85684604ed355cf35a/src/vrend_renderer.c)

### S25  Gladio 定位、ES3 context 与默认 glFinish 行为

[client README](https://github.com/brunodev85/gladio/blob/3861b0a6ed290adce2658d01d07db3532d4641e2/README.md)  ·  [server context](https://github.com/brunodev85/winlator-app/blob/a030f552f452158a2db64fdb32b490fa19c0b48d/app/src/main/cpp/gladiorenderer/src/gl_context.c)  ·  [SKIP_GL_FINISH default](https://github.com/brunodev85/winlator-app/blob/a030f552f452158a2db64fdb32b490fa19c0b48d/app/src/main/cpp/gladiorenderer/include/gladio.h)  ·  [glFinish handler](https://github.com/brunodev85/winlator-app/blob/a030f552f452158a2db64fdb32b490fa19c0b48d/app/src/main/cpp/gladiorenderer/src/request_handler.c)

### S26  gfxstream direct GLES 能力与维护讨论

[issue 202](https://github.com/google/gfxstream/issues/202)  ·  [maintainer comment](https://github.com/google/gfxstream/issues/202#issuecomment-6129017977)  ·  [maintenance and CTS comment](https://github.com/google/gfxstream/issues/202#issuecomment-6201565206)

### S27  ARM 定制 VMM 的性能个案

[issue 201（非本项目基准）](https://github.com/google/gfxstream/issues/201)

### S28  Windows 宿主的内存路径性能个案

[issue 198（非 Android host 基准）](https://github.com/google/gfxstream/issues/198)

### S29  Android AHardwareBuffer 官方 NDK 文档

[AHardwareBuffer API](https://developer.android.com/ndk/reference/group/a-hardware-buffer)

### S30  Android NativeActivity 与 SurfaceControl API

[NativeActivity / SurfaceControl API](https://developer.android.com/ndk/reference/group/native-activity)

### S31  Google AVF 的 Android 图形集成公开实践

[LPC 2025 A Linux VM on Android via AVF](https://lpc.events/event/19/contributions/2123/attachments/1730/3786/LPC%202025%20-%20A%20Linux%20VM%20on%20Android%20via%20AVF%20%28Android%20MC%29.pdf)

### S32  gVisor GPU/nvproxy 的原理与当前支持

[gVisor GPU Support](https://gvisor.dev/docs/user_guide/gpu/)

### S33  gVisor 任意硬件设备的兼容边界

[gVisor Applications compatibility](https://gvisor.dev/docs/user_guide/compatibility/)

### S34  gfxstream 的流式架构与调度代码

[design.md](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/docs/design.md)  ·  [render_thread.cpp](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/render_thread.cpp)  ·  [Vulkan decode and submit](https://github.com/google/gfxstream/blob/5c921810f47e4075b282ec505a13ff29f1afedf1/host/vulkan/vk_decoder_global_state.cpp)

### 证据使用说明

源码证明实现存在和特定分支行为；构建配置证明入口存在；公开实践说明对应环境中的经验。它们都不能替代本项目的 Android 实机验证。对尚未取得的实际 Mesa client 内容、用户 port 源码和目标机结果，正文已逐项保留未验证状态。
