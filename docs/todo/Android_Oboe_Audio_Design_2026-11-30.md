# Rosetta Linux Guest 音频系统方案（Review）

本文保留 2026-11-30 的历史方案与验收目标。现行接入见 [audiosys](../../audiosys/) 和 [guest 客户端及显式挂载](../runtime/assets.md#guest-音频客户端配置)。App 装配可选 AAR，Sentry 只通过通用扩展接口管理其寿命。每个 Sentry 的服务和 Android 音频焦点由 audiosys 自持，调用方提供 OCI bind 和客户端环境。Supervisor 的前台服务类型维持原版 `specialUse`，容器沿用原有 checkpoint/restore 行为。x86-64 验证使用 Debian glibc。下文描述的每容器 Core、音频专用的内核接线、Supervisor 焦点协调和 checkpoint 限制均是旧方案的设计记录。

宿主固定上游 PulseAudio v17.0，Bionic 兼容实现归 audiosys。组织维护的 [oboe-rs](https://github.com/Android-Subsystem-for-Linux/oboe-rs/tree/rosetta) 随 Cargo.lock 锁定，内置 Google Oboe 1.11.2。

原设计基线为 Rosetta 58b35da9a90ed983999078e0e543cbabbd5c8b56 和 gVisor fork 6855ee5952f1098ec452462c327e41205307cd41。

## 1. 结论与边界

采用独立 audiosys Rust 模块，在现有 Sentry Worker 内为每个启用音频的容器嵌入 PulseAudio Core，复用 decorfs 宿主 pathname Unix Socket 和标准 PulseAudio Native Protocol，使用 oboe-rs 的 callback-driven 输出。容器内由 PulseAudio 混音，容器之间由 Android Audio Framework 混音。

- 不新增 Android Worker、Guest 必选音频 daemon、专用 PCM IPC、Binder PCM、共享内存协议、ALSA 内核设备或自定义 Guest ALSA 插件。不改变 shim、xta64、systrap、winsys 和 ProxyFd。
- 所有自有音频实现均为 Rust（包括 PulseAudio Sink、队列、设备管理和 FFI 生命周期）；现有 Go/Kotlin 只承担其原有的挂载、OCI/Worker 生命周期及 Android SDK 控制职责，不另写音频数据面。PulseAudio 是 C 库，使用 Rust C FFI；C++ 交互通常用 cxx.rs，但此处直接复用第三方 oboe-rs，不再自行绑定 Oboe。
- Oboe 直接通过 Cargo 的 oboe/oboe-sys 构建；不使用 Gradle Prefab，不单独构建或引入第二份 Oboe，不编写自有 C/C++ 适配器。
- 支持目标 Android API 26+（普通 UID、无 root、无系统权限）；支持 Guest arm64/x86-64、glibc/musl，播放优先，不做物理录音。
- 源码已证明通信机制与主要 API 能力；嵌入式 PulseAudio 的 Bionic 构建、线程/进程级状态、真机兼容性和性能仍是实施门槛。未经批准不修改产品代码。本文所列参数均为初始测量点，不是已验收指标。

## 2. 架构与数据路径

~~~mermaid
flowchart TD
    subgraph G[Linux Guest arm64 / x86-64]
        W[Wine / SDL / 原生 PulseAudio 应用] --> L[发行版 libpulse]
        A[ALSA 应用] --> P[上游 ALSA Pulse 插件] --> L
        N[原生 libpipewire 应用] --> PW[可选 Guest PipeWire] --> T[Pulse Tunnel] --> L
        L --> U[AF_UNIX STREAM: Pulse Native Protocol]
    end
    subgraph S[现有 Android Sentry Worker]
        U --> SYS[gVisor syscall + decorfs SCMSender]
        SYS --> SOCKET[Android 内核 pathname Unix Socket]
        SOCKET --> PA[每容器 PulseAudio Core / Mainloop]
        PA --> MIX[PulseAudio Sink I/O: 混音 / 重采样 / 流控]
        MIX --> R[同进程固定容量 SPSC PCM ring]
        R --> O[oboe-rs realtime callback]
        O --> B[Google Oboe AAudio / OpenSL ES]
    end
    B --> H[Android Audio Framework / HAL]
    H --> D[扬声器 / 有线耳机 / 蓝牙 / USB]
~~~

~~~mermaid
flowchart TB
    APP[App UI] --> SUP[Supervisor: 唯一 FGS / Worker 管理]
    SUP --> EN[Engine Worker]
    EN --> S1[Sentry: Docker sandbox]
    SUP --> S2[Sentry: runsc sandbox]
    S1 --> E1[Executor Workers / shim / xta64]
    S2 --> E2[Executor Workers / shim / xta64]
    S1 --> A1[按容器创建 Rust audiosys 实例]
    S2 --> A2[按容器创建 Rust audiosys 实例]
    A1 --> AF[Android Audio Framework]
    A2 --> AF
~~~

Supervisor 不负责 PCM 或混音；Engine 不是 runsc 必经路径；Executor 随 Guest 地址空间出生、回收，不适合持有音频设备。Sentry 已有普通 App UID、Context、真实宿主 VFS。一个 Sentry 可包含多个 subcontainer，音频状态须按 container ID 和运行实例管理，不能以 PID 代替容器 ID。空闲容器不创建设备流，未启用音频的容器不加载 audiosys。

## 3. Rosetta 源码核对

| 位置 | 已确认事实 |
|---|---|
| core/src/main/kotlin/com/github/rosetta/core/SentryRole.kt | initialize 经 Bind.sentryBoot 创建 NativeSentry，close 调用 stop 并回收 children；attachHost 支持 Supervisor 认养，不重建活实例 |
| core/src/main/kotlin/com/github/rosetta/core/EngineRole.kt | Engine 常驻；Docker task 的 Sentry 是其子 Worker，支持共享 Sentry 的 subcontainer |
| core/src/main/kotlin/com/github/rosetta/core/SupervisorService.kt、core/src/main/AndroidManifest.xml | 唯一 FGS，现有 specialUse 声明，不包含音频数据面 |
| core/pkg/roles/sentry/server_android_arm64.go | Boot 解析 spec / rootfs；Start 调用 boot.New、Stage；Restore 是独立路径 |
| core/pkg/sentry/boot/rootfs.go | SourcesForSpec 当前将 OCI annotation dev.gvisor.flag.host-uds 应用到 rootfs 和所有 bind 来源 |
| core/pkg/sentry/fsimpl/decorfs/mount.go | MountOptions.HostUDS 按挂载保存，可复用 PrepareMount |
| core/pkg/sentry/fsimpl/decorfs/vfs_socket.go | BoundEndpointAt 检查 Guest DAC；newSender → host.connect → unix.Connect(/proc/self/fd/...) → transport.NewSCMSender；支持 STREAM/DGRAM/SEQPACKET |
| gVisor fork pkg/sentry/socket/unix/transport/host.go | HostSender.Send 明确拒绝发送 Rights；接收方向有 SCMRights，不能据此保证任意类型 FD / mmap / eventfd 语义 |
| gVisor fork pkg/sentry/socket/unix/transport/host_unsafe.go | fdWriteVec 用宿主 sendmsg，部分 iovec 情况额外中间复制；传递的是 Sentry 宿主凭据，不是 Guest UID |
| core/pkg/sentry/boot/network.go、connect.go、redirect.go | Guest TCP/UDP 走 netstack，现有网络转发非本方案所需 |
| core/pkg/sentry/boot/checkpoint.go、gVisor transport/host.go | SaveTo 与 SCMSender.beforeSave 会涉及外部连接断开；宿主 PulseAudio 状态不在镜像中 |
| core/assets/resources.go、toolchains/.../RuntimeAssets.kt | assets/mnt/files 下资源自动只读挂至 /mnt/asl；现有 ProxyFd 主线不改变 |
| shim/src/runtime/syscall.rs、docs/todo/Syscall_Performance_Analysis_2026-11-28.md | 普通 syscall 经过 executor/Sentry 交接，不能将旧 getpid 基准直接当作音频 syscall 端到端开销 |
| shim/CMakeLists.txt、Cargo.toml、winsys/build.gradle.kts | 现有 Cargo workspace、Corrosion、Gradle 模块与统一 toolchains；winsys 当前不是 APK 的必选依赖 |

## 4. 方案比较与第三方源码

| 方向 | 结论 |
|---|---|
| 宿主 PulseAudio + Oboe | 主线：原生 libpulse、上游 ALSA 插件，支持非 SHM 协议，最小 Guest 依赖；嵌入和精简构建需验证 |
| 宿主 PipeWire + Oboe | 不选：PipeWire Native 使用 SCM_RIGHTS、memfd、eventfd、activation FD；Rosetta 当前边界不能直接满足。只使用 pipewire-pulse 又会引入额外 Core/SPA 复杂度 |
| Guest 标准服务器 + 专用 PCM 后端 | 不选：每容器额外进程、调度、混音及架构/libc 特定插件，除非确实需要 Guest 原生 PipeWire |
| Winlator ALSA Server | 不选：snd_pcm_ioplug 自定义命令、可选共享内存、每客户端 AudioTrack，需维护状态机和各 ABI 插件，不能覆盖原生 PulseAudio |
| 新增 Audio Worker 或全局 mixer | 不选为主线：增加进程/PCM IPC/生命周期耦合；只在 Sentry 嵌入或多容器实测证明不可接受时重新 Review |

Winlator 的 android_alsa/module_pcm_android_aserver.c 实现 prepare/transfer/pointer/drain/pause，支持 PCM Socket 或复制至 SHM 后发送请求并等待回应。其 app 子模块 a030f552f452158a2db64fdb32b490fa19c0b48d 的 ALSAClient.java 使用 AudioTrack（包括 WRITE_BLOCKING），ALSARequestHandler.java 负责共享内存 FD。PulseAudioComponent.java 则启动宿主 PulseAudio，module-native-protocol-unix、disable-shm=true；不照搬其独立 exec 进程。未取得该打包 PulseAudio 二进制的全部对应补丁。

Termux pulseaudio 17.0 包含 Android 构建适配、module-aaudio-sink.c、module-sles-sink.c；AAudio callback 中使用同步 pa_asyncmsgq_send，不能原样用于实时回调。借鉴其 Bionic 移植与 pa_sink API，不复制此等待路径。

PipeWire 社区 pipewire-termux-proot 的 module-oboe-sink.cpp 用 pw_stream_dequeue_buffer → oboe_stream->write → pw_stream_queue_buffer；这不是本方案的非阻塞 callback 路径。PipeWire 上游 protocol-native/connection.c、module-client-node/client-node.c、remote-node.c、mem.c 证实原生协议 FD/共享内存依赖。

## 5. oboe-rs 选型（最终修订）

直接使用 crates.io oboe 0.6.1，Cargo.lock 固定实际 oboe-sys 版本；源码审阅基准 katyo/oboe-rs 7ea2b9b3bc9cdfa9ed4cbfeafdcafb47b3fac4e7（2024-03-03），内置 Oboe gitlink 86165b8249bc22b9ef70b69e20323244b6f08d88，Version.h 为 1.8.1。2026-11-30 查到 Google Oboe 最新 release 为 1.11.2；上游 oboe-rs #65 更新到 1.10.0 的 PR 已关闭且未合并。不能将最新版 Oboe 的修复归功于当前 crate。

- src/audio_stream_builder.rs：类型化 Output/Stereo/f32 或 i16、AudioApi::Unspecified、Shared、LowLatency、Usage::Media、格式/采样率转换、set_callback、open_stream。
- src/audio_stream_callback.rs：AudioOutputCallback::on_audio_ready 接受可写的帧 slice，无额外 PCM 复制；on_error_before_close / after_close 在 Oboe 错误线程执行。
- src/audio_stream.rs：start/stop/close、get_frames_per_burst、set_buffer_size_in_frames、get_timestamp、calculate_latency_millis、get_xrun_count；支持状态查询。
- sys/oboe-ext：第三方 C++ 适配器继承 AudioStreamDataCallback 和 AudioStreamErrorCallback，通过函数指针调用 Rust；builder 使用 shared_ptr，Rust stream Drop 调用 close。项目不再写一份适配器。
- sys/build.rs：默认 cc::Build 编译随 crate 交付的 Oboe 与三个 wrapper 源文件；使用预生成 bindings，不需要 bindgen 或下载预编译 native 库。README 中 compile-library 等描述存在陈旧内容，以 Cargo.toml/build.rs 为准。
- bindings 直接暴露部分 C++ 内部布局，不能将旧 bindings 随意链接新版 Prefab 库。取消 Prefab 正好避免此问题。默认禁用 fetch-prebuilt、generate-bindings、shared-link 和 java-interface；Java 路由/音频焦点沿用现有 Kotlin Android SDK。C++ runtime 在 P0 核对 APK 全体 native 库，若共享运行时是项目统一选择，则启用 shared-stdcxx 并正确交付 libc++_shared.so，不能双重构建。

Cargo 声明示意（在实施时加入 Cargo.lock，不在本次提交修改依赖）：

~~~toml
[target.'cfg(target_os = "android")'.dependencies]
oboe = { version = "=0.6.1", default-features = false }
~~~

示例（API 方向，非已编译代码）：

~~~rust
use oboe::{
    AudioApi, AudioOutputCallback, AudioOutputStreamSafe,
    AudioStream, AudioStreamBuilder, DataCallbackResult,
    PerformanceMode, SharingMode, Stereo,
};

struct PlaybackCallback {
    // 独占 SPSC consumer；其他共享状态只通过原子变量或控制线程交换。
    // 持有的所有数据均为 owned + Send + 'static。
}

impl AudioOutputCallback for PlaybackCallback {
    type FrameType = (f32, Stereo);

    fn on_audio_ready(
        &mut self,
        _stream: &mut dyn AudioOutputStreamSafe,
        frames: &mut [(f32, f32)],
    ) -> DataCallbackResult {
        // 正式实现读取预渲染 ring，不足补静音。
        frames.fill((0.0, 0.0));
        DataCallbackResult::Continue
    }
}

// 设备流创建在非实时线程。由同一 owner 串行管理状态。
fn open_example(callback: PlaybackCallback) {
    let result = AudioStreamBuilder::default()
        .set_output()
        .set_stereo()
        .set_f32()
        .set_audio_api(AudioApi::Unspecified)
        .set_sharing_mode(SharingMode::Shared)
        .set_performance_mode(PerformanceMode::LowLatency)
        .set_format_conversion_allowed(true)
        .set_callback(callback)
        .open_stream();
    // 实现应保存 result 中的 stream owner，处理错误并预填后 start。
    // 示例仅表明无需自有 C++。
}
~~~

安全门槛：该 crate 不是经过 Rosetta 安全验收的抽象。其 callback wrapper 将同一 context 转为 &mut T，数据与错误回调来自不同线程；open_stream 要求 Send 但未强制 'static。必须证明固定 Oboe 后端的回调串行与销毁顺序；只交付 owned + Send + 'static 的 callback，不持有借用，不把 callback 获得的 stream 引用跨回调保存，不跨线程并发 close/getter，不让 panic 穿越 FFI。错误处理只发布原子状态，唯一控制 owner 重建。验证错误回调与数据回调是否可能重叠、异步 close/drop 是否可达 UAF、设备快速切换、open failure 与空 shared_ptr、未知 error code 的 unwrap。只靠业务层采用原子变量不能自动证明库内部 &mut 别名安全。

先尝试未修改的上游 crate。NDK/设备验证失败或确证上游安全缺陷时，才考虑最小上游修复或固定组织 fork，并说明实际差异；不为了形式重写绑定、不隐瞒过时版本问题。若必须更新第三方 C++ 代码，另行 Review，不将其变成自有 C++ 音频实现。P0 必须通过才能标记可用于生产。

## 6. PulseAudio 嵌入和协议

上游 daemon/main.c 存在 signal reset、chdir、umask、rlimit、pid file、UID/GID、daemonize 等进程级操作，不可在 Go/ART 同进程调用完整 daemon main。

使用固定 PA 版本的内部 C ABI（17.0 是 Termux 已审阅的候选，实际版本/补丁需在 P0 固定）。Rust 直接管理 pa_mainloop_new、pa_core_new(api, false, false, pool_size)、pa_native_protocol_get/connect、pa_sink_new/put、pa_thread_mq、pa_rtpoll。Rust FFI 使用固定版本匹配的内部头文件、布局和函数；复用上游构建输出，不重新实现 PA protocol、mixer、resampler。若某个内部 API 只以宏或 inline 暴露，先核对 Rust FFI 是否可表达，禁止默认新增手写 C/C++ glue。

Server 的控制线程持有 Core 与连接；Rust Sink I/O 线程执行 pa_sink_render_into_full 等渲染调用；Oboe callback 独立消费预分配 ring。禁止 daemon 全局初始化污染 ART、Go signal handler、cwd/env/umask/rlimit。验证多 Core/全局 ltdl/mempool/logger 等真实依赖和反复 teardown。失败则先重新 Review 独立 Audio Worker，不隐式重构 Sentry。

Native Protocol 只用 AF_UNIX SOCK_STREAM；Core private mempool（shared=false、enable_memfd=false），srbchannel=false，标准 byte-stream 流控。客户端无需换 libpulse 或协商专用协议。使用 per-container endpoint，宿主 UID/SCM credentials 不等于 Guest 身份。权限与认证依靠专用挂载及目录可见性；不得全局启用 host-uds。只提供播放端，不开放 TCP/任意 module load。

## 7. Socket、挂载、环境与权限

Guest 固定 /run/rosetta/audio/native，PULSE_SERVER=unix:/run/rosetta/audio/native；宿主 <dataDir>/files/audio/<短唯一运行实例>/native，路径长度满足 sockaddr_un。启动服务后，在容器独立 mount namespace 复用 decorfs.PrepareMount/ConnectMountAt，专用目录优先只读、HostUDS=open、禁止 create、不启用 FIFO。不得通过 SourcesForSpec 的全局 annotation 扩大 rootfs/bind 权限。不能在只读 /mnt/asl 创建运行时 Socket。

P0 实测目录遍历、socket mode/Guest DAC、非 root UID、RO bind、poll/epoll、sendmsg/recvmsg、partial I/O、EOF、连接关闭和 inode 替换/缓存。若 RO 失败，先确认具体权限语义，不放开整个 rootfs。每容器只挂自身 endpoint；禁止通过其他通用 bind 将音频私有目录跨容器暴露。处理用户已有 mount/env，冲突不静默覆盖；保留明确 PULSE_SERVER 优先级。宿主 socket 在 init 之前就绪，失败不伪装成音频正常。没有实际播放时不保持 Oboe 硬件流。

数据流：Guest libpulse → gVisor usermem/可能的 iovec 中间缓冲 → Android kernel UDS 发送/接收队列 → PA memblockq/mixer → 同进程 ring → Oboe callback buffer → 系统音频栈。非零拷贝；准确次数需 profiling。48kHz stereo F32 384000 B/s，10 流 3.84 MB/s，10ms 块每流 3840B/100 次提交每秒（不是 syscall 计数）。优先减少频繁唤醒、尾部调度和过长队列，只有测得瓶颈才重新考虑 SHM。

## 8. Rust Oboe Sink 实现

输出默认 AudioApi::Unspecified、Shared、LowLatency、Media/Music、stereo；优先 native sample rate，读取实际 API/format/channels/rate/framesPerBurst。固定 logical sink 格式时使用 PA 或 Oboe 的现有转换器，不自写 resampler；API 26 默认 OpenSL ES，API 27+ 由 Oboe 选择 AAudio。float 与 I16 路径均验收；不强制 Exclusive/48kHz/设备 ID。OpenSL ES optimal defaults 如有必要使用 Android AudioManager 属性，经已核对的 Rust 绑定设置。

线程：PA mainloop、PA sink I/O、Oboe callback（以及其库/系统内部线程）。不创建每流线程或永久重试线程。唯一非实时 owner 负责设备 open/start/stop/close；数据 callback 不进入 Go/JNI/PA 同步队列。预分配并预触页固定 SPSC ring，Producer/Consumer 独占各自索引，acquire/release、cache-line 分离，避免锁、分配、I/O、日志、等待和设备操作。Callback 直接填目标帧，缺失补零，原子统计欠载/消费帧。避免 panic、整除零、越界、意外析构。

初始调参点：ring 容量 4096 frames（48k stereo F32 为 32KiB，不等于目标水位）；目标 2–3 实际 bursts，Oboe buffer 请求 2 bursts（按返回值/限制），PA 客户端默认 tlength 20–40ms，按实际请求和测量调整。上游 native protocol 默认 tlength 可能达 2s，必须核对如何在不破坏客户端显式请求的情况下设置低延迟默认；未找到现成入口时不凭空承诺。PA minreq/prebuf/maxlength、max_request、latency range 驱动流控，不增加 CREDIT 协议。上游 per-stream queue 上限不等同总体内存预算。

时钟：以 Oboe 实际消费计数及可用 hardware timestamp（CLOCK_MONOTONIC）为权威；PA sink 通过 pa_rtpoll 定时等待按水位补充，而非固定每 10ms 盲产 480frames，也不让实时 callback 同步唤醒。由非实时线程采集 timestamp、frames written、ring depth，向 PA_SINK_MESSAGE_GET_LATENCY 反馈同一帧域的未呈现帧与排队延迟，避免重复计算；OpenSL ES 或 unavailable 时使用保守估计并标注。不从回调查询 HAL。区分 Guest underrun、ring underrun、Android xrun、route recovery gap。连续欠载逐步提高目标水位，稳定后缓慢回落；容量和水位按实际 Burst 可调整，不能无界。

Rewind 初始 max_rewind=0，仍处理 PA rewind 请求；不能撤回 HAL 样本。单个应用 pause/seek/flush 不清除其他已经混音的 PCM；全局停止在确认 producer/consumer 停止后重置 ring。Drain 必须按 PA 语义等待已排队 PCM 达到合理播放完成位置；不能仅以 ring 空为完成。恢复期间停止制造过期数据，明确丢弃/保留策略并验证重新预填。

## 9. 生命周期、隔离与 Android 策略

- 每容器独立 Core/socket/stream owner；一个容器无论多少应用只使用一个活动 Oboe 输出流。不同容器不共享 PA core，Android 系统承担跨容器混音。共享 Sentry 的子容器也须各自创建/销毁实例。
- create 生成运行目录；start 前就绪、首条播放打开设备；全部流 idle 后关闭设备（延迟按真机确定）；pause 停止/限制积压；resume 重开/预填；destroy 先阻止新连接、断开客户端、停止 producer、停止并关闭 Oboe、等所有 callback 完成、销毁 Core 并 unlink。Supervisor 认养不重建活实例；Sentry 死亡由 OS 回收，框架清理过期目录。
- 输出遵循系统媒体路由，扬声器、耳机、USB、蓝牙；ErrorDisconnected 和其他可恢复错误通知唯一控制 owner；在库已关闭后不重复 close，旧 generation 的事件不得污染新 stream。保持 Guest Socket/PA Core/Sink 稳定，有限退避重开。API 26 不能完全依赖 AAudio error callback；利用 Android SDK 路由通知和非实时停滞检查。蓝牙有独立高延迟预算。
- App 后台继续播放：复用唯一 Supervisor FGS，实际播放时按 Android 版本正确声明和启用 mediaPlayback 类型/权限；验证 API 34+、target 35+ Audio Focus 限制。App 级焦点协调仅在确需时通过低频状态 IPC 进行，独立于 WorkerTree/Engine，无 PCM；现有组件不启动第二个 FGS，不将播放策略放进回调。焦点丢失/duck 的行为统一处理；无需 RECORD_AUDIO。
- PA 协议不是不可信多租户安全边界。各容器 endpoint 独立，禁止动态模块加载和服务退出；复用 core->disallow_module_loading/disallow_exit。注意 PA v17 command_unload_module 不直接检查 disallow_module_loading：优先使用不注册可被远端卸载模块的直接 native protocol/sink 组装并实测；不可仅设置 flag 就声称 unload 禁止。禁用非必要 sample cache/限制资源，设初始单 Core 64 connections（上游已有全局连接上限）、32 playback streams 等候选预算，确定实际可施加的每 client/容器总内存配额，禁止无界排队。只加载播放组件，不提供物理采集；PA monitor source 与 record-stream 命令仍可能存在，不能声称已禁用所有录音。若需要严格拒绝 monitor/record 或管理命令而上游接口不足，P0 必须明确最小改动并 Review；不能擅自加入自定义协议过滤器或手写 C。
- checkpoint：SCMSender.beforeSave 断开宿主 FD；PA 状态不保存，运行时挂载源也影响恢复指纹。初版音频启用容器在进入 SaveTo 前明确拒绝 checkpoint（含 leave-running），不破坏正在播放的连接；其他容器不回归。后续研究稳定挂载与客户端重连后再支持，绝不宣称透明恢复。该限制和每容器 Core 为需 Review 的设计取舍。

## 10. Guest 兼容与分发

PULSE_SERVER 用标准 libpulse，Wine winepulse.drv、SDL PulseAudio backend、浏览器、GStreamer pulsesink 等无需源码修改，前提是发行版安装相应后端。ALSA 使用发行版上游 Pulse 插件（Debian/Ubuntu libasound2-plugins，其他按包管理器）；默认 PCM/CTL 可用 type pulse，用户已有配置优先。强制 hw: 或直接 /dev/snd ioctl 不兼容，明确不做内核声卡模拟。Native libpipewire 应用仅按需运行 Guest PipeWire，使用 libpipewire-module-pulse-tunnel sink，pulse.server.address 指向上述 UDS，pulse.latency 初始 30ms；Guest 内 memfd/eventfd/mmap/futex 必须真机验证。PipeWire Pulse API 客户端直接走宿主 libpulse 路径。不得宣称全部应用自动支持。

/mnt/asl/audio/alsa/pulse.conf 与 /mnt/asl/audio/pipewire/pulse-tunnel.conf 仅通用文本模板，沿现有 assets/mnt/files 载荷交付，不把宿主 Bionic 库或单一发行版动态库挂到所有 Guest。默认 PULSE_SERVER 注入 init 和 exec（包括显式环境与子容器），不覆写显式用户选择；调用方依据发行版安装标准依赖并选择性启用配置，不能靠强制覆盖 /etc 或在 Sentry boot 自动执行包管理器。最小 Alpine/scratch 无音频客户端库时需要用户镜像/调用方提供依赖。无需单独交付 x64 客户端二进制。

## 11. 模块及现有代码接入

~~~text
audiosys/
  AGENTS.md
  build.gradle.kts
  Cargo.toml
  CMakeLists.txt
  build.rs
  src/
    lib.rs
    server.rs
    pulse/           # 固定版本 C FFI、Core 与 Sink
    oboe/            # oboe crate 的调用、设备状态与 Rust callback
    ring_buffer.rs
  resources/
    alsa/pulse.conf
    pipewire/pulse-tunnel.conf
  tests/
3rdparty/pulseaudio/ # 经固定版本及补丁审阅后引入
~~~

audiosys 是独立 Gradle/Cargo 模块，不依赖 core/app/winsys。只向 core 交付 Android arm64 cdylib（librosetta_audio.so）、必要 Rust 绑定和独立文本资源载荷。不存在 audiosys/src/*.cpp、手写 C FFI adapter 或第二份 Oboe。C ABI 生命周期 create(socket_path)/start/set_paused/destroy，或等价的现有 Rust 绑定方式；不暴露 PCM submit、Guest 架构、libc、PID、rootfs 等无关字段。Rust opaque handle 不跨 Binder。

| 位置 | 改动边界 |
|---|---|
| settings.gradle.kts、Cargo.toml/Cargo.lock、core/build.gradle.kts | 注册模块与显式产物依赖，固定 Cargo 版本 |
| audiosys/CMakeLists.txt、Gradle | 复用 Corrosion（参见 shim/CMakeLists.txt）和 toolchains Cargo/CMake 约定 |
| .gitmodules、3rdparty/pulseaudio | 上游源码依赖按现有规则固定；需要移植补丁时使用组织 fork；oboe crate 已封装 Oboe，无需额外 Oboe 子模块 |
| core/bind/sentry_android_arm64.go、core/pkg/roles/sentry/server_android_arm64.go、subcontainer_android_arm64.go | 窄本地生命周期契约，Go 解析 OCI spec 并管理容器资源；不修改跨 Worker executor proxy |
| core/pkg/sentry/boot/mounts.go、container.go、subcontainer.go | 运行时专用挂载与默认环境；冲突检测 |
| core/src/main/kotlin/com/github/rosetta/core/SentryRole.kt | 原生实例加载/调用现有 JNA 或等价已使用绑定；不重复解析 spec，不进入 PCM 路径 |
| core/src/main/AndroidManifest.xml、SupervisorService.kt | 仅必要 App 级播放策略/FGS；避免 Worker 管理层耦合 |
| docs、tests、tools/device | 验收和维护说明，按项目已有测试组织 |

PulseAudio 使用上游 Meson，不重写 CMake；Termux Android 补丁用于评估 Bionic 最小构建；若 toolchains 无 Meson 通用任务则实现一份。裁剪 ALSA 硬件后端、udev、X11、systemd、Avahi、JACK、蓝牙服务、物理录音与 WebRTC 等不必要组件；依赖闭包经链接验证，保留必要 PA resampler。禁止构建脚本按 URL 下载第三方 native 源码或预编译库；oboe 默认 Cargo 包内包含源码，遵守项目 Cargo 锁定机制。NDK linker/API 26/C++ runtime 与现有 APK 一致，必要时同批 CI 验证 16KiB ELF/load alignment（不等同 Guest 已支持 16KiB）。Native 库只进入宿主 APK jniLibs；文本 payload 进入既有资源树，不调整 ProxyFd、压缩或 rootfs 主线。

许可证：Rosetta GPLv3；oboe/oboe-sys 与 Google Oboe 为 Apache-2.0；PA 多数 LGPL-2.1-or-later，Termux package 元数据标 GPL-2.0，须逐个核对实际构建文件、补丁及依赖，不从 package 标签推断所有文件兼容性。PipeWire 主体 MIT，Guest ALSA 插件按其发行版许可证；不直接复制 Winlator 实现。发布时按实际链接组件满足 GPL/LGPL、Apache NOTICE 与源代码义务。

## 12. 测试与实施门槛

P0（批准后才执行）：未修改 oboe-rs 固定版本编入现有 NDK/Corrosion release；检查链接符号、DT_NEEDED、APK ABI、C++ runtime、实际 Oboe version、API 26 加载、现代 Android 设备；验证 callback lifetime/重叠、close/drop/open fail、未知 error、快速 route change、Sanitizer/压力测试。并验证 PA Core Rust FFI Bionic 最小构建、同进程信号/全局状态、各 Core 独立、禁止远程模块加载与退出、RO 专用 decorfs socket、标准 Guest libpulse 非 SHM 握手与 PCM。失败不带着架构问题继续堆实现，明确证据并复审最小修复。

P1：正式 Rust Sink、时钟、水位、latency feedback、underrun、rewind/drain/flush、设备恢复。P2：生命周期/容器隔离/subcontainer/foreground/background/checkpoint 限制与资源回收。P3：发行版标准客户端与 ALSA/PipeWire/Wine/SDL 实测。P4：性能对照与长稳验收。

| 组 | 用途 |
|---|---|
| A Android 原生 oboe-rs/Oboe | 设备/HAL 基线 |
| B Android 宿主 PulseAudio + Rust Sink | PA/混音/ring 增量 |
| C arm64 Guest | gVisor/syscall/UDS 增量 |
| D x86-64 Guest | DBT/xta64 增量 |
| E Guest PipeWire Pulse Tunnel | 原生 PW 兼容附加开销 |

设备：API 26、27–28、29–30、31–33、34–36；Qualcomm/MediaTek/Kirin/Exynos 可取得设备；speaker/wired/Bluetooth/USB；前后台、锁屏、热插拔、Audio Focus、CPU/图形负载、多容器、Supervisor 死亡认养。最低音频 API 支持不等于完整 Rosetta 运行条件已通过。Guest Debian/Ubuntu/Alpine musl/Fedora/Arch 可用架构，arm64/x64 分别运行 pactl info、paplay、aplay -D default、pw-play（可选 PW）、Wine、SDL 和实际媒体应用。显式 hw: 不在首版范围。

目标（非实测）：零新增 Android Worker；无音频容器零音频线程；活跃每容器一个设备流；无空闲忙轮询；稳态单流增量 CPU 目标 < 单核心 2%、PSS 增量目标 ≤15MiB；扬声器典型端到端 25–60ms，低延迟工作负载对 A 额外目标 ≤25ms（同格式、相同设备/路由/负载）；低端与蓝牙分别统计，不作统一保证。30min 连续播放、8h 无增长、1000 次生命周期、各类欠载与重连、恶意/畸形协议、资源限制、多应用混音/独立控制、容器 pause/resume、未启用音频 checkpoint 回归。测 p50/p95/p99/max、帧/调度间隔、ring/guest/xrun 分类、FD/线程、CPU/PSS、APK 体积；通过物理脉冲 loopback 测端到端而非 buffer size 推断。记录主仓/依赖 SHA、APK/ELF SHA256、设备/NDK、实际 API、rate、burst、format 与路由，遵循 docs/testing/performance.md。

## 13. 源码与官方资料

- [Rosetta 固定基线](https://github.com/Android-Subsystem-for-Linux/rosetta/commit/58b35da9a90ed983999078e0e543cbabbd5c8b56)、[decorfs Socket](../../core/pkg/sentry/fsimpl/decorfs/vfs_socket.go)、[mount options](../../core/pkg/sentry/fsimpl/decorfs/mount.go)、[rootfs](../../core/pkg/sentry/boot/rootfs.go)、[进程](../architecture/overview.md)、[assets](../runtime/assets.md)、[checkpoint](../runtime/checkpoint.md)、[构建规范](../development/building.md)、[AGENTS](../../AGENTS.md)。
- [gVisor fork HostSender](https://github.com/Android-Subsystem-for-Linux/gvisor/blob/6855ee5952f1098ec452462c327e41205307cd41/pkg/sentry/socket/unix/transport/host.go)、[host_unsafe.go](https://github.com/Android-Subsystem-for-Linux/gvisor/blob/6855ee5952f1098ec452462c327e41205307cd41/pkg/sentry/socket/unix/transport/host_unsafe.go)。
- [Winlator ALSA plugin](https://github.com/brunodev85/winlator/blob/main/android_alsa/module_pcm_android_aserver.c)、[ALSAClient](https://github.com/brunodev85/winlator-app/blob/a030f552f452158a2db64fdb32b490fa19c0b48d/app/src/main/java/com/winlator/alsaserver/ALSAClient.java)、[PulseAudioComponent](https://github.com/brunodev85/winlator-app/blob/a030f552f452158a2db64fdb32b490fa19c0b48d/app/src/main/java/com/winlator/xenvironment/components/PulseAudioComponent.java)。
- [Termux PA package](https://github.com/termux/termux-packages/tree/master/packages/pulseaudio)、[AAudio Sink](https://github.com/termux/termux-packages/blob/master/packages/pulseaudio/module-aaudio-sink.c)、[OpenSL ES Sink](https://github.com/termux/termux-packages/blob/master/packages/pulseaudio/module-sles-sink.c)。
- [PA v17 core](https://github.com/pulseaudio/pulseaudio/blob/v17.0/src/pulsecore/core.c)、[protocol-native](https://github.com/pulseaudio/pulseaudio/blob/v17.0/src/pulsecore/protocol-native.c)、[daemon](https://github.com/pulseaudio/pulseaudio/blob/v17.0/src/daemon/main.c)、[null sink](https://github.com/pulseaudio/pulseaudio/blob/v17.0/src/modules/module-null-sink.c)、[sink](https://github.com/pulseaudio/pulseaudio/blob/v17.0/src/pulsecore/sink.c)。
- [PipeWire Android 社区 Oboe Sink](https://github.com/leefm0204/pipewire-termux-proot/blob/main/patches/module-oboe-sink.cpp)、[Native connection](https://github.com/PipeWire/pipewire/blob/master/src/modules/module-protocol-native/connection.c)、[client-node](https://github.com/PipeWire/pipewire/blob/master/src/modules/module-client-node/client-node.c)、[mem](https://github.com/PipeWire/pipewire/blob/master/src/pipewire/mem.c)、[Pulse Tunnel](https://pipewire.pages.freedesktop.org/pipewire/page_module_pulse_tunnel.html)。
- [oboe-rs 固定提交](https://github.com/katyo/oboe-rs/commit/7ea2b9b3bc9cdfa9ed4cbfeafdcafb47b3fac4e7)、[Cargo features](https://github.com/katyo/oboe-rs/blob/7ea2b9b3bc9cdfa9ed4cbfeafdcafb47b3fac4e7/Cargo.toml)、[sys/build.rs](https://github.com/katyo/oboe-rs/blob/7ea2b9b3bc9cdfa9ed4cbfeafdcafb47b3fac4e7/sys/build.rs)、[callback](https://github.com/katyo/oboe-rs/blob/7ea2b9b3bc9cdfa9ed4cbfeafdcafb47b3fac4e7/src/audio_stream_callback.rs)、[builder](https://github.com/katyo/oboe-rs/blob/7ea2b9b3bc9cdfa9ed4cbfeafdcafb47b3fac4e7/src/audio_stream_builder.rs)、[stream](https://github.com/katyo/oboe-rs/blob/7ea2b9b3bc9cdfa9ed4cbfeafdcafb47b3fac4e7/src/audio_stream.rs)、[历史安全修复 #48](https://github.com/katyo/oboe-rs/pull/48)、[版本更新 #65](https://github.com/katyo/oboe-rs/pull/65)、[链接问题 #64](https://github.com/katyo/oboe-rs/issues/64)、[发布 crate](https://docs.rs/crate/oboe/0.6.1)。
- [内置 Oboe 1.8.1 Version.h](https://github.com/google/oboe/blob/86165b8249bc22b9ef70b69e20323244b6f08d88/include/oboe/Version.h)、[Oboe 1.11.2 release](https://github.com/google/oboe/releases/tag/1.11.2)、[官方 Oboe](https://developer.android.com/games/sdk/oboe)、[Full Guide](https://github.com/google/oboe/blob/main/docs/FullGuide.md)、[Audio Focus](https://developer.android.com/media/optimize/audio-focus)、[FGS types](https://developer.android.com/develop/background-work/services/fgs/service-types)。

本轮未执行 NDK/Gradle 或真机测试；第三方未固定发布版本的参考代码不是产品验收证据。具体依赖、参数与性能须在 P0–P4 记录证据后确认。
