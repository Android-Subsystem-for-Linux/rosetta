# 音频子系统（PulseAudio + Oboe）

[文档目录](../../README.md) · [显示与图形总体架构](../graphics/architecture.md) · [服务、进程树与管理链](../process/architecture.md) · [运行期资产](../kernel/assets-and-rootfs.md) · [音频真机性能](../../results/audio.md)

> 对应代码：`runtime/audio/` · `guest/audio/` · `bindings/pulseaudio/` · `bindings/oboe/`

**ASL 通过全局按需单例 Employee 进程 `AudioService`（归属可选 `split_audio` 分包）为容器提供低延迟全双工音频服务，内部集成嵌入式 PulseAudio 17.0 以及基于 Google Oboe 的播放和麦克风采集管线。** 只要容器声明 `--label dev.asl.audio=true`，就能接入同一个 PulseAudio 套接字，支持多个容器原生混音播放和录音；没有音频活动时会自动关闭硬件音频流，释放音频焦点与麦克风前台服务租约，保持零 CPU 唤醒。

## 整体架构

容器内的音频程序连接标准 PulseAudio 套接字后，音频数据通过 Sentry 传入宿主的全局单例 `AudioService`：播放流通过 Oboe 送往 Android 音频系统，录音流则从手机麦克风采集并回传给容器。

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器（支持多容器并发混音与采集）"]
        ALSA["ALSA 应用 + pulse.conf"] --> PAApp["libpulse 客户端（paplay / parec / mpv / Firefox）"]
        PW["Guest PipeWire + pulse-tunnel（asl_output + asl_input）"] --> PAApp
    end
    subgraph Sentry["2. gVisor Sentry"]
        UDS["decorfs 宿主 UDS（/mnt/asl/run/pulse/native · SO_PASSCRED · SCM_RIGHTS）"]
    end
    PAApp --> UDS
    subgraph AudioEmployee["3. Android AudioService（SharedSingleton Employee）"]
        PA["asl-pa：嵌入式 PulseAudio 17.0（memfd SHM + srbchannel=true）"]
        Sink["asl-sink（nice -16）· asl_output（48 kHz 立体声 f32）"]
        Source["asl-source（nice -16）· asl_input（48 kHz 单声道 f32）"]
        FocusAct["AudioSession 播放焦点 Actor（FocusStateMachine）"]
        CapAct["AudioSession 采集授权 Actor（RECORD_AUDIO + microphone FGS）"]
        Ring["可回退 SPSC Ring → Oboe 输出（Exclusive/Shared + ADPF）"]
        CapRing["Oboe 输入（Shared + VoiceRecognition）→ SPSC CaptureRing"]
        PA --> Sink --> Ring
        CapRing --> Source --> PA
        Sink -.->|"watch / FocusState"| FocusAct
        Source -.->|"watch / CaptureDemand"| CapAct
        PA -.->|"hasRecordAudioPermission"| CapAct
    end
    UDS --> PA
    Ring --> AF["Android audioserver / AudioFlinger"]
    AF --> CapRing
