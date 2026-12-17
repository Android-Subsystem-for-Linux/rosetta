# 音频子系统性能与开销

[文档目录](../README.md) · [音频子系统架构](../subsystems/media/audio.md) · [图形与桌面渲染实测](graphics-and-desktop.md) · [性能测量方法](../testing/performance.md) · [术语表](../guide/glossary.md)

**在真机 22101317C（Snapdragon 695，Android 14 / API 34，源码 `867d03a8`，`rosetta_debug.apk`，ARM64 多核 `top-app`）上，常驻 `AudioTrade` 空闲时占 35.3 MiB PSS、0.00% CPU 与 0 条 AudioFlinger 活跃音轨；播放时自动启用 `memfd` SHM + `srbchannel` 与 AAudio Fast Track（`AUDIO_OUTPUT_FLAG_FAST`，4.0 ms 周期，零欠载）。在 4 路并发低延迟（`--latency-msec=40`，1.54 MB/s）混音下，`memfd` SHM + `srbchannel` 将 Sentry CPU 从 103.9% 压低至 44.9%（-56.8%，2.31× 降低）、4 路 `pacat` 合计从 62.3% 降至 24.0%（-61.5%）、`AudioTrade` 从 21.4% 降至 15.2%（-29.0%），整体 CPU（不含 `audioserver`）降低 2.23×，而 `AudioTrade` PSS 仅增加 +1.2 MiB 且客户端断连后全部 memfd 自动归零回收。**

---

## 1. 空闲态常驻成本与断连回收

条件：Redmi 22101317C（Snapdragon 695，Android 14 / API 34），源码 `867d03a8`，`rosetta_debug.apk`（Rust `-Copt-level=2`、PulseAudio 17.0 `fastbuild`、Go `fastbuild`），ARM64 8 核，开启 `memfd` SHM + `srbchannel`。通过 `dumpsys meminfo`、`/proc/<pid>/stat`、`/proc/<pid>/fd`、`/proc/<pid>/maps`、`dumpsys media.audio_flinger` 与容器内 `pactl` 采样。

| 状态 | `AudioTrade` CPU% | 总 PSS / Native | 线程 / FD | 进程内 PA `memfd` 映射 | AudioFlinger 音轨 |
| --- | ---: | ---: | ---: | --- | --- |
| 启动后空闲（无播放流） | **0.00%**（0 tick / 6 s） | **35.3** / 4.9 MiB | 27 / 104 | 1 个（`core->mempool`） | **0 条**（Oboe 流关闭） |
| 4 路并发播放结束后回落空闲（≤ 500 ms 尾帧排空后） | **0.00%**（0 tick / 6 s） | **33.6** / 4.0 MiB | 28 / 104 | 1 个（全部客体 memfd 已解除映射并释放） | **0 条**（自动关闭并放弃焦点） |

空闲态下 `pa_rtpoll` 定时器完全停用、Oboe 硬件输出流彻底关闭、`AudioSession` 放弃 Android 音频焦点，不阻止设备深度休眠。

---

## 2. 活跃播放延迟与硬件通路

条件：同第 1 节，App 前台（`top-app`），容器开启 `--label dev.asl.audio=true`，使用预生成 48 kHz 立体声 PCM 文件由 `pacat` 持续播放，同时抓取 `PULSE_LOG=4`、`dumpsys media.audio_flinger` 与 `pactl list sink-inputs`。

| 指标 | 实测结果 | 说明 |
| --- | --- | --- |
| 跨沙箱传输协议 | **`Negotiated SHM: yes`（`shared memfd`）+ `srbchannel`** | 双向 `memfd` 均以 `rw-s` 零拷贝映射（`core->mempool` + `rw_mempool` + 客体 64 MiB `/memfd:pulseaudio`），控制环由成对 `eventfd` 驱动 |
| Android 输出通路 | **AAudio Fast Track（`AUDIO_OUTPUT_FLAG_FAST`）** | `PCM_FLOAT` 48 kHz 立体声，设备硬件 burst = **192 帧（4.0 ms）**，AudioFlinger 缓冲 384 帧（2×burst） |
| SPSC 环与自适应水线 | 环容量 **4096 帧（85.3 ms）**，水线 **2×–3×burst（8–12 ms）** | 全程所有单流与 4 流并发测试 **0 次欠载（underrun = 0）** |
| AudioFlinger 硬件延迟 | **21–29 ms** | `dumpsys media.audio_flinger` 报告的设备侧输出延迟 |
| PulseAudio Sink 延迟（`asl_output`） | **36.8–42.9 ms** | 含 `asl-oboe` 固定 20 ms sink 延迟、SPSC 水线与硬件输出 |
| 客体端到端延迟（`pacat --latency-msec=40`） | **71–76 ms** | 客体流缓冲 29.3–33.3 ms + Sink 延迟 41.4–42.9 ms |

---

## 3. 活跃播放 CPU、内存与 `memfd + srbchannel` 受控 A/B

