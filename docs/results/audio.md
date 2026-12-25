# 音频子系统性能与开销

[文档目录](../README.md) · [音频子系统架构](../subsystems/media/audio.md) · [图形与桌面渲染实测](graphics-and-desktop.md) · [性能测量方法](../testing/performance.md) · [术语表](../guide/glossary.md)

**真机实测表明：按需拉起后的 `AudioService` 在空闲态仅占 13.6 MiB PSS 与 0 条活跃音轨；播放自动启用 `shared memfd` SHM 与 AAudio MMAP Exclusive 直通，多流并发下较纯 socket 降低总 CPU 2.23×。**

核心指标：

- **硬件直通与低延迟**（`YAL-AL10`，API 29，`f647e1b7`，`rosetta-release.apk`，ARM64 8 核前台）：AAudio MMAP Exclusive（HAL 5.0 ms burst，校准 17.8 ms，`min_water = 10.0 ms`，零欠载）；`pacat --latency-msec=10/20/40` 与 4 路并发下 Sink 延迟 **25.9–27.9 ms**（端到端 ~41.8–52.9 ms）。
- **无锁 Rewind**：64 ms 长缓冲播放中突插 `10 ms` 短流，Sink 延迟即时由 `71.7 ms (configured 64 ms)` 压降至 `27.9 ms (configured 10 ms)`。
- **零拷贝收益与空闲回收**（`22101317C`，API 34，`867d03a8`，`rosetta-debug.apk` 受控 A/B）：4 路并发低延迟（1.54 MB/s）下 `memfd` SHM + `srbchannel` 将 Sentry CPU 降低 **2.31×**、总 CPU（不含 `audioserver`）降低 **2.23×**；停止播放后空闲 CPU 归零、客体 memfd 全部释放。

---

## 1. 活跃播放通路、动态延迟与无锁 Rewind

条件：Honor `YAL-AL10`（Kirin 980，Android 10 / API 29，`aaudio.mmap_policy=2`，`aaudio.mmap_exclusive_policy=2`），源码 `f647e1b7`，`rosetta-release.apk`（全量 `opt`），ARM64 8 核前台。独立 Oboe 探测由 `//tests/device -- audio-oboe` 运行（测量提交期路径为 `//tools/device`，现已迁至 `//tests/device`）；容器端到端在开启 `--label dev.asl.audio=true` 的 Alpine 3.21 容器内以 `pacat`（48 kHz 立体声 `float32le`）配合 `PULSE_LOG=4`、`pactl list sinks/sink-inputs`、`dumpsys media.audio_flinger` 与 `dumpsys meminfo` 采样。

### 硬件直通与空闲回收

| 指标 | 实测结果 | 说明 |
| --- | --- | --- |
| 跨沙箱传输协议 | **`Negotiated SHM: yes`（`shared memfd`）** | 64 MiB 客体 `/memfd:pulseaudio`（1024 × 64 KiB）零拷贝共享映射 |
| Android 输出通路 | **AAudio MMAP Exclusive（`flags 0x4001`）** | 单次 `openStream` 创建独立 `AudioMmapOut` 线程（`AUDIO_OUTPUT_FLAG_DIRECT \| MMAP_NOIRQ`，`Flags 0x100` Exclusive，绕过 AudioFlinger Mixer）；`audio-oboe` 报告 `exclusive=true, mmap=true, device_id=3, device_rate=48000` |
| 硬件 Burst 与校准延迟 | **HAL 240 帧（5.0 ms） / 校准 17.8 ms** | `min_water = 2×burst = 480` 帧（10.0 ms），AAudio 初始 2×burst 双缓冲；`audio-oboe` 18/18 项通过（0.60 s），全程与尾帧排空零欠载 |
| 空闲态与回落 | **13.6 MiB PSS（Native 2.9 MiB） / 0 活跃音轨** | 停止播放 ≤ 500 ms 尾帧排空后 `asl_output` 回到 `IDLE`（`Latency: 0 usec`），`AudioMmapOut` 线程销毁退出，活跃音轨归零 |

### 各延迟档位、多流并发与 64 ms 长缓冲 Rewind

