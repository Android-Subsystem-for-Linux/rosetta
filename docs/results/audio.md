# 音频子系统性能与开销

[文档目录](../README.md) · [音频子系统架构](../subsystems/media/audio.md) · [图形与桌面实测](graphics-and-desktop.md) · [测量方法](../testing/performance.md) · [术语表](../guide/glossary.md)

**按需单例 `AudioService` 在空闲态占 13.6 MiB PSS、0 条活跃音轨与 0.00% CPU；活跃播放自动协商 `shared memfd` 零拷贝与 AAudio MMAP Exclusive 直通，实测 Sink 延迟 25.9–27.9 ms，4 路并发低延迟播放下较纯 socket 降低总 CPU 2.23×。**

---

## 现行条件与对比

### 1. 硬件直通、动态延迟与无锁 Rewind（Release APK）

条件：Honor `YAL-AL10`（Kirin 980，Android 10 / API 29，`aaudio.mmap_policy=2` / `mmap_exclusive_policy=2`），源码 `f647e1b7`，`rosetta-release.apk`（全量 `opt`），ARM64 8 核前台；`//tests/device -- audio-oboe` 与 `--label dev.asl.audio=true` Alpine 3.21 容器内 `pacat`（48 kHz 立体声 `float32le`）实测。

| 指标 | 实测结果 | 说明 |
|---|---|---|
| 跨沙箱传输协议 | **`Negotiated SHM: yes`（`shared memfd`）** | 64 MiB 客体 `/memfd:pulseaudio`（1024 × 64 KiB）零拷贝共享映射 |
| Android 输出通路 | **AAudio MMAP Exclusive（`flags 0x4001`）** | 独立 `AudioMmapOut` 线程绕过 AudioFlinger Mixer；`audio-oboe` 18/18 通过，全程零欠载 |
| 硬件 Burst 与校准延迟 | **HAL 5.0 ms（240 帧）/ 校准 17.8 ms** | `min_water = 2×burst = 10.0 ms`，AAudio 初始双缓冲 |
| 空闲回落 | **13.6 MiB PSS（Native 2.9 MiB）/ 0 音轨** | 停播 ≤ 500 ms 排空后回 `IDLE`、`AudioMmapOut` 销毁退出 |

| 播放场景（48 kHz 立体声 `float32le`） | Sink `configured` | Sink 实测延迟 | Client Buffer 延迟 | 备注 |
|---|---:|---:|---:|---|
| `pacat --latency-msec=10 / 20 / 40` | 10.0 ms | **26.8–27.7 / 27.7–27.9 / 26.2–27.9 ms** | 15.0 / 20.0 / 25.0 ms | 端到端 ~41.8 / 47.7 / 52.9 ms |
| `pacat` 默认（2000 ms 长缓冲） | 64.0 ms | **71.5–76.5 ms** | ~1981 ms | 滞回批量补帧模式 |
| 64 ms 长流中切换音量 / 静音 | 64.0 ms | **71.7 → 76.8 ms** | ~1985 ms | 触发 `pa_sink_process_rewind`，播放连续 |
| 64 ms 长流中突插 `--latency-msec=10` 短流 | **64.0 → 10.0 ms** | **71.7 → 27.9 ms** | 短流 **8.3 ms** | 短流端到端 ~36.1 ms；退出后恢复 64.0 ms |
| 4 路并发 `--latency-msec=40`（1.54 MB/s） | 10.0 ms | **25.9–27.6 ms** | 25.0–30.0 ms | 复用单条 `AudioMmapOut`，零崩溃 |

### 2. 空闲 CPU 与 `memfd + srbchannel` 受控 A/B（Debug APK）

条件：Redmi `22101317C`（Snapdragon 4 Gen 1，API 34），源码 `867d03a8`，`rosetta-debug.apk`（Rust `-Copt-level=2`、PulseAudio/Go `fastbuild`），ARM64 8 核，锁核频率一致（1804.8 / 2016.0 MHz），持续采样 6 s（CPU% 以 `100% = 1 核` 计），同会话对照 `memfd + srbchannel` 与 `enable-shm=no` 纯 socket。

