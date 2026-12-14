# 音频子系统（PulseAudio + Oboe）

[文档目录](../../README.md) · [图形与媒体架构](architecture.md) · [运行期资产](../kernel/assets-and-rootfs.md) · [音频真机性能与开销](../../results/audio.md) · [术语表](../../guide/glossary.md)

**全局只运行一个常驻独立 Worker 进程 `AudioRole`（`RoleKey("audio")`、`persistentArguments = Arguments`、`retainSelf = true`），内置嵌入式 PulseAudio 17.0 服务与 Google Oboe（AAudio Fast Track）输出，固定监听 `<filesDir>/audio/pulse/native`。** 容器声明 `--label dev.rosetta.audio=true` 后自动挂入该 Unix socket 并获得 `PULSE_SERVER=unix:/mnt/asl/run/pulse/native`，多容器并发播放由单一 PulseAudio 原生混音，全局只向 Android 申请一份音频焦点；空闲时彻底关闭 Oboe 硬件流与 AudioFlinger 音轨、放弃焦点，保持零 CPU 唤醒。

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
    subgraph AudioWorker["3. Android AudioRole（全局常驻 Worker）"]
        PA["rosetta-pa 线程：嵌入式 PulseAudio 17.0<br/>pa_core（memfd SHM + srbchannel=true）"]
        Sink["rosetta-sink 线程<br/>asl_output / asl-oboe（f32le 48 kHz 2ch）"]
        Act["AudioSession 单协程 Actor<br/>UniFFI nextActivity() ↔ AudioFocus"]
        Ring["无锁 SPSC Ring（4096–32768 帧）<br/>自适应水线（2×burst ～ 3×burst+）"]
        Oboe["Oboe 实时回调线程<br/>AAudio Fast Track"]
        PA --> Sink --> Ring --> Oboe
        Sink -.->|"tokio::sync::watch"| Act
        Act -.->|"setFocus(Play/Duck/Suspend)"| PA
    end
    UDS --> PA
    Oboe --> AF["Android audioserver / AudioFlinger"]
```

## 进程隔离与零空闲设计

`runtime/audio/android`（包 `com.github.rosetta.sys.audio`）只依赖 `//framework/worker/runtime`，不依赖 `//runtime/core/android`；移除该模块不影响 Supervisor 或 Sentry 行为。Sentry 进程不加载 `librosetta_audio.so`。

- **持久化目录同 inode**：`Endpoint::reserve` 永久保留 `<filesDir>/audio/pulse/` 目录，重启时仅重建其下的 `native` socket 文件，保证已运行容器的 `decorfs` bind 挂载持续指向同一目录 inode。
- **跨重启保活**：`AudioRole` 声明 `retainSelf = true`，Supervisor 进程重启期间音频服务保持存活并由新 Supervisor 认养；异常崩溃时由 `WorkerTree` 按常驻角色退避策略（1 s～60 s）自动拉起。
- **空闲零开销**：所有客体流停止后，sink 在排空剩余尾帧（≤ 500 ms）后彻底关闭 Oboe 硬件流、停用 `pa_rtpoll` 定时器并经 `ActivityReceiver` 通知 `AudioSession` 放弃 Android 音频焦点；此时进程内无活跃 AudioFlinger 音轨、无定时轮询，CPU 占用回落至 0%（实测见[音频真机性能与开销](../../results/audio.md)）。

## 嵌入式 PulseAudio 17.0 与实时输出管线

`runtime/audio/native` 由 Bazel 直接编译嵌入式 PulseAudio 17.0（`libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`libprotocol-native.so`）、独立共享库 `libsndfile.so`（1.2.2）、`libspeexdsp.so`（1.2.1）、`liboboe.so`（`3rdparty/oboe-rs` 原生 Bazel 模块编译的 Google Oboe 1.11.2）及 `librosetta_audio.so`（共享唯一 `libc++_shared.so` 与 `libmimalloc.so`；`<execinfo.h>` API 29–32 Bionic 兼容层复用共享模块 `//framework/bionic-compat:execinfo`），全部 8 个音频 `.so` 纳入 16 KB 页对齐与 Android API 29 符号审计。