| 场景（48 kHz 立体声 `float32le`） | Sink `configured` | Sink 实测延迟 | Client Buffer 延迟 | 备注 |
| --- | ---: | ---: | ---: | --- |
| `pacat --latency-msec=10` | 10.0 ms | **26.8–27.7 ms** | 15.0 ms | 端到端 ~41.8 ms |
| `pacat --latency-msec=20` | 10.0 ms | **27.7–27.9 ms** | 20.0 ms | 端到端 ~47.7 ms |
| `pacat --latency-msec=40` | 10.0 ms | **26.2–27.9 ms** | 25.0 ms | 端到端 ~52.9 ms |
| `pacat` 默认（2000 ms 长缓冲） | 64.0 ms | **71.5–76.5 ms** | ~1981 ms | 滞回批量补帧模式 |
| 64 ms 长流中触发音量（50%↔100%）/ 静音切换 | 64.0 ms | **71.7 → 76.8 ms** | ~1985 ms | 触发 `pa_sink_process_rewind`，零断言崩溃、播放连续 |
| 64 ms 长流中突插 `--latency-msec=10` 短流 | **64.0 → 10.0 ms** | **71.7 → 27.9 ms** | 短流 **8.3 ms** / 长流 ~1985 ms | `update_requested_latency` 先请求 rewind 再缩减 `max_rewind`，短流端到端 ~36.1 ms；短流退出后平滑恢复 `configured 64.0 ms` |
| 4 路并发 `--latency-msec=40`（1.54 MB/s） | 10.0 ms | **25.9–27.6 ms** | 25.0–30.0 ms | 4 路原生混音复用单条 `AudioMmapOut`，零崩溃 |

---

## 2. 空闲 CPU 与 `memfd + srbchannel` 受控 A/B

条件：Redmi `22101317C`（Snapdragon 695，Android 14 / API 34），源码 `867d03a8`，`rosetta-debug.apk`（Rust `-Copt-level=2`、PulseAudio 17.0 `fastbuild`、Go `fastbuild`），ARM64 8 核，开启 `memfd` SHM + `srbchannel`（与 `PULSE_PROP='enable-shm=no'` 纯 `AF_UNIX` 套接字基线同会话 A/B，核实大小核频率一致：`1804.8 MHz` / `2016.0 MHz`，持续采样 6 s；CPU% 以 `100% = 1 物理核` 计）。

### 空闲态 CPU 与 memfd 断连回收

| 状态 | `AudioService` CPU% | 总 PSS / Native | 线程 / FD | 进程内 PA `memfd` 映射 | AudioFlinger 音轨 |
| --- | ---: | ---: | ---: | --- | --- |
| 启动后空闲（无播放流） | **0.00%**（0 tick / 6 s） | **35.3** / 4.9 MiB | 27 / 104 | 1 个（`core->mempool`） | **0 条**（Oboe 流关闭） |
| 4 路并发播放结束后回落空闲（≤ 500 ms 尾帧排空后） | **0.00%**（0 tick / 6 s） | **33.6** / 4.0 MiB | 28 / 104 | 1 个（全部客体 memfd 已解除映射并释放） | **0 条**（自动关闭并放弃焦点） |

空闲态下 `pa_rtpoll` 定时器完全停用、Oboe 硬件输出流彻底关闭、`AudioSession` 放弃 Android 音频焦点，不阻止设备深度休眠。

### 活跃播放 CPU、内存与 `memfd + srbchannel` 对比

| 负载场景（48 kHz 立体声） | 传输路径 | `AudioService` CPU%（关键线程） | `Sentry` CPU% | 客体 `pacat` CPU% | 合计（不含 `audioserver`） | `AudioService` PSS / Native | FD / 欠载 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 流 `f32le`，默认缓冲（2000 ms，384 KB/s） | **`memfd + srbchannel`** | **18.9%** | **53.5%** | **13.0%** | **85.4%** | **34.5** / 4.2 MiB | 108 / **0** |
| 1 流 `f32le`，默认缓冲（2000 ms，384 KB/s） | 纯 socket（`noshm`） | 18.2% | 59.7% | 13.6% | 91.5% | 35.4 / — MiB | 106 / **0** |
| 1 流 `s16le`，默认缓冲（192 KB/s，触发 PA 转换） | **`memfd + srbchannel`** | **18.5%** | **53.2%** | **13.1%** | **84.8%** | **35.9** / 4.7 MiB | 108 / **0** |
| 1 流 `f32le`，低延迟（`--latency-msec=40`） | **`memfd + srbchannel`** | **21.5%** | **64.5%** | **19.7%** | **105.7%** | **34.5** / 4.2 MiB | 108 / **0** |
| 1 流 `f32le`，低延迟（`--latency-msec=40`） | 纯 socket（`noshm`） | 20.2% | 69.9% | 20.3% | 110.4% | — | 106 / **0** |
| **4 流并发 `f32le`（`--latency-msec=40`，1.54 MB/s）** | **`memfd + srbchannel`** | **15.2%**（`AudioTrack` 6.6% / `pa` 5.5% / `sink` 3.0%） | **44.9%** | **24.0%**（4 进程合计） | **84.1%** | **34.4** / 4.4 MiB | 117 / **0** |
| 4 流并发 `f32le`（`--latency-msec=40`，1.54 MB/s） | 纯 socket（`noshm`） | 21.4%（`AudioTrack` 8.6% / `pa` 8.8% / `sink` 4.3%） | 103.9% | 62.3%（4 进程合计） | 187.6% | 33.2 / — MiB | 109 / **0** |