| 状态 / 负载场景（48 kHz 立体声） | 传输路径 | `AudioService` CPU% | `Sentry` CPU% | `pacat` CPU% | 合计（不含 `audioserver`） | PSS / FD / 欠载 |
|---|---|---:|---:|---:|---:|---|
| 空闲（启动后 / 4 流播完排空后） | `memfd` | **0.00%** | — | — | **0.00%** | 35.3→33.6 MiB / 104 / 0 音轨 |
| 1 流 `f32le` 默认缓冲（384 KB/s） | **`memfd + srbchannel`** / 纯 socket | **18.9%** / 18.2% | **53.5%** / 59.7% | **13.0%** / 13.6% | **85.4%** / 91.5% | 34.5 MiB / 108 / 0 |
| 1 流 `s16le` 默认缓冲（192 KB/s） | **`memfd + srbchannel`** | **18.5%** | **53.2%** | **13.1%** | **84.8%** | 35.9 MiB / 108 / 0 |
| 1 流 `f32le` 低延迟（40 ms） | **`memfd + srbchannel`** / 纯 socket | **21.5%** / 20.2% | **64.5%** / 69.9% | **19.7%** / 20.3% | **105.7%** / 110.4% | 34.5 MiB / 108 / 0 |
| **4 流并发 `f32le`（40 ms，1.54 MB/s）** | **`memfd + srbchannel`** | **15.2%** | **44.9%** | **24.0%** | **84.1%** | 34.4 MiB / 117 / **0** |
| 4 流并发 `f32le`（40 ms，1.54 MB/s） | 纯 socket（`noshm`） | 21.4% | 103.9% | 62.3% | 187.6% | 33.2 MiB / 109 / 0 |

---

## 成本归因

- **AAudio MMAP Exclusive + 无锁 Rewind**：绕过 AudioFlinger Mixer 直通硬件 DMA，使低延迟流由硬件 burst 锁定相位（5 ms burst 下最小水线 10 ms）；长缓冲流维持 64 ms 批量渲染降唤醒，并在短流插播、音量/静音与 Seek 时经无锁 SPSC Ring 即时丢弃未提交队列。
- **`memfd + srbchannel` 消除多流 PCM 拷贝**：4 路并发（1.54 MB/s）下纯 `AF_UNIX` 套接字将全部 PCM 逐次拷过 Sentry 与内核缓冲；零拷贝共享内存池使 Sentry CPU 降 56.8%、`pacat` 降 61.5%、总 CPU 降 **2.23×**，仅增 +1.2 MiB PSS 与每客户端 +2 个 `eventfd`（`867d03a8` debug A/B 的单流轻载 Sentry 底噪来自该基线当时的平台轮询开销，多流下真实拷贝节省完全显现）。
- **格式转换、混音与空闲归零**：`s16le` 与 `f32le` 总 CPU 几乎一致（84.8% vs 85.4%）；停播排空后停用 `pa_rtpoll` 定时器、关闭 Oboe 流、解除全部客体 memfd 映射并放弃音频焦点，空闲 CPU 为 0.00%。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
|---|---|
| Release APK 逐线程 CPU% 与 Shared/Exclusive A/B | `YAL-AL10` Release 已测 MMAP Exclusive 延迟、Rewind 与空闲 PSS；同机 Shared vs Exclusive 延迟与逐线程 CPU% 尚待补采 |
| 麦克风采集（`asl_input`）与外接音频设备 | 实测仅覆盖本机扬声器输出与软件报告延迟；`asl_input` 麦克风采集端到端延迟、`microphone` FGS 闭环、蓝牙 A2DP/LE Audio 与 `I16`-only MMAP 硬件分支尚待补测 |
| Guest PipeWire / ALSA 插件路径 | 实测直走原生 `libpulse`（`pacat`）；经 PipeWire `pulse-tunnel` 或 ALSA 插件的一跳额外开销未单独量化 |
