# 音频子系统（PulseAudio + Oboe）

[文档目录](../../README.md) · [显示与图形总体架构](../graphics/architecture.md) · [服务、进程树与管理链](../process/architecture.md) · [运行期资产](../kernel/assets-and-rootfs.md) · [音频真机性能](../../results/audio.md)

> 对应代码：`runtime/audio/` · `guest/audio/` · `bindings/pulseaudio/` · `bindings/oboe/`

**ASL 通过全局按需单例 Employee 进程 `AudioService`（归属可选 `split_audio` 分包）为容器提供低延迟全双工音频服务，内置嵌入式 PulseAudio 17.0 与 Google Oboe 播放和麦克风采集管线。** 声明 `--label dev.asl.audio=true` 的多容器共享同一 PulseAudio 套接字实现原生混音与采集分发；空闲时关闭硬件流并释放音频焦点与麦克风前台服务租约，保持零 CPU 唤醒。

## 整体架构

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

- **进程隔离**：`AudioService` 独立运行，不依赖其他 `runtime/*` 兄弟模块，Sentry 进程也不加载 `libasl.audio.so`；音频原生栈共 8 个 `.so`（PulseAudio 17.0 4 库、`libsndfile.so` 1.2.2、`libspeexdsp.so` 1.2.1、`liboboe.so` 1.11.2 与 `libasl.audio.so`），全部动态共享 `libc++_shared.so`（依赖与许可明细见[第三方依赖](../../development/third-party.md)）。
- **跨沙箱 SHM 协同**：`pa_core_new(api, true, true, 4 MiB)` 开启 `memfd` SHM 与 `srbchannel=true`，依靠 `decorfs` `hostPeerCredsEndpoint` 合成同 UID `SO_PASSCRED` 凭据，以及 gVisor 外部 `eventfd`（`!sentryOwnedHostfd`）非阻塞就绪探测实现零篡改 `O_NONBLOCK` 协作。
- **双 Actor 解耦**：播放焦点状态机（`FocusStateMachine`）与麦克风采集授权 Actor 彼此独立，录音不申请 `USAGE_MEDIA` 焦点，也不受播放焦点丢失影响。

## 容器接入与接口契约

通用 `SharedSingleton`、FGS 清单聚合与租约机制见[服务、进程树与管理链](../process/architecture.md)，运行期目录见[应用数据目录](../../architecture/storage-layout.md)。

| 维度 | 契约说明 |
| --- | --- |
| **OCI 标签** | `dev.asl.audio="true"`（支持共享网络子容器独立或共同开启） |
| **容器内挂载与环境变量** | 只读 bind `{dataDir}/run/audio/pulse/` → `/mnt/asl/run/pulse`、可写 `tmpfs` `/mnt/asl/run/xdg`、懒挂 `lib/arm64-v8a/libasl.erofs.features.audio.so` → `/mnt/asl/opt/audio/`；为初始进程与 `docker exec` 自动注入 `PULSE_SERVER=unix:/mnt/asl/run/pulse/native` 与 `XDG_RUNTIME_DIR=/mnt/asl/run/xdg` |
| **宿主机进程与分包** | `SharedSingleton`（`EmployeeType("audio")`、`idleTimeout = null`、`retainSelf = true`，槽位压力 `trim()` 且 `isIdle()` 为真时回收）；归属可选 `split_audio` 分包，缺包时抛出 `FeatureNotInstalledException` |
| **权限与 FGS** | 播放无需危险权限；采集由 `MicrophonePermission`（`order = 300`）声明 `RECORD_AUDIO`，API 30+ 仅在 `asl_input` 活跃期间经 `EmployeeService.acquireForegroundService` 租用 `microphone` FGS（API 29 仅校验 `RECORD_AUDIO`） |
| **Checkpoint / Restore** | Sentry 不拦截音频容器的 Checkpoint 入口，但外部 PulseAudio Unix 套接字连接状态不随快照持久化 |

手动 OCI / `runsc` 容器声明 `dev.asl.audio=true` 注解触发拉起后，挂载 `AudioService.socketDirectory(context)` 至 `/mnt/asl/run/pulse` 并导出 `PULSE_SERVER` 即可复用。

## 核心机制与不变量

### 零空闲待机、持久目录与有序回收

- **持久化目录同 inode**：`Endpoint::reserve` 永久保留 `{dataDir}/run/audio/pulse/` 目录，重启仅重建其下 `native` 套接字，保证运行中容器的 `decorfs` bind 挂载持续指向同一目录 inode。
- **零空闲硬件关闭**：全部播放流停止后，在 ≤ 500 ms 尾帧排空后关闭 Oboe 输出流并放弃 `USAGE_MEDIA` 音频焦点；`asl_input` 活跃流归零的瞬间（0 ms，零尾排空）立即关闭 Oboe 输入流、释放 `PostBuffer` 内存块并退还 `microphone` FGS 租约，使 Android 12+ 麦克风绿点即时熄灭。
- **有序析构**：`Server::drop` 停止主循环后严格按 `_listener -> _protocol -> _source -> _sink -> _core -> mainloop` 逆依赖顺序释放。

### 全双工 Oboe 与无锁 SPSC 管线

进程全局 `OPEN_LOCK` 串行化全部 `openStream()` 调用，规避全双工下的全局 MMAP 策略竞态：

