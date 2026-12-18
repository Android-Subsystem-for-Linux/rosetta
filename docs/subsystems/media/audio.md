# 音频子系统（PulseAudio + Oboe）

[文档目录](../../README.md) · [图形与媒体架构](architecture.md) · [运行期资产](../kernel/assets-and-rootfs.md) · [音频真机性能与开销](../../results/audio.md) · [术语表](../../guide/glossary.md)

**全局只运行一个常驻独立 Employee 进程 `AudioTrade`（`TradeKey("audio")`、`persistentArguments = Arguments`、`retainSelf = true`），内置嵌入式 PulseAudio 17.0 服务与 Google Oboe（AAudio Fast Track）输出，固定监听 `<filesDir>/audio/pulse/native`。** 容器声明 `--label dev.asl.audio=true` 后自动挂入该 Unix socket 并获得 `PULSE_SERVER=unix:/mnt/asl/run/pulse/native`，多容器并发播放由单一 PulseAudio 原生混音，全局只向 Android 申请一份音频焦点；空闲时彻底关闭 Oboe 硬件流与 AudioFlinger 音轨、放弃焦点，保持零 CPU 唤醒。

```mermaid
flowchart TB
    subgraph Guest["1. Linux 容器（支持多容器并发混音）"]
        ALSA["ALSA 应用 + pulse.conf"] --> PAApp["libpulse 客户端<br/>（pacat / mpv / Firefox 等）"]
        PW["Guest PipeWire + pulse-tunnel"] --> PAApp
    end
    subgraph Sentry["2. gVisor Sentry"]
        UDS["decorfs 宿主 UDS（/mnt/asl/run/pulse/native）<br/>同 UID SO_PASSCRED · SCM_RIGHTS（memfd / eventfd）"]
    end
    PAApp --> UDS
    subgraph AudioEmployee["3. Android AudioTrade（全局常驻 Employee）"]
        PA["asl-pa 线程：嵌入式 PulseAudio 17.0<br/>pa_core（memfd SHM + srbchannel=true）<br/>SINK_INPUT_{PUT,STATE_CHANGED} 活动代际 hook"]
        Sink["asl-sink 线程（nice -16）<br/>asl_output / asl-oboe（PA_SINK_DYNAMIC_LATENCY + max_rewind）<br/>eventfd 唤醒 + 滞回水线 + 10 ms Duck 斜坡"]
        Act["AudioSession 单协程 Actor + FocusStateMachine<br/>UniFFI nextActivity(active, generation) ↔ AudioFocus"]
        Ring["零 scratch SPSC Ring（4096–32768 帧）<br/>AtomicU64(written, read_end) + read_done 无锁回退 / Observer 实时读延迟"]
        Oboe["Oboe 实时回调线程（ADPF + XRun 调谐）<br/>AAudio MMAP Exclusive（优先）/ Fast Track"]
        PA --> Sink --> Ring --> Oboe
        PA -.->|"Atomic generation + eventfd"| Sink
        Oboe -.->|"Dekker SeqCst eventfd"| Sink
        Sink -.->|"tokio::sync::watch"| Act
        Act -.->|"Atomic FocusState + eventfd"| Sink
    end
    UDS --> PA
    Oboe --> AF["Android audioserver / AudioFlinger"]
```

## 进程隔离与零空闲设计

`runtime/audio/android`（包 `com.github.asl.sys.audio`）只依赖 `//framework/process/runtime`，不依赖 `//runtime/core/android`；移除该模块不影响 Boss 或 Sentry 行为。Sentry 进程不加载 `libasl.audio.so`。

- **持久化目录同 inode**：`Endpoint::reserve` 永久保留 `<filesDir>/audio/pulse/` 目录，重启时仅重建其下的 `native` socket 文件，保证已运行容器的 `decorfs` bind 挂载持续指向同一目录 inode。
- **跨重启保活**：`AudioTrade` 声明 `retainSelf = true`，Boss 进程重启期间音频服务保持存活并由新 Boss 认养；异常崩溃时由 `EmployeeTree` 按常驻工种退避策略（1 s～60 s）自动拉起。
- **空闲零开销**：所有客体流停止后，sink 在排空剩余尾帧（≤ 500 ms）后彻底关闭 Oboe 硬件流、停用 `pa_rtpoll` 定时器并经 `ActivityReceiver` 通知 `AudioSession` 放弃 Android 音频焦点；此时进程内无活跃 AudioFlinger 音轨、无定时轮询，CPU 占用回落至 0%（实测见[音频真机性能与开销](../../results/audio.md)）。

## 嵌入式 PulseAudio 17.0 与实时输出管线

