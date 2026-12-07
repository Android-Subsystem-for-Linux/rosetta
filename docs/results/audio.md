# 音频子系统性能与开销

[文档目录](../README.md) · [音频子系统架构](../subsystems/media/audio.md) · [图形与桌面渲染实测](graphics-and-desktop.md) · [性能测量方法](../testing/performance.md) · [术语表](../guide/glossary.md)

**在真机 22101317C（Snapdragon 695，Android 14 / API 34，`rosetta_debug.apk`，ARM64 多核 `top-app`）上，常驻 `AudioRole` 空闲时占 34.8 MiB PSS、0.0% CPU 与 0 条 AudioFlinger 活跃音轨；播放时自动打开 AAudio Fast Track（`AUDIO_OUTPUT_FLAG_FAST`，4.0 ms 周期，零欠载），1 路至 4 路并发混音期间 `AudioRole` 自身 CPU 几乎扁平扩展（12.9% → 20.7% 单核）且仅增加 2.2 MiB PSS。活跃播放时的主要 CPU 成本落在 Sentry 的 `AF_UNIX` 套接字传输（`srbchannel=false`），高频率低延迟流下 Sentry 占 66.7%–85.1% 单核。**

---

## 1. 空闲态常驻成本与自动休眠

条件：Redmi 22101317C（Snapdragon 695，Android 14 / API 34），源码 `f329810a`，`rosetta_debug.apk`（Rust `-Copt-level=2`、PulseAudio 17.0 `fastbuild`、Go `fastbuild`），ARM64 8 核。通过 `dumpsys meminfo`、`/proc/<pid>/stat`、`/proc/<pid>/fd`、`dumpsys media.audio_flinger` 与容器内 `pactl` 采样。

| 状态 | `AudioRole` CPU% | 总 PSS | Native Heap | Java Heap | Code | 线程 / FD | AudioFlinger 音轨 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| 启动后空闲（无播放流） | **0.00%**（0 tick / 10 s） | **34.8 MiB** | 2.9 MiB | 9.5 MiB | 2.7 MiB | 25 / 101 | **0 条**（Oboe 流关闭） |
| 播放结束后回落空闲（≤ 500 ms 尾帧排空后） | **0.00%**（0 tick / 5 s） | **34.8 MiB** | 3.0 MiB | 9.5 MiB | 2.7 MiB | 25 / 101 | **0 条**（自动关闭并放弃焦点） |

空闲态下 `pa_rtpoll` 定时器完全停用、Oboe 硬件输出流彻底关闭、`AudioSession` 放弃 Android 音频焦点，不阻止设备深度休眠。

---

## 2. 活跃播放延迟与硬件通路

条件：同第 1 节，`DisplayActivity` / App 前台（`top-app`），容器开启 `--label dev.rosetta.audio=true`，使用预先生成的 48 kHz 立体声 PCM 文件（`float32le` 与 `s16le`）由 `pacat` 持续播放并同时抓取 `dumpsys media.audio_flinger` 与 `pactl list sink-inputs`。

| 指标 | 实测结果 | 说明 |
| --- | --- | --- |
| Android 输出通路 | **AAudio Fast Track（`F1`/`F2`，`AUDIO_OUTPUT_FLAG_FAST`）** | `PCM_FLOAT` 48 kHz 立体声，设备硬件 burst = **192 帧（4.0 ms）**，AudioFlinger 缓冲 384 帧（2×burst） |
| SPSC 环与自适应水线 | 环容量 **4096 帧（85.3 ms）**，水线 **2×–3×burst（8–12 ms）** | 全程所有单流与 4 流并发测试 **0 次欠载（underrun = 0）** |
| AudioFlinger 硬件延迟 | **21–29 ms** | `dumpsys media.audio_flinger` 报告的设备侧输出延迟 |
| PulseAudio Sink 延迟（`asl_output`） | **36.8–42.9 ms** | 含 `asl-oboe` 固定 20 ms sink 延迟、SPSC 水线与硬件输出 |
| 客体端到端延迟（`pacat --latency-msec=40`） | **71–76 ms** | 客体流缓冲 29.3–33.3 ms + Sink 延迟 41.4–42.9 ms |