| 组件与参数 | 现行实现 | 设计依据 |
|---|---|---|
| `pa_core` 与传输通道 | `pa_core_new(api, true, true, 4 MiB)`（`shared=true, enable_memfd=true`）、`srbchannel = true`，启用 `memfd` 零拷贝共享内存与 `srbchannel` 环形控制通道 | 跨沙箱协作由两处通用契约支撑：① `decorfs` 的 `hostPeerCredsEndpoint` 对同宿主 UID 的外部 UDS 合成 `SO_PASSCRED` 凭据（满足 PulseAudio SHM/srbchannel 同 UID 校验）；② gVisor `eventfd` 在读/写外部导入的阻塞宿主 `eventfd`（`!sentryOwnedHostfd`）前先执行非阻塞就绪探测，既不阻塞 `efd.mu` 也不篡改共享给 `pa_fdsem` 的宿主 `O_NONBLOCK`。高并发低延迟流下将 Sentry CPU 降低 2.3×、总 CPU 降低 2.2×（见[性能与开销](../../results/audio.md)）；客户端断连时自动解除全部 client memfd 映射 |
| 固定 Sink 格式 | 节点名 `asl_output`、驱动名 `asl-oboe`、描述 `ASL Audio`；固定 `float32le`、48 kHz、立体声；`pa_sink_set_fixed_latency(20_000)`（20 ms），单次最大渲染 `MAX_REQUEST_FRAMES = 1024` | 匹配 Android AAudio `PCM_FLOAT` Fast Track，避免 AudioFlinger 侧重采样与格式转换；由 PulseAudio 内部 `speexdsp` 统一处理非 48 kHz / S16 客体流 |
| 无锁 SPSC `Ring` 与自适应水线 | 环容量 `(burst × 4).next_power_of_two().clamp(4096, 32768)` 帧（例如 `burst = 192` 时为 4096 帧 = 85.3 ms）；水线初始 `3 × burst`（12 ms），发生欠载（underrun）上调 `+burst`，连续稳定 5 s 后逐级回落至下限 `2 × burst`（8 ms） | Oboe 实时回调只访问预分配环缓冲与原子指针，绝不分配内存、不持互斥锁；自适应水线在低延迟与抗调度抖动之间自动收敛 |
| 资源与安全上限 | `MAX_STREAMS_PER_DIRECTION = 32`、`MAX_SAMPLES = 32`、`MAX_CACHED_BYTES = 16 MiB`（`runtime/audio/native/src/pulse/limits.rs`） | 防止容器内异常客户端耗尽常驻音频进程内存或音轨配额 |
| 音频焦点状态机 | `AudioServer` 通过 `#[uniffi::export(async_runtime = "tokio")]` 导出 `open`、`nextActivity`（`tokio::sync::watch`）、`setFocus(FocusMode)` 与 `shutdown`；`AudioSession` 单协程 Actor 汇聚 `nextActivity()` 与 `QueuedWork.handler` 投递的 `AudioManager` 焦点事件，映射为 `Play` / `Duck`（衰减音量）/ `Suspend`（暂停输出） | 全部焦点交互在主线程外串行状态机完成，多容器共享唯一 Android 音频焦点 |

## 容器接入与客体客户端配置

APK 构建将 `runtime/audio/native/assets/guest/` 经 `//runtime/audio/native:guest_payload` 打包进 `assets/mnt.erofs` 的 `opt/audio/`，随 EROFS 镜像只读挂载暴露在容器 `/mnt/asl/opt/audio/`：

- **Docker Engine 容器**：声明 `--label dev.rosetta.audio=true`（或在 Arcane 本地容器面板开启音频开关），引擎自动将 `<filesDir>/audio/pulse/` 只读 bind 挂载到 `/mnt/asl/run/pulse`、挂载可写 `tmpfs` `/mnt/asl/run/xdg`，并为初始进程与 `docker exec` 注入 `PULSE_SERVER=unix:/mnt/asl/run/pulse/native` 与 `XDG_RUNTIME_DIR=/mnt/asl/run/xdg`。
- **手动 OCI / runsc 容器**：为允许宿主 UDS 的容器增加 `/mnt/asl/run/pulse` 只读 bind（源目录由 `AudioRole.socketDirectory(context)` 提供）并设置 `PULSE_SERVER=unix:/mnt/asl/run/pulse/native`。

| 客体音频框架 | 配置方式 | 验证命令 |
|---|---|---|
| 原生 `libpulse`（`paplay`/`pacat`/`mpv`/`SDL2` 等） | 直接读取 `PULSE_SERVER`，无需额外配置 | `pactl info` / `paplay example.wav` |
| ALSA | 安装发行版 PulseAudio 插件（Debian/Ubuntu 为 `libasound2-plugins`），在 `~/.asoundrc` 加入一行 `</mnt/asl/opt/audio/alsa/pulse.conf>`（仅作用于 `default`，显式 `hw:` 仍查内核声卡） | `aplay -D default example.wav` |
| Guest PipeWire | 安装 PipeWire、会话管理器与 `libpipewire-module-pulse-tunnel`，在 `${XDG_CONFIG_HOME:-$HOME/.config}/pipewire/pipewire.conf.d/` 建软链 `90-asl-audio.conf -> /mnt/asl/opt/audio/pipewire/pulse-tunnel.conf` 后重启 PipeWire（默认请求 30 ms 延迟） | `pw-play --target asl_output example.wav` |

参考文档：[ALSA PulseAudio 插件配置](https://wiki.freedesktop.org/Software/PulseAudio/Documentation/User/PerfectSetup/) · [PipeWire Pulse Tunnel](https://pipewire.pages.freedesktop.org/pipewire/page_module_pulse_tunnel.html) · 宿主机真机 Oboe 验证入口：`bazel run --config=local //tools/device -- audio-oboe -serial <序列号>`。