`framework/pulseaudio` 与 `framework/oboe` 由 Bazel 直接编译并审计嵌入式 PulseAudio 17.0（`libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`libprotocol-native.so`）、独立共享库 `libsndfile.so`（1.2.2）、`libspeexdsp.so`（1.2.1）与 `liboboe.so`（`@oboe` 官方 Google Oboe 1.11.2 归档配 `bazel/patches/oboe.patch` 与 `bazel/overlays/oboe.BUILD.bazel`，经 `cxx.rs` 桥接至 Rust），由 `runtime/audio/native` 组合产出 `libasl.audio.so`（共享唯一 `libc++_shared.so`），全部 8 个音频 `.so` 纳入 16 KB 页对齐与 Android API 29 符号审计。

| 组件与参数 | 现行实现 | 设计依据 |
|---|---|---|
| `pa_core` 与传输通道 | `pa_core_new(api, true, true, 4 MiB)`（`shared=true, enable_memfd=true`）、`srbchannel = true`，启用 `memfd` 零拷贝共享内存与 `srbchannel` 环形控制通道 | 跨沙箱协作由两处通用契约支撑：① `decorfs` 的 `hostPeerCredsEndpoint` 对同宿主 UID 的外部 UDS 合成 `SO_PASSCRED` 凭据（满足 PulseAudio SHM/srbchannel 同 UID 校验）；② gVisor `eventfd` 在读/写外部导入的阻塞宿主 `eventfd`（`!sentryOwnedHostfd`）前先执行非阻塞就绪探测，既不阻塞 `efd.mu` 也不篡改共享给 `pa_fdsem` 的宿主 `O_NONBLOCK`。高并发低延迟流下将 Sentry CPU 降低 2.3×、总 CPU 降低 2.2×（见[性能与开销](../../results/audio.md)）；客户端断连时自动解除全部 client memfd 映射 |
| 动态延迟 Sink、无锁回退与事件驱动调度 | 节点名 `asl_output`、驱动名 `asl-oboe`、描述 `ASL Audio`；固定 `float32le`、48 kHz、立体声；启用 `PA_SINK_DYNAMIC_LATENCY`（初始范围 8–64 ms、初始 `max_request` 8 ms），`update_requested_latency` 与 `sync_active_latency` 随 `high_water` 动态同步 `max_request` 与 `max_rewind = (high_water - water_floor) × FRAME_BYTES`（低延迟 8 ms 模式下为 0，长缓冲 64 ms 模式下支持回退至 `water_floor` 安全余量；延迟下调前先 `pa_sink_request_rewind` 再缩减 `max_rewind`，对齐上游 `alsa-sink.c` 契约并在设备开启回调期屏蔽重入）；`asl-sink` 提权至 `THREAD_PRIORITY_AUDIO`（nice -16，回退 -10），以 `eventfd`（`WakeEvent` Dekker `SeqCst` 协议）替代固定周期轮询，仅保留 1 s 回调卡死看门狗；`GET_LATENCY` 经 `RefCell<LiveLatency>` 与 `ring::Observer` 无锁实时回报硬件延迟 + 环内排队时长 | 消除 20 ms 固定下限与 `protocol-native` 单向拉高 `tlength` 的问题，使低延迟流与硬件 burst 相位锁定，长缓冲流在突发短音效、音量/静音、Seek 或 Duck 切换时可无锁回退至 ~8 ms 安全余量响应而不必等待 64 ms 批次播完 |
| 零 `scratch` 可回退 SPSC `Ring`、滞回水线与 Oboe Exclusive 调谐 | `ring::channel` 拆分为独占 `Producer`/`Consumer` 与只读 `Observer`，以单 `AtomicU64(written: u32, read_end: u32)` + `read_done: AtomicU32` 维护全时刻 `read_done <= read_end <= written <= read_done + capacity`，容量按缩放后的 `effective_burst` 派生 `(effective_burst × 4).next_power_of_two().clamp(4096, 32768)`；`pa_sink_render_into_full` 直接写入环的 1–2 段连续切片并叠加 10 ms（480 帧）支持 `rewind` 回退的线性 Duck 斜坡；滞回水线 `[low_water, high_water]` 在欠载时按 `+effective_burst` 上调（不超过 `max_water`）、连续稳定 5 s 后回落；Oboe 输出优先请求 `SharingMode::Exclusive`（AAudio MMAP 直通，不支持或被占时自动降级 `Shared`），按 `device_id` 做一次性 `i16` Exclusive 探测缓存与防抢占震荡冷却（同 `device_id` 5 s 内 ≥ 2 次独占断连冷却 10 s，切路由即刻清零），保持 `2×raw_burst` 初始双缓冲、`SampleRateConversionQuality::Medium`、ADPF 性能提示与 8 次回调预热后的硬件延迟范围过滤校准（`period_ms..=500 ms`）及单调 XRun 缓冲上调（上限 `min(capacity, 8×burst)`，流内不缩减），已播 ≥ 1 s 断连触发零延迟重开，尾帧排空（`draining`）不误增欠载且遇断连立即销毁死流 | 在支持 AAudio MMAP Exclusive 的设备上绕过 AudioFlinger FastMixer 降低硬件延迟，同时兼顾仅支持 `I16` MMAP 的设备、防独占抢占震荡与 44.1/8 kHz `FilterAudioStream` burst 错配；实时回调零分配、零互斥锁、零自旋 |
| 资源与安全上限 | `MAX_STREAMS_PER_DIRECTION = 32`、`MAX_SAMPLES = 32`、`MAX_CACHED_BYTES = 16 MiB`（`runtime/audio/native/src/pulse/limits.rs`） | 防止容器内异常客户端耗尽常驻音频进程内存或音轨配额 |
| 活动代际与无锁音频焦点状态机 | `AudioServer` 通过 `#[uniffi::export(async_runtime = "tokio")]` 导出 `open`、`nextActivity`（`tokio::sync::watch` 推送 `PlaybackActivity { active, generation }`）、`setFocus(FocusMode)` 与 `shutdown`；`setFocus` 通过带独立 `CLOSED` 终态位的 `FocusState`（`AtomicU8`）与 `WakeEvent` 无锁直达 `asl-sink`（不经 `pa_threaded_mainloop_lock` 或 `spawn_blocking`），`shutdown` 先锁存 `CLOSED` 位同时保留关闭前最后一态保护尾帧排空；`asl-pa` 的 `SINK_INPUT_{PUT,STATE_CHANGED}` 核心 hook 在流进入 `RUNNING` 时原子递增 `start_generation` 并通过 `WakeEvent` 唤醒 sink；`AudioSession` 单协程 Actor 经 `FocusStateMachine` 将焦点回调映射为 `Play` / `Duck`（10 ms 平滑衰减，活跃长缓冲下触发 rewind 快速生效）/ `Suspend`（暂停输出） | `AUDIOFOCUS_LOSS` 或 `FAILED` 后按 `suppressedGeneration` 阻止旧流反复抢焦，容器新起流或恢复暂停时递增 `generation` 自动重新申焦恢复出声，多容器共享唯一 Android 音频焦点 |