| 关键参数 | 输出（`asl_output`） | 采集（`asl_input`） |
| --- | --- | --- |
| 节点与驱动 | `asl_output` / `asl-oboe` / `ASL Audio` | `asl_input` / `asl-oboe` / `ASL Microphone`（`configured_default_source` 锁定） |
| 音频规格 | `float32le`、48 kHz、立体声（2 ch） | `float32le`、48 kHz、单声道（1 ch，局部 spec，不改写 `core->default_sample_spec`） |
| Oboe 策略 | `Output`、`Exclusive` 优先（按 `device_id` 缓存 `i16` 探测并带防抢占冷却）、`2×burst` + `XRunTuner` | `Input`、`Shared`、`VoiceRecognition`、`LowLatency`、`Mono` + `setChannelConversionAllowed(true)`、`Float`→`I16` 回退、保留最大输入 FIFO |
| 无锁 SPSC 环 | `ring`（单 `AtomicU64` + `read_done`，可回退，4096–32768 帧） | `capture_ring`（双 `AtomicU32`，无 CAS / 无回退 / 无补零，溢出丢最新 + `skip_excess` 限漂移） |
| 延迟与唤醒 | `PA_SINK_DYNAMIC_LATENCY`（8–64 ms）、`asl-sink`（nice -16）、Dekker `SeqCst` `playback_wake` + 1 s 看门狗 | `PA_SOURCE_DYNAMIC_LATENCY`（8–64 ms）、`asl-source`（nice -16）、独立 `capture_wake`、`PA_SOURCE_MESSAGE_GET_LATENCY` |

- **输出回退与动态延迟**：`max_rewind = (high_water - water_floor) × FRAME_BYTES`（8 ms 时为 0，64 ms 允许无锁回退至 `water_floor`）；延迟下调前先 `pa_sink_request_rewind` 再缩减 `max_rewind`。`pa_sink_render_into_full` 直接写入环的 1–2 段连续切片并叠加可回退的 10 ms（480 帧）线性 Duck 斜坡；滞回水线 `[low_water, high_water]` 欠载按 `+effective_burst` 上调，稳定 5 s 后回落。
- **采集零拷贝投递**：Oboe 输入回调按声道数直拷或均权下混并将 `i16` 转为 `f32`，溢出丢最新绝不阻塞实时线程；`PostBuffer` 持有单块约 64 KiB `pa_memblock`，每次 `pa_source_post` 直接按 `chunk.index` 子切片写入并推进偏移，停流立即 `pa_memblock_unref`。

### 焦点状态机、权限门禁与 `monitor` 隔离

- **无锁焦点与代际防抢焦**：`AudioServer` 经异步 UniFFI 暴露 `nextActivity`（`active` + `generation`）与 `setFocus(FocusMode)`，无锁更新带 `CLOSED` 位的 `FocusState`（`AtomicU8`）并唤醒 `playback_wake`。`AUDIOFOCUS_LOSS`/`FAILED` 后按 `suppressedGeneration` 阻止旧流反复抢焦，新流自增 `generation` 后自动恢复。
- **采集门禁与 `asl_output.monitor` 隔离**：`PA_CORE_HOOK_SOURCE_OUTPUT_{FIXATE,PUT,STATE_CHANGED,MOVE_FINISH}` 在入口严格过滤 `source == asl_input`，完全不干涉 `asl_output.monitor` 环回录制。`_FIXATE` 实时回调 `hasRecordAudioPermission()`，未授权立即返回 `PA_HOOK_CANCEL`（`-PA_ERR_ACCESS`），运行时授权变更即刻生效。
- **零 JNI 实时线程与租约吊销强杀**：采集需求经 `watch` 通道与 `nextCaptureDemand()` 异步通知采集 Actor，`asl-source` 零 JNI 回调；冷后台 FGS 被拒或 Supervisor 重启触发 `onRevoked` 时，`setCaptureAuthorized(false)` 立即关闭 Oboe 输入流并在主循环调用 `pa_source_output_kill` 断开全部 `asl_input` 客体流。

## 能力边界与快速示例

- **资源配额与限制**：`MAX_STREAMS_PER_DIRECTION = 32`、`MAX_SAMPLES = 32`、`MAX_CACHED_BYTES = 16 MiB`；ALSA 插件仅作用于 `default` 设备，显式指定 `hw:` 仍会直接查询内核声卡并失败。
- **实测与验证入口**：空闲零唤醒、MMAP Exclusive 延迟与多路并发实测见[音频性能与资源开销](../../results/audio.md)，宿主机真机测试入口见[测试与工具索引](../../testing/overview.md)。

| 客体音频框架 | 配置方式 | 验证命令 |
| --- | --- | --- |
| 原生 `libpulse`（`paplay` / `parec` / `mpv` / `SDL2`） | 直接读取 `PULSE_SERVER`，无需额外配置 | `pactl info` / `paplay example.wav` / `parec --channels=1 --rate=48000 --format=float32le rec.raw` |
| ALSA | 安装 `libasound2-plugins`，在 `~/.asoundrc` 加入 `</mnt/asl/opt/audio/alsa/pulse.conf>` | `aplay -D default example.wav` / `arecord -D default -f S16_LE -r 48000 -c 1 -d 3 rec.wav` |
| Guest PipeWire | 安装 `libpipewire-module-pulse-tunnel`，建软链 `~/.config/pipewire/pipewire.conf.d/90-asl-audio.conf -> /mnt/asl/opt/audio/pipewire/pulse-tunnel.conf` | `pw-play --target asl_output example.wav` / `pw-record --target asl_input rec.wav` |
