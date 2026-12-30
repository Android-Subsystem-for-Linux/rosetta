# 音频子系统性能与开销

[文档目录](../README.md) · [音频子系统架构](../subsystems/media/audio.md) · [硬件编解码实测](codec.md) · [测量方法](../testing/performance.md) · [术语表](../guide/glossary.md)

**按需拉起的单例 `AudioService` 在空闲时只占 13.6 MiB PSS、0 条活跃音轨和 0.00% CPU；进入播放后自动协商 `shared memfd` 零拷贝与 AAudio MMAP Exclusive 硬件直通，实测 Sink 延迟 25.9–27.9 ms，4 路并发低延迟播放下比纯 socket 省下 2.23× 总 CPU。**

---

## 现行条件与对比

### 1. 硬件直通、动态延迟与无锁 Rewind（Release APK）

**本节在 Release 包上实测硬件直通延迟、多流并发以及播放中途切音量/插播短流的响应。** 结论：低延迟单流与 4 路并发的 Sink 延迟都稳定在 25.9–27.9 ms、全程零欠载；长流中途调音量或插播短流都能无缝触发 Rewind，停播半秒内自动销毁硬件音轨回到空闲。

条件：Honor `YAL-AL10`（Kirin 980，Android 10 / API 29，`aaudio.mmap_policy=2` / `mmap_exclusive_policy=2`），源码 `f647e1b7`，`rosetta-release.apk`（全量 `opt`），ARM64 8 核前台；运行 `//tests/device -- audio-oboe` 以及在 `--label dev.asl.audio=true` 的 Alpine 3.21 容器内用 `pacat` 播放 48 kHz 立体声 `float32le`。

| 指标 | 实测结果 | 说明 |
|---|---|---|
| 跨沙箱传输协议 | **`Negotiated SHM: yes`（`shared memfd`）** | 64 MiB 客体 `/memfd:pulseaudio`（1024 × 64 KiB）零拷贝共享映射 |
| Android 输出通路 | **AAudio MMAP Exclusive（`flags 0x4001`）** | 独立 `AudioMmapOut` 线程绕过 AudioFlinger Mixer；`audio-oboe` 18/18 通过，全程零欠载 |
| 硬件 Burst 与校准延迟 | **HAL 5.0 ms（240 帧）/ 校准 17.8 ms** | `min_water = 2×burst = 10.0 ms`，AAudio 初始双缓冲 |
| 空闲回收 | **13.6 MiB PSS（Native 2.9 MiB）/ 0 音轨** | 停播 ≤ 500 ms 排空后切回 `IDLE`，`AudioMmapOut` 自动销毁退出 |

| 播放场景（48 kHz 立体声 `float32le`） | Sink `configured` | Sink 实测延迟 | Client Buffer 延迟 | 备注 |
|---|---:|---:|---:|---|
| `pacat --latency-msec=10 / 20 / 40` | 10.0 ms | **26.8–27.7 / 27.7–27.9 / 26.2–27.9 ms** | 15.0 / 20.0 / 25.0 ms | 端到端 ~41.8 / 47.7 / 52.9 ms |
| `pacat` 默认（2000 ms 长缓冲） | 64.0 ms | **71.5–76.5 ms** | ~1981 ms | 滞回批量补帧模式 |
| 64 ms 长流中切换音量 / 静音 | 64.0 ms | **71.7 → 76.8 ms** | ~1985 ms | 触发 `pa_sink_process_rewind`，播放连续 |
| 64 ms 长流中突插 `--latency-msec=10` 短流 | **64.0 → 10.0 ms** | **71.7 → 27.9 ms** | 短流 **8.3 ms** | 短流端到端 ~36.1 ms；退出后恢复 64.0 ms |
| 4 路并发 `--latency-msec=40`（1.54 MB/s） | 10.0 ms | **25.9–27.6 ms** | 25.0–30.0 ms | 复用单条 `AudioMmapOut`，零崩溃 |

### 2. 空闲 CPU 与 `memfd + srbchannel` 受控 A/B（Debug APK）

**本节在 Debug 包上做同会话受控 A/B，专门量化空闲开销和共享内存零拷贝带来的 CPU 收益。** 结论：空闲态 CPU 严格归零（0.00%）；1 路轻载时零拷贝优势部分被 Debug 基线轮询底噪掩盖，到了 4 路并发（1.54 MB/s）后，总 CPU 从纯 socket 的 187.6% 降到 84.1%（省 2.23×），全程零欠载。

条件：Redmi `22101317C`（Snapdragon 4 Gen 1，API 34），源码 `867d03a8`，`rosetta-debug.apk`（Rust `-Copt-level=2`、PulseAudio 与 Go 为 `fastbuild`），ARM64 8 核，锁核频率一致（1804.8 / 2016.0 MHz），持续采样 6 s（CPU% 按 `100% = 1 核` 计），同会话对比 `memfd + srbchannel` 与 `enable-shm=no` 纯 socket。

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

- **AAudio MMAP Exclusive + 无锁 Rewind**：绕过 Android AudioFlinger Mixer 直通硬件 DMA，让低延迟流直接由硬件 burst 锁定相位（5 ms burst 下最小水线为 10 ms）。长缓冲流则维持 64 ms 批量渲染以减少唤醒；遇到短流插播、调音量/静音或 Seek 时，通过无锁 SPSC Ring 立刻丢弃未提交队列，保证听感顺滑。
- **`memfd + srbchannel` 消除多流 PCM 拷贝**：4 路并发（1.54 MB/s）时，纯 `AF_UNIX` socket 要把全部 PCM 数据逐次拷过 Sentry 和内核缓冲；改用零拷贝共享内存池后，Sentry CPU 降了 56.8%、`pacat` 降了 61.5%、总 CPU 降了 **2.23×**，代价只是多占 +1.2 MiB PSS 和每客户端 +2 个 `eventfd`。注：`867d03a8` debug A/B 单流轻载下 Sentry 底噪偏高，来自该基线当时的平台轮询开销，到了多流高带宽下零拷贝的真实收益就完全显现了。
- **格式转换、混音与空闲归零**：`s16le` 与 `f32le` 的总 CPU 几乎持平（84.8% vs 85.4%）。停播排空后，系统会停掉 `pa_rtpoll` 定时器、关闭 Oboe 流、解除全部客体 memfd 映射并释放音频焦点，因此空闲 CPU 保持在 0.00%。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
|---|---|
| Release APK 逐线程 CPU% 与 Shared/Exclusive A/B | `YAL-AL10` Release 已测 MMAP Exclusive 延迟、Rewind 和空闲 PSS；同机 Shared vs Exclusive 延迟对比和逐线程 CPU% 尚待补采 |
| 麦克风采集（`asl_input`）与外接音频设备 | 目前只测了本机扬声器输出与软件上报延迟；`asl_input` 麦克风采集端到端延迟、`microphone` FGS 闭环、蓝牙 A2DP/LE Audio 以及仅支持 `I16` 的 MMAP 硬件分支尚待补测 |
| Guest PipeWire / ALSA 插件路径 | 目前直走原生 `libpulse`（`pacat`）；多经 PipeWire `pulse-tunnel` 或 ALSA 插件一跳的额外开销尚未单独量化 |