## 容器接入与客体客户端配置

APK 构建将 `runtime/audio/native/assets/guest/` 经 `//runtime/audio/native:guest_payload` 打包进 `assets/mnt.erofs` 的 `opt/audio/`，随 EROFS 镜像只读挂载暴露在容器 `/mnt/asl/opt/audio/`：

- **Docker Engine 容器**：声明 `--label dev.asl.audio=true`（或在 Arcane 本地容器面板开启音频开关），引擎自动将 `<filesDir>/audio/pulse/` 只读 bind 挂载到 `/mnt/asl/run/pulse`、挂载可写 `tmpfs` `/mnt/asl/run/xdg`，并为初始进程与 `docker exec` 注入 `PULSE_SERVER=unix:/mnt/asl/run/pulse/native` 与 `XDG_RUNTIME_DIR=/mnt/asl/run/xdg`。
- **手动 OCI / runsc 容器**：为允许宿主 UDS 的容器增加 `/mnt/asl/run/pulse` 只读 bind（源目录由 `AudioTrade.socketDirectory(context)` 提供）并设置 `PULSE_SERVER=unix:/mnt/asl/run/pulse/native`。

| 客体音频框架 | 配置方式 | 验证命令 |
|---|---|---|
| 原生 `libpulse`（`paplay`/`pacat`/`mpv`/`SDL2` 等） | 直接读取 `PULSE_SERVER`，无需额外配置 | `pactl info` / `paplay example.wav` |
| ALSA | 安装发行版 PulseAudio 插件（Debian/Ubuntu 为 `libasound2-plugins`），在 `~/.asoundrc` 加入一行 `</mnt/asl/opt/audio/alsa/pulse.conf>`（仅作用于 `default`，显式 `hw:` 仍查内核声卡） | `aplay -D default example.wav` |
| Guest PipeWire | 安装 PipeWire、会话管理器与 `libpipewire-module-pulse-tunnel`，在 `${XDG_CONFIG_HOME:-$HOME/.config}/pipewire/pipewire.conf.d/` 建软链 `90-asl-audio.conf -> /mnt/asl/opt/audio/pipewire/pulse-tunnel.conf` 后重启 PipeWire（默认请求 30 ms 延迟） | `pw-play --target asl_output example.wav` |

参考文档：[ALSA PulseAudio 插件配置](https://wiki.freedesktop.org/Software/PulseAudio/Documentation/User/PerfectSetup/) · [PipeWire Pulse Tunnel](https://pipewire.pages.freedesktop.org/pipewire/page_module_pulse_tunnel.html) · 宿主机真机 Oboe 验证入口：`bazel run --config=local //tools/device -- audio-oboe -serial <序列号>`。