```

- **进程隔离**：`AudioService` 独立运行，不依赖任何其他 `runtime/*` 兄弟模块，Sentry 进程也不会加载 `libasl.audio.so`。音频原生栈共有 8 个 `.so`（PulseAudio 17.0 的 4 个库、`libsndfile.so` 1.2.2、`libspeexdsp.so` 1.2.1、`liboboe.so` 1.11.2 与 `libasl.audio.so`），全部动态共享 `libc++_shared.so`（依赖与许可明细见[第三方依赖](../../development/third-party.md)）。
- **跨沙箱共享内存（SHM）协同**：嵌入式 PulseAudio 以 `pa_core_new(api, true, true, 4 MiB)` 开启 `memfd` SHM 与 `srbchannel=true`。跨沙箱通信依靠 `decorfs` 的 `hostPeerCredsEndpoint` 合成同 UID 的 `SO_PASSCRED` 凭据，再配合 gVisor 外部 `eventfd`（`!sentryOwnedHostfd`）的非阻塞就绪探测，在协作时不修改原有 `O_NONBLOCK` 标志。
- **双 Actor 解耦**：播放焦点状态机（`FocusStateMachine`）和麦克风采集授权 Actor 彼此独立。容器录音时不会去抢占 `USAGE_MEDIA` 播放焦点，也不会因播放焦点丢失而中断。

## 容器接入与接口契约

容器启用 `dev.asl.audio=true` 后，会自动挂载 PulseAudio 套接字目录并注入环境变量。通用 `SharedSingleton`、FGS 清单聚合与租约机制见[服务、进程树与管理链](../process/architecture.md)，运行期目录布局见[应用数据目录](../../architecture/storage-layout.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签** | `dev.asl.audio="true"`（支持共享网络子容器独立开启或共同开启） |
| **容器内挂载与环境变量** | 将 `{dataDir}/run/audio/pulse/` 只读 bind 挂载到 `/mnt/asl/run/pulse`，提供可写 `tmpfs` `/mnt/asl/run/xdg`，并懒挂载 `lib/arm64-v8a/libasl.erofs.features.audio.so` 到 `/mnt/asl/opt/audio/`。系统会为容器初始进程和 `docker exec` 自动注入 `PULSE_SERVER=unix:/mnt/asl/run/pulse/native` 与 `XDG_RUNTIME_DIR=/mnt/asl/run/xdg` |
| **宿主机进程与分包** | `SharedSingleton`（`EmployeeType("audio")`、`idleTimeout = null`、`retainSelf = true`，仅在槽位紧张触发 `trim()` 且 `isIdle()` 为真时回收）。归属可选 `split_audio` 分包，未安装时抛出 `FeatureNotInstalledException` |
| **权限与 FGS** | 播放音频不需要危险权限。麦克风采集由 `MicrophonePermission`（`order = 300`）声明 `RECORD_AUDIO`：在 API 30+ 设备上，仅在 `asl_input` 活跃录音期间通过 `EmployeeService.acquireForegroundService` 租用 `microphone` FGS；API 29 只校验 `RECORD_AUDIO` |
| **Checkpoint / Restore** | Sentry 不拦截音频容器的 Checkpoint 入口，但外部 PulseAudio Unix 套接字的连接状态不会随快照保存 |

手动通过 OCI 或 `runsc` 运行容器时，只要声明 `dev.asl.audio=true` 注解触发拉起服务，再将 `AudioService.socketDirectory(context)` 挂载到 `/mnt/asl/run/pulse` 并导出 `PULSE_SERVER` 即可复用。

## 核心机制与不变量

### 零空闲待机、持久目录与有序回收

为了兼顾长稳挂载、低功耗待机以及隐私指示灯即时熄灭，`AudioService` 遵循三条生命周期不变量：

- **持久化目录保持同一 inode**：`Endpoint::reserve` 永久保留 `{dataDir}/run/audio/pulse/` 目录，服务重启时只重建该目录下的 `native` 套接字。这样运行中容器的 `decorfs` bind 挂载始终指向同一个目录 inode，重连即可恢复。
- **空闲即关闭硬件与熄灯**：所有播放流停止后，在最多 500 ms 的尾帧排空后关闭 Oboe 输出流，并放弃 `USAGE_MEDIA` 音频焦点；而在录音侧，一旦 `asl_input` 的活跃流归零（0 ms，不等待尾帧排空），立即关闭 Oboe 输入流、释放 `PostBuffer` 内存块并退还 `microphone` FGS 租约，让 Android 12+ 的麦克风绿点瞬间熄灭。
- **严格逆序析构**：`Server::drop` 停止主循环后，严格按 `_listener -> _protocol -> _source -> _sink -> _core -> mainloop` 的逆依赖顺序释放资源。

### 全双工 Oboe 与无锁 SPSC 管线

播放与录音各自使用无锁单生产者单消费者（SPSC）环形缓冲在 PulseAudio 线程和 Oboe 实时音频回调之间交换样本，保证实时线程绝不被锁阻塞。同时，进程全局的 `OPEN_LOCK` 会串行化所有 `openStream()` 调用，避免全双工并发开流时触发 Android 全局 MMAP 策略竞态：

| 关键参数 | 输出（`asl_output`） | 采集（`asl_input`） |
| --- | --- | --- |
| 节点与驱动 | `asl_output` / `asl-oboe` / `ASL Audio` | `asl_input` / `asl-oboe` / `ASL Microphone`（由 `configured_default_source` 锁定为默认源） |
| 音频规格 | `float32le`、48 kHz、立体声（2 ch） | `float32le`、48 kHz、单声道（1 ch，使用局部 spec，不修改 `core->default_sample_spec`） |
| Oboe 策略 | `Output`，优先 `Exclusive` 模式（按 `device_id` 缓存 `i16` 探测结果并带防抢占冷却），搭配 `2×burst` 与 `XRunTuner` | `Input`、`Shared`、`VoiceRecognition`、`LowLatency`、`Mono` 配合 `setChannelConversionAllowed(true)`；格式优先 `Float`，不支持时回退 `I16`，保留最大输入 FIFO |
| 无锁 SPSC 环 | `ring`（单 `AtomicU64` 配合 `read_done`，支持回退，容量 4096–32768 帧） | `capture_ring`（双 `AtomicU32`，无 CAS、无回退、无补零；溢出时丢弃最新样本，并用 `skip_excess` 限制时钟漂移） |
| 延迟与唤醒 | `PA_SINK_DYNAMIC_LATENCY`（冷启动在首次开流前保守置为 `Shared` 档 `32–64 ms`，不预开空流；实开 `Exclusive` 后按 `2×burst` 下调至 `8–64 ms` 并经 `update_sink_latency_range` 原地重协商在播低延迟流，停播后保持实测下限；`Shared` 下限按 burst 向上对齐至 `32 ms`，且 `protocol-native` 对 `min_latency ≥ 20 ms` 的 sink 施加 `20 ms` `minreq` 下限、上限不超过 `maxlength/4`，`Exclusive` 不受影响）、`asl-sink`（nice -16）、Dekker `SeqCst` `playback_wake` 加 1 s 看门狗 | `PA_SOURCE_DYNAMIC_LATENCY`（8–64 ms）、`asl-source`（nice -16）、独立 `capture_wake`、`PA_SOURCE_MESSAGE_GET_LATENCY` |

- **输出回退与动态延迟**：最大可回退字节数由 `max_rewind = (high_water - water_floor) × FRAME_BYTES` 决定（最低延迟档位时为 0，64 ms 档位时允许无锁回退到 `water_floor`）；下调延迟前会先调用 `pa_sink_request_rewind`，再收缩 `max_rewind`。渲染时 `pa_sink_render_into_full` 直接写入环形缓冲的 1–2 段连续切片，并叠加可回退的 10 ms（480 帧）线性 Duck 音量斜坡；滞回水线 `[low_water, high_water]` 在发生欠载时按 `+effective_burst` 上调，连续稳定 5 s 后自动降回。
- **采集零拷贝投递**：Oboe 输入回调根据声道数直接拷贝或均权下混，并将 `i16` 转换为 `f32`；环形缓冲溢出时丢弃最新数据，绝不阻塞实时回调线程。`PostBuffer` 持有一块约 64 KiB 的 `pa_memblock`，每次 `pa_source_post` 直接按 `chunk.index` 写入子切片并推进偏移，停流时立即调用 `pa_memblock_unref` 释放。

### 焦点状态机、权限门禁与 `monitor` 隔离

播放焦点、录音权限校验与内录监控相互隔离，确保实时音频线程不触碰 JNI，且权限变动能立刻生效：

- **无锁焦点与代际防抢焦**：`AudioServer` 通过异步 UniFFI 暴露 `nextActivity`（包含 `active` 状态与 `generation` 代号）和 `setFocus(FocusMode)`，无锁更新带有 `CLOSED` 标志位的 `FocusState`（`AtomicU8`）并唤醒 `playback_wake`。当焦点变为 `AUDIOFOCUS_LOSS` 或 `FAILED` 后，通过 `suppressedGeneration` 阻止旧音频流反复抢焦；直到容器开启新流、递增 `generation` 后才会自动恢复申请焦点。
- **采集门禁与 `asl_output.monitor` 隔离**：4 个 PulseAudio 钩子（`PA_CORE_HOOK_SOURCE_OUTPUT_{FIXATE,PUT,STATE_CHANGED,MOVE_FINISH}`）在入口严格过滤 `source == asl_input`，完全不干扰 `asl_output.monitor` 的播放内录。其中 `_FIXATE` 实时回调 `hasRecordAudioPermission()`，未获录音授权时立即返回 `PA_HOOK_CANCEL`（容器收到 `-PA_ERR_ACCESS`），用户在系统设置中开关权限会即刻生效。
- **实时线程零 JNI 与租约吊销强杀**：采集需求通过 `watch` 通道与 `nextCaptureDemand()` 异步发给采集 Actor，`asl-source` 线程全程不触发 JNI 回调。如果冷后台申请 FGS 被系统拒绝，或 Supervisor 重启触发了 `onRevoked`，`setCaptureAuthorized(false)` 会立即关闭 Oboe 输入流，并在主循环调用 `pa_source_output_kill` 强行断开所有连接在 `asl_input` 上的容器录音流。

## 能力边界与快速示例

- **资源配额与限制**：单方向最多并发 32 条音频流（`MAX_STREAMS_PER_DIRECTION = 32`），样本缓存上限 32 个（`MAX_SAMPLES = 32`）且总容量不超过 16 MiB（`MAX_CACHED_BYTES = 16 MiB`）。ALSA 桥接插件只接管 `default` 设备；如果程序显式指定 `hw:`，仍会直接访问内核声卡节点并失败。
- **实测与验证入口**：空闲零唤醒、MMAP Exclusive 延迟与多路并发真机数据见[音频性能与资源开销](../../results/audio.md)，宿主机真机测试入口见[测试与工具索引](../../testing/overview.md)。

| 客体音频框架 | 配置方式 | 验证命令 |
| --- | --- | --- |
| 原生 `libpulse`（`paplay` / `parec` / `mpv` / `SDL2`） | 直接读取 `PULSE_SERVER`，无需额外配置 | `pactl info` / `paplay example.wav` / `parec --channels=1 --rate=48000 --format=float32le rec.raw` |
| ALSA | 安装 `libasound2-plugins`，在 `~/.asoundrc` 加入 `</mnt/asl/opt/audio/alsa/pulse.conf>` | `aplay -D default example.wav` / `arecord -D default -f S16_LE -r 48000 -c 1 -d 3 rec.wav` |
| Guest PipeWire | 安装 `pipewire`（含 `libpipewire-module-pulse-tunnel`）与 `wireplumber`；播放软链 `~/.config/pipewire/pipewire.conf.d/90-asl-audio.conf -> /mnt/asl/opt/audio/pipewire/pulse-tunnel.conf`，授予 `RECORD_AUDIO` 后按需启用录音软链 `91-asl-audio-mic.conf -> /mnt/asl/opt/audio/pipewire/pulse-tunnel-mic.conf`（与播放分拆，避免未授录音权限时 PipeWire 启动连接 `asl_input` 被拒而异常退出）；另建 WirePlumber 软链 `~/.config/wireplumber/wireplumber.conf.d/90-asl-disable-libcamera.conf -> /mnt/asl/opt/audio/wireplumber/disable-libcamera.conf`（规避 `libcamera` 依赖 gVisor 未实现的 `pipe2(O_DIRECT)` 并完成 `--target` 自动路由） | `pw-play --target asl_output example.wav` / `pw-record --target asl_input --rate=48000 --channels=1 --format=f32 rec.wav` |
