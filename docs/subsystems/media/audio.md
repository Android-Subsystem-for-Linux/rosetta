# 音频子系统（PulseAudio + Oboe）

[文档目录](../../README.md) · [图形与显示架构](../graphics/architecture.md) · [运行期资产](../kernel/assets-and-rootfs.md) · [音频真机性能与开销](../../results/audio.md) · [术语表](../../guide/glossary.md)

> 对应代码：`runtime/audio/` · `guest/audio/` · `bindings/pulseaudio/` · `bindings/oboe/`

**ASL 通过全局按需单例 Employee 进程 `AudioService` 为容器提供低延迟全双工音频服务，内置嵌入式 PulseAudio 17.0 与 Google Oboe 播放和麦克风采集管线。** 声明 `--label dev.asl.audio=true` 的容器自动挂载同一 PulseAudio 套接字并获得 `PULSE_SERVER` 变量，多容器并发播放与录音由单一实例原生混音和分发；空闲时彻底关闭硬件流并释放音频焦点与麦克风前台服务租约，保持零 CPU 唤醒。

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器（支持多容器并发混音与采集）"]
        ALSA["ALSA 应用 + pulse.conf"] --> PAApp["libpulse 客户端<br/>（paplay / parec / mpv / Firefox 等）"]
        PW["Guest PipeWire + pulse-tunnel<br/>（asl_output + asl_input）"] --> PAApp
    end
    subgraph Sentry["2. gVisor Sentry"]
        UDS["decorfs 宿主 UDS（/mnt/asl/run/pulse/native）<br/>同 UID SO_PASSCRED · SCM_RIGHTS（memfd / eventfd）"]
    end
    PAApp --> UDS
    subgraph AudioEmployee["3. Android AudioService（按需共享单例 Employee）"]
        PA["asl-pa 线程：嵌入式 PulseAudio 17.0<br/>pa_core（memfd SHM + srbchannel=true）<br/>SINK_INPUT / SOURCE_OUTPUT hook（按 asl_input 过滤）"]
        Sink["asl-sink 线程（nice -16）<br/>asl_output（48 kHz 立体声 f32）<br/>playback_wake + 滞回水线 + 10 ms Duck"]
        Source["asl-source 线程（nice -16）<br/>asl_input（48 kHz 单声道 f32）<br/>capture_wake + 64 KiB memblock 子切片"]
        FocusAct["AudioSession 播放焦点 Actor<br/>FocusStateMachine ↔ AudioFocus"]
        CapAct["AudioSession 采集授权 Actor<br/>RECORD_AUDIO + SupervisorService microphone FGS"]
        Ring["输出 SPSC Ring（可回退）"]
        CapRing["采集 SPSC CaptureRing（双 AtomicU32）"]
        OboeOut["Oboe 输出回调（Exclusive/Shared + ADPF）"]
        OboeIn["Oboe 输入回调（Shared + VoiceRecognition）"]
        PA --> Sink --> Ring --> OboeOut
        OboeIn --> CapRing --> Source --> PA
        Sink -.->|"watch / FocusState"| FocusAct
        PA -.->|"hasRecordAudioPermission"| CapAct
        Source -.->|"watch / CaptureDemand"| CapAct
    end
    UDS --> PA
    OboeOut --> AF["Android audioserver / AudioFlinger"]
    AF --> OboeIn