---

## 3. 开销归因与行为特征

- **AAudio MMAP Exclusive + 无锁 Rewind → 低延迟与实时响应兼得**：绕过 AudioFlinger Mixer 直通硬件 MMAP DMA 并取消固定 20 ms sink 下限后，低延迟流由 `burst` 锁定相位（`YAL-AL10` 5 ms burst 下最小水线 10 ms；48 kHz / 192 帧设备下 8 ms）。长缓冲流保留 64 ms 批量渲染减少唤醒，并通过单 `AtomicU64(written, read_end)` + `read_done` 无锁 SPSC Ring 在短流插播、音量/静音、Seek 与 Duck 时即时丢弃未提交队列。
- **`memfd + srbchannel` → 多流高吞吐下总 CPU 降 2.23×**：4 路并发低延迟（1.54 MB/s）时，纯 `AF_UNIX` 套接字将全部 PCM 字节逐次拷贝过 Sentry `decorfs` 与内核缓冲（Sentry **103.9%**、4 路 `pacat` **62.3%**、`AudioService` **21.4%**）。启用 `memfd + srbchannel` 后 PCM 载荷零拷贝直落共享内存池：Sentry 降 **-56.8%**（**44.9%**）、`pacat` 降 **-61.5%**（**24.0%**）、`AudioService` 降 **-29.0%**（**15.2%**），仅增 **+1.2 MiB PSS** 与每客户端 +2 个 `eventfd`（109 → 117 FD）。
- **旧 `systrap` 空闲自旋 → 单流轻载收益被掩盖（`867d03a8` 基线）**：6 秒 `/proc/<pid>/io` 采样显示单流 `40 ms` 开启 `memfd + srbchannel` 后写系统调用 `syscw` 已降 **45%**（`4,484 → 2,466`），但 Sentry CPU 仅从 **69.9% 降至 64.5%**（-7.7%），主因该基线仍处于旧 `systrap` 轮询阶段（现行 [`platform/asl`](../subsystems/kernel/asl-platform.md) 已改为 `40–160 µs` 自适应轮询）；多流并发后真实传输开销超越自旋底噪，零拷贝收益完整显现。
- **格式转换与多流混音 → 开销极低**：`s16le` 与 `f32le` 总占用几乎一致（84.8% vs 85.4%），从 1 路增至 4 路并发时 `AudioService` 维持在 **15.2%–21.5%**、全程零欠载。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
| --- | --- |
| Release APK 逐线程 CPU% 与同机 Shared/Exclusive 延迟 A/B | `YAL-AL10` Release APK 已完成 MMAP Exclusive 延迟、Rewind 与空闲 PSS 实测；同机 Shared vs Exclusive 延迟与 `AudioService`/`Sentry`/`audioserver` 逐线程 CPU% 对比尚未补采 |
| 蓝牙 / USB DAC、声学延迟与麦克风采集（`asl_input`） | 实测仅覆盖本机扬声器输出通路与软件/AudioFlinger 报告延迟；蓝牙 A2DP/LE Audio 抖动、仅支持 `I16` MMAP 硬件探测分支以及 `asl_input` 麦克风采集端到端延迟与录音 FGS 租约闭环尚未真机补采 |
| Guest PipeWire / ALSA 插件路径 | 实测使用原生 `libpulse`（`pacat`）；经 Guest PipeWire `pulse-tunnel` 或 ALSA `libasound2-plugins` 额外增加的一跳客体开销未单独量化 |