---

## 3. 活跃播放 CPU、内存与多流混音扩展性

条件：同第 1 节，使用预生成本地 PCM 文件经 `pacat` 直接播放（消除音频生成器 CPU 干扰），持续采样 6–8 秒。CPU% 以 `100% = 1 物理核` 计。

| 负载场景（48 kHz 立体声） | `AudioRole` 总 CPU%（关键线程拆解） | `Sentry` CPU% | 客体 `pacat` CPU% | `audioserver` CPU% | `AudioRole` PSS / Native | FD / 欠载 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 流 `f32le`，默认缓冲（2000 ms，384 KB/s） | **12.9%**（`AudioTrack` ~8.0% / `rosetta-sink` 2.4% / `rosetta-pa` 1.9%） | **36.9%** | ~10% | 14.0% | **33.7** / 3.2 MiB | 105 / **0** |
| 1 流 `s16le`，默认缓冲（192 KB/s，触发 PA 浮点转换） | **12.5%** | **39.9%** | ~10% | — | **34.8** / 3.9 MiB | 105 / **0** |
| 1 流 `f32le`，低延迟（`--latency-msec=40`） | **19.8%**（`AudioTrack` ~9.0% / `rosetta-pa` 5.1% / `rosetta-sink` 4.3%） | **66.7%** | ~14% | 18.2% | — | — / **0** |
| **4 流并发 `f32le` 混音（`--latency-msec=40`，1.54 MB/s）** | **20.7%**（`AudioTrack` 8.3% / `rosetta-pa` 6.3% / `rosetta-sink` 4.1%） | **85.1%** | ~52%（4 进程合计） | **14.9%** | **37.0** / 6.7 MiB | 108 / **0** |

---

## 4. 开销归因与瓶颈

1. **宿主 `AudioRole` 与 Android 音频栈扩展极佳**：从 1 流低延迟扩展到 4 流并发混音，宿主侧始终复用**同一条** AAudio Fast Track，`audioserver` 稳定在 14.9%–18.2%，`AudioRole` 仅从 **19.8% 微增至 20.7%**（`rosetta-sink` 固定 4.1%–4.3%，`rosetta-pa` 混音增量仅 +1.2%），PSS 仅增加 **2.2 MiB**（34.8 → 37.0 MiB），且 `s16le` 格式转换几乎无可见额外开销（12.5% vs 12.9%）。
2. **主导开销在 Sentry 的 UDS 系统调用频次**：为避免跨沙箱 POSIX SHM 复杂度，嵌入式 `pa_core` 当前配置 `srbchannel = false`（禁用共享内存环形传输），全部控制帧与 PCM 均经 `AF_UNIX` 流式 socket 穿越 `decorfs` → Sentry。
   - 默认大缓冲（2000 ms）写入包大、syscall 频率低，Sentry 为 **36.9%**；
   - 切至 `--latency-msec=40` 后，传输字节率不变（仍为 384 KB/s），但更小更密的 UDS 写块使 Sentry CPU 几乎翻倍至 **66.7%**，4 流并发时达到 **85.1%** 单核。
   - **优化方向明确**：在不牺牲沙箱稳定性的前提下，增大默认非交互播放的缓冲周期（应用侧）或未来评估经 `decorfs` 宿主 memfd 支持 PulseAudio SHM / `srbchannel`，可直接削减上述 Sentry UDS syscall 成本。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
| --- | --- |
| Release APK 实测 | 上述数据基于 `rosetta_debug.apk`（PulseAudio 17.0 与 Sentry Go 为 `fastbuild`）；全量 `opt` Release 构建下 `rosetta-pa` 与 Sentry CPU 预期更低，尚未同机复测 |
| 蓝牙 / USB DAC 与声学端到端延迟 | 实测仅覆盖本机扬声器通路与软件/AudioFlinger 报告延迟；蓝牙 A2DP/LE Audio 抖动与麦克风闭环声学延迟未测 |
| Guest PipeWire / ALSA 插件路径 | 实测使用原生 `libpulse`（`pacat`）；经 Guest PipeWire `pulse-tunnel` 或 ALSA `libasound2-plugins` 额外增加的一跳客体开销未单独量化 |