条件：同第 1 节，同一会话内对同一 `rosetta_debug.apk` 与同一容器做受控 A/B（`memfd + srbchannel` 默认路径 vs `PULSE_PROP='enable-shm=no'` 纯 `AF_UNIX` 套接字基线），经 `cpufreq` 核实两轮大小核频率完全一致（`1804.8 MHz` / `2016.0 MHz`），持续采样 6 秒。CPU% 以 `100% = 1 物理核` 计。

| 负载场景（48 kHz 立体声） | 传输路径 | `AudioTrade` CPU%（关键线程） | `Sentry` CPU% | 客体 `pacat` CPU% | 合计（不含 `audioserver`） | `AudioTrade` PSS / Native | FD / 欠载 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 流 `f32le`，默认缓冲（2000 ms，384 KB/s） | **`memfd + srbchannel`** | **18.9%** | **53.5%** | **13.0%** | **85.4%** | **34.5** / 4.2 MiB | 108 / **0** |
| 1 流 `f32le`，默认缓冲（2000 ms，384 KB/s） | 纯 socket（`noshm`） | 18.2% | 59.7% | 13.6% | 91.5% | 35.4 / — MiB | 106 / **0** |
| 1 流 `s16le`，默认缓冲（192 KB/s，触发 PA 转换） | **`memfd + srbchannel`** | **18.5%** | **53.2%** | **13.1%** | **84.8%** | **35.9** / 4.7 MiB | 108 / **0** |
| 1 流 `f32le`，低延迟（`--latency-msec=40`） | **`memfd + srbchannel`** | **21.5%** | **64.5%** | **19.7%** | **105.7%** | **34.5** / 4.2 MiB | 108 / **0** |
| 1 流 `f32le`，低延迟（`--latency-msec=40`） | 纯 socket（`noshm`） | 20.2% | 69.9% | 20.3% | 110.4% | — | 106 / **0** |
| **4 流并发 `f32le`（`--latency-msec=40`，1.54 MB/s）** | **`memfd + srbchannel`** | **15.2%**（`AudioTrack` 6.6% / `pa` 5.5% / `sink` 3.0%） | **44.9%** | **24.0%**（4 进程合计） | **84.1%** | **34.4** / 4.4 MiB | 117 / **0** |
| 4 流并发 `f32le`（`--latency-msec=40`，1.54 MB/s） | 纯 socket（`noshm`） | 21.4%（`AudioTrack` 8.6% / `pa` 8.8% / `sink` 4.3%） | 103.9% | 62.3%（4 进程合计） | 187.6% | 33.2 / — MiB | 109 / **0** |

`audioserver` 在全部 1 流与 4 流场景下稳定在 **~19.7%**，始终复用同一条 AAudio Fast Track。

---

## 4. 开销归因与行为特征

1. **多流高吞吐下 `memfd + srbchannel` 收益巨大（2.23× 总 CPU 降幅）**：4 路并发低延迟（1.54 MB/s）时，传统 `AF_UNIX` 套接字把全部 PCM 字节逐次穿越 Sentry `decorfs` 与内核缓冲区拷贝，导致 Sentry 飙升至 **103.9%**、4 路 `pacat` 占 **62.3%**、`AudioTrade` 占 **21.4%**。启用 `memfd` SHM + `srbchannel` 后，PCM 载荷直接落在共享内存池中零拷贝传递，Sentry 骤降 **-56.8%**（**44.9%**）、`pacat` 骤降 **-61.5%**（**24.0%**）、`AudioTrade` 降低 **-29.0%**（**15.2%**），而 4 路并发仅额外增加 **+1.2 MiB PSS** 与每客户端 +2 个 `srbchannel` `eventfd`（109 → 117 FD）。
2. **单流轻载下 Sentry 成本由 systrap 快路径自旋主导**：同会话 6 秒 `/proc/<pid>/io` 采样证实，单流 `40 ms` 开启 `memfd + srbchannel` 后写系统调用 `syscw` 已减少 **45%**（`4,484 → 2,466`），但 Sentry CPU 仅从 **69.9% 降至 64.5%**（-7.7%），因为单流低频唤醒场景下多核 systrap stub 空闲自旋（`StubIdleWait`）占主导；进入多流持续并发后真实传输成本超越自旋底噪，零拷贝优势全面显现。
3. **格式转换与多流混音近乎免费**：`s16le` 与 `f32le` 占用几乎一致（84.8% vs 85.4%），从 1 路扩展到 4 路并发时 `AudioTrade` 保持在 **15.2%–21.5%**、全程零欠载。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
| --- | --- |
| Release APK 实测 | 上述数据基于 `rosetta_debug.apk`（PulseAudio 17.0 与 Sentry Go 为 `fastbuild`）；全量 `opt` Release 构建下 `asl-pa` 与 Sentry CPU 预期更低，尚未同机复测 |
| 蓝牙 / USB DAC 与声学端到端延迟 | 实测仅覆盖本机扬声器通路与软件/AudioFlinger 报告延迟；蓝牙 A2DP/LE Audio 抖动与麦克风闭环声学延迟未测 |
| Guest PipeWire / ALSA 插件路径 | 实测使用原生 `libpulse`（`pacat`）；经 Guest PipeWire `pulse-tunnel` 或 ALSA `libasound2-plugins` 额外增加的一跳客体开销未单独量化 |