```

## 进程隔离与零空闲设计

`runtime/audio/kotlin`（包 `com.github.asl.sys.audio`，归属可选 **`split_audio`**）通过 `AudioDriver` SPI 接入 `SentryService`，并注册共享单例 `AudioService`（`EmployeeType("audio")`、`SharedSingleton(EmptyArgument)`、`retainSelf = true`），固定监听 `<dataDir>/run/audio/pulse/native`。

音频模块对其他 `runtime/*` 兄弟零依赖，Sentry 进程也不加载 `libasl.audio.so`。未安装 `split_audio` 时，请求 `dev.asl.audio=true` 直接抛出 `FeatureNotInstalledException`，未启用音频的容器与 Supervisor 不受影响。

- **持久化目录同 inode**：`Endpoint::reserve` 永久保留 `<dataDir>/run/audio/pulse/` 目录，重启时仅重建其下的 `native` socket 文件，确保运行中容器的 `decorfs` bind 挂载持续指向同一目录 inode。
- **按需拉起与跨重启保活**：空载时不预启动 `AudioService`。首个 `dev.asl.audio=true` 容器（含共享网络子容器）经 `EmployeeHost.ensureSingleton` 拉起并共享该实例。Supervisor 重启期间 `AudioService` 因 `retainSelf = true` 保持存活并由新 Supervisor 认养；组件槽位紧张触发 `trim()` 且 `AudioServer.isIdle()` 为真（零客户端、无排空回放或采集流）时自动退出回收。
- **空闲零开销**：
  - **播放侧**：全部客体播放流停止后，在 ≤ 500 ms 尾帧排空后彻底关闭 Oboe 输出流并放弃 `USAGE_MEDIA` 音频焦点。
  - **采集侧**：`asl_input` 活跃流归零的瞬间（0 ms，零尾排空）关闭 Oboe 输入流、释放 `PostBuffer` 内存块并退还 `FOREGROUND_SERVICE_TYPE_MICROPHONE` 租约，使 Android 12+ 麦克风隐私绿点立即熄灭、CPU 占用回落至 0%（实测见[音频真机性能与开销](../../results/audio.md)）。
- **有序析构**：`Server::drop` 停止主循环后严格按 `_listener -> _protocol -> _source -> _sink -> _core -> mainloop` 逆依赖顺序释放。

## 嵌入式 PulseAudio 17.0 与全双工 Oboe 管线

音频原生栈由仓库根 Bazel 统一编译，全部 8 个音频 `.so` 共享唯一 `libc++_shared.so`，并纳入 16 KB 页对齐与 Android API 29 符号审计：

| 组件 | 归属模块 | 产出库与关键机制 |
| --- | --- | --- |
| **PulseAudio 17.0** | `bindings/pulseaudio` | `libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`libprotocol-native.so`，提供嵌入式 `pa_core` 与原生协议服务端 |
| **编解码与重采样依赖** | `bindings/pulseaudio` | 独立共享库 `libsndfile.so`（1.2.2）与 `libspeexdsp.so`（1.2.1） |
| **Oboe 1.11.2 与服务实现** | `bindings/oboe`、`runtime/audio/rust` | `liboboe.so` 与 `libasl.audio.so`；经 `cxx.rs` 桥接至 Rust，并通过进程全局 `OPEN_LOCK` 串行化全部 `openStream()` 以规避全双工下的全局 MMAP 策略竞态 |

| 关键参数 | 输出（`asl_output`） | 采集（`asl_input`） |
| --- | --- | --- |
| 节点与驱动 | `asl_output` / `asl-oboe` / `ASL Audio` | `asl_input` / `asl-oboe` / `ASL Microphone`（`configured_default_source` 锁定） |
| 音频规格 | `float32le`、48 kHz、立体声（2 ch） | `float32le`、48 kHz、单声道（1 ch，局部 spec，不改写 `core->default_sample_spec`） |
| Oboe 策略 | `Output`、`Exclusive` 优先（按 `device_id` 缓存 `i16` 探测并带防抢占冷却）、`2×burst` + `XRunTuner` | `Input`、`Shared`、`VoiceRecognition`、`LowLatency`、`Mono` + `setChannelConversionAllowed(true)`、`Float`→`I16` 回退、保留最大输入 FIFO |
| 无锁 SPSC 环 | `ring`（单 `AtomicU64` + `read_done`，可回退，4096–32768 帧） | `capture_ring`（双 `AtomicU32`，无 CAS / 无回退 / 无补零，溢出丢最新 + `skip_excess` 限漂移） |
| 延迟与线程 | `PA_SINK_DYNAMIC_LATENCY`（8–64 ms）、`asl-sink`（nice -16）、独立 `playback_wake` | `PA_SOURCE_DYNAMIC_LATENCY`（8–64 ms）、`asl-source`（nice -16）、独立 `capture_wake`、`PA_SOURCE_MESSAGE_GET_LATENCY` |
| 安全上限与关闭 | `MAX_STREAMS_PER_DIRECTION = 32`、`MAX_SAMPLES = 32`、`MAX_CACHED_BYTES = 16 MiB`；空闲 ≤ 500 ms 排空 | 共享方向流上限；空闲 0 ms 立即关闭硬件流 |

### `memfd` 共享内存与 `srbchannel`

`pa_core_new(api, true, true, 4 MiB)` 开启 `shared=true`、`enable_memfd=true` 与 `srbchannel=true`，客户端断连自动解除全部 memfd 映射。跨沙箱协作由两处通用契约支撑：

- `decorfs` 的 `hostPeerCredsEndpoint` 对同宿主 UID 外部 UDS 合成 `SO_PASSCRED` 凭据，满足 PulseAudio SHM 与 `srbchannel` 的同 UID 校验。
- gVisor `eventfd` 在读/写外部导入的阻塞宿主 `eventfd`（`!sentryOwnedHostfd`）前先做非阻塞就绪探测，既不阻塞 `efd.mu`，也不篡改共享给 `pa_fdsem` 的宿主 `O_NONBLOCK`。高并发低延迟流下可将 Sentry CPU 降低 2.3×、总 CPU 降低 2.2×，见[音频真机性能与开销](../../results/audio.md)。

### 输出管线：动态延迟、无锁回退与音频焦点

- **动态延迟与 `max_rewind`**：`update_requested_latency` 与 `sync_active_latency` 随 `high_water` 同步 `max_request` 与 `max_rewind = (high_water - water_floor) × FRAME_BYTES`。8 ms 低延迟下 `max_rewind` 为 0；64 ms 长缓冲允许无锁回退至 `water_floor`，及时响应突发音效、音量/静音、Seek 与 Duck。延迟下调前先 `pa_sink_request_rewind` 再缩减 `max_rewind`。
- **事件驱动唤醒**：`asl-sink` 使用基于 Dekker `SeqCst` `eventfd` 的 `playback_wake` 替代周期轮询，仅保留 1 s 回调卡死看门狗；`GET_LATENCY` 经 `ring::Observer` 实时回报硬件延迟与环内排队时长。
- **零 `scratch` 可回退 SPSC `Ring`**：`ring::channel` 拆分为独占 `Producer` / `Consumer` 与只读 `Observer`，维持 `read_done <= read_end <= written <= read_done + capacity`。`pa_sink_render_into_full` 直接写入环的 1–2 段连续切片并叠加可回退的 10 ms（480 帧）线性 Duck 斜坡；滞回水线 `[low_water, high_water]` 欠载时按 `+effective_burst` 上调，连续稳定 5 s 后回落。
- **无锁 `FocusState` 与活动代际状态机**：`AudioServer` 经 Tokio 异步 UniFFI 导出 `nextActivity`（携带 `active` 与 `generation`）和 `setFocus(FocusMode)`。`setFocus` 无锁更新带独立 `CLOSED` 位的 `FocusState`（`AtomicU8`）并唤醒 `playback_wake`。`AudioSession` 播放焦点 Actor 经 `FocusStateMachine` 映射为 `Play` / `Duck` / `Suspend`，在 `AUDIOFOCUS_LOSS` 或 `FAILED` 后按 `suppressedGeneration` 阻止旧流反复抢焦，新流启动自增 `generation` 后自动恢复。

### 采集管线（`asl_input`）：零拷贝投递、权限与前台服务隔离

- **专用无锁 `CaptureRing` 与动态唤醒**：Oboe 输入回调按运行时声道数单声道直拷或均权下混，并将 `i16` 按 `1 / 32768` 转为 `f32`；溢出时丢弃最新样本并计数 overrun，绝不阻塞实时线程。`asl-source` 按 `pa_source_get_requested_latency_within_thread` 动态调整唤醒水线，消费前用 `skip_excess` 截断超额旧帧防止延迟漂移；初始硬件延迟取 `raw_burst / device_rate`，经 8 次回调预热后按范围过滤校准。
- **零拷贝池子切片投递**：`PostBuffer` 持有单块 `pa_memblock_new(pool, usize::MAX)`（约 64 KiB），每次 `pa_source_post` 直接将样本写入当前 `chunk.index` 偏移并推进索引，仅在剩余字节不足时分配新块，停止或析构时立即 `pa_memblock_unref`，避免每 4 ms 突发分配池块或触发拷贝。
- **权限门禁与 `asl_output.monitor` 隔离**：
  - `MicrophonePermission`（`@AutoService(RuntimePermission::class)`、`id = "microphone"`、`order = 300`）向统一权限框架声明 `RECORD_AUDIO`，清单同时声明 `FOREGROUND_SERVICE_MICROPHONE` 与 `android.hardware.microphone required="false"`。
  - `PA_CORE_HOOK_SOURCE_OUTPUT_{FIXATE,PUT,STATE_CHANGED,MOVE_FINISH}` 在入口严格过滤 `source == asl_input`，完全不干涉 `asl_output.monitor` 环回录制。
  - `_FIXATE` 实时回调 Kotlin `hasRecordAudioPermission()`，未授权时返回 `PA_HOOK_CANCEL`（`-PA_ERR_ACCESS`），使 `parec` / `arecord` 立即收到 `Access denied` 而非挂起，且运行时授权变更立即生效。
- **独立采集 Actor 与 `SupervisorService` 麦克风 FGS 租约**：
  - **与播放焦点解耦**：采集生命周期独立于 `FocusStateMachine`，录音不申请 `USAGE_MEDIA` 焦点，也不受播放焦点丢失影响。
  - **异步唤醒实时零 JNI**：`asl_input` 需求变化经 `watch` 通道（`CaptureDemand` 含 `active` 与 `generation`）和 `AudioServer.nextCaptureDemand()` 异步通知采集 Actor，实时线程 `asl-source` 零 JNI / ART 回调。
  - **按 API 租约与吊销强杀**：API 30+ 经 `EmployeeService.acquireForegroundService(FOREGROUND_SERVICE_TYPE_MICROPHONE, onRevoked = ...)` 向 `SupervisorService` 租用麦克风 FGS（`runtime/audio/kotlin/BUILD.bazel` 通过 `service_fgs_types` 自动聚合到清单）；API 29 仅校验 `RECORD_AUDIO`。若冷后台被拒或 Supervisor 重启触发 `onRevoked`，`setCaptureAuthorized(false)` 立即关闭 Oboe 输入流并经 `outq` 在主循环调用 `pa_source_output_kill` 断开 `asl_input` 全部客体流，杜绝空转。

## 容器接入与客体客户端配置

`guest/audio/assets/` 经 `//guest/audio:audio_erofs` 与 `erofs_elf_so` 封装为 16 KiB ELF64 只读库 `lib/arm64-v8a/libasl.erofs.features.audio.so`，容器声明 `dev.asl.audio=true` 时由 Sentry 懒挂至 `/mnt/asl/opt/audio/`（资产挂载机制见[运行期资产](../kernel/assets-and-rootfs.md)）：

- **Docker Engine 容器**：声明 `--label dev.asl.audio=true`（或在 WebUI 本地容器面板开启音频开关），引擎自动将 `<dataDir>/run/audio/pulse/` 只读 bind 挂载到 `/mnt/asl/run/pulse`、挂载可写 `tmpfs` `/mnt/asl/run/xdg`，并为初始进程与 `docker exec` 注入 `PULSE_SERVER=unix:/mnt/asl/run/pulse/native` 与 `XDG_RUNTIME_DIR=/mnt/asl/run/xdg`。
- **手动 OCI / runsc 容器**：声明 `dev.asl.audio=true` 注解以触发 `SentryService` 拉起 `AudioService`，增加 `/mnt/asl/run/pulse` 只读 bind（源目录取自 `AudioService.socketDirectory(context)`）并设置 `PULSE_SERVER=unix:/mnt/asl/run/pulse/native`。

| 客体音频框架 | 配置方式 | 验证命令 |
| --- | --- | --- |
| 原生 `libpulse`（`paplay` / `parec` / `pacat` / `mpv` / `SDL2`） | 直接读取 `PULSE_SERVER`，无需额外配置 | `pactl info` / `paplay example.wav` / `parec --channels=1 --rate=48000 --format=float32le rec.raw` |
| ALSA | 安装 `libasound2-plugins`，在 `~/.asoundrc` 加入 `</mnt/asl/opt/audio/alsa/pulse.conf>`（仅作用于 `default`，显式 `hw:` 仍查内核声卡） | `aplay -D default example.wav` / `arecord -D default -f S16_LE -r 48000 -c 1 -d 3 rec.wav` |
| Guest PipeWire | 安装 PipeWire 与 `libpipewire-module-pulse-tunnel`，在 `${XDG_CONFIG_HOME:-$HOME/.config}/pipewire/pipewire.conf.d/` 建软链 `90-asl-audio.conf -> /mnt/asl/opt/audio/pipewire/pulse-tunnel.conf` 后重启（同时暴露 `asl_output` 与带 `nofail` 的 `asl_input`） | `pw-play --target asl_output example.wav` / `pw-record --target asl_input rec.wav` |

参考文档：[ALSA PulseAudio 插件配置](https://wiki.freedesktop.org/Software/PulseAudio/Documentation/User/PerfectSetup/) · [PipeWire Pulse Tunnel](https://pipewire.pages.freedesktop.org/pipewire/page_module_pulse_tunnel.html) · 宿主机真机 Oboe 验证入口：`bazel run --config=local //tests/device -- audio-oboe --serial <序列号>`。
