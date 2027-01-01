# 音频子系统性能与开销

[文档目录](../README.md) · [音频子系统架构](../subsystems/media/audio.md) · [硬件编解码实测](codec.md) · [测量方法](../testing/performance.md) · [术语表](../guide/glossary.md)

**按需拉起的单例 `AudioService` 在空闲时只占 13.6–17.1 MiB PSS、0 条活跃音轨和 0.00% CPU；进入播放后自动协商 `shared memfd` 零拷贝与 AAudio MMAP Exclusive 硬件直通，实测 Sink 延迟 25.9–27.9 ms，4 路并发低延迟播放下比纯 socket 省下 2.23× 总 CPU。麦克风采集（`asl_input`）实测走 AAudio MMAP Shared（`VoiceRecognition`）、Source 延迟 6.7–8.0 ms 且停录 0 ms 关闭硬件流（API 35 模拟器功能验证绿点 0.05 s 内熄灭、5 s 降级宽限与 Supervisor 重启 FGS 租约自动恢复）；同机 Release 30 ms 受控 A/B 显示，原生 `libpulse` 总 CPU 最低（播放 58.50% / 采集 40.58%），经 Guest PipeWire `pulse-tunnel`（`F32LE` 零转换）增至 1.39× / 1.31×，经 ALSA `pulse.conf` 10 ms 周期增至 1.34× / 2.42×。**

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

### 3. 麦克风采集（`asl_input`）真机闭环与 Android 15 FGS / 隐私指示灯功能验证

**本节在 Release 包上分两层验收 `asl_input` 全链路：物理真机（API 29）实测硬件采集质量、延迟、0 ms 停录与 Supervisor 重启认养，API 35 模拟器（仅功能验证、不作性能结论）补齐 API 30+/12+ 的 `microphone` FGS 租约、系统绿点熄灭与 5 s 降级宽限。**

条件：
- **真机硬件与采集闭环**：Honor `YAL-AL10`（Kirin 980，Android 10 / API 29，`aaudio.mmap_policy=2`），源码 `03adf0659` + `guest/audio/assets/` 模板修复，`rosetta-release.apk`（`versionCode=202701010`，全量 `opt`，`dexopt speed`），ARM64 8 核前台；Alpine 3.21 容器（`--label dev.asl.audio=true`，`pulseaudio-utils 17.0`、`alsa-utils 1.2.12`、`alsa-plugins-pulse 1.2.12`、`pipewire 1.2.7`、`wireplumber 0.5.7`）。
- **API 30+/12+ FGS 与绿点功能验证**：`Pixel_9a` AVD（`sdk_gphone64_arm64`，Android 15 / API 35，同份 `rosetta-release.apk` `03adf0659`，仅功能验证）。

| 验证项 | 载体 | 实测结果 | 结论 |
|---|---|---|---|
| 默认源与空闲基线 | `YAL-AL10`（API 29） | `pactl info` 报 `Default Sink: asl_output`、`Default Source: asl_input`、`Default Sample Specification: float32le 2ch 48000Hz`；空闲 `AudioService` 0.00% CPU（`asl-pa`/`asl-sink`/`asl-source` 均为 0.0%）、17.1 MiB PSS（Native 2.7 MiB）、0 音轨 | 通过 |
| 未授 `RECORD_AUDIO` 门禁与 `monitor` 隔离 | `YAL-AL10`（API 29） | `parec` 立刻退出（`rc=1`，`Stream error: Access denied`），`arecord -D default` 立刻失败（`Unable to create stream: Access denied`），0 条输入音轨；并发播放并录 `asl_output.monitor` 成功采集 643,200 B（`finite=True`、`peak=0.25000`、`rms=0.17678`、0 零值断帧）；拆分为仅播放 `pulse-tunnel.conf` + `disable-libcamera.conf` 后 PipeWire/WirePlumber 正常启动且 `pw-play` 零报错 | 通过 |
| 授权后三路径采集质量与延迟 | `YAL-AL10`（API 29） | Oboe 走 `AudioMmapIn` MMAP Shared（`VoiceRecognition`、`48 kHz` 单声道、`deviceId=10`、`burst=240 fr` / `5.0 ms`、`capacity=1440 fr`、`I16` 硬件转 `f32le`），三路径均验证 `memfd:pulseaudio` + `srbchannel`，且 `float32le` 流均报 `Resample method: n/a`：`parec 30 ms` Source 延迟 **6.76 ms**（默认 **11.46 ms**，零值连段 ≤ 3 fr / 0.06 ms）；`arecord -d 3` `S16_LE`（288,000 B，**7.04 ms**，`Resample method: copy`）与 `FLOAT_LE`（576,000 B，**8.02 ms**，`Resample method: n/a`）均精确 3.000 s；`pw-record --target asl_input`（启用 `pulse-tunnel-mic.conf`）Source 延迟 **7.99 ms**、`F32LE 1 48000`、`ERR=0`（589,824 B / 3.072 s，`finite=True`，`peak=0.00882`、`rms=0.00088`） | 通过 |
| 停录 0 ms 关闭硬件流 | `YAL-AL10`（API 29） | 停录后 `AAudioStream_requestStop` 立即触发，+23 ms 退出 Shared 回调、+28 ms 上报 `APM::AudioInputDescriptor` 停录事件（`event=1`）、+31 ms 触发 `onAllAppsFinishRecording`、+201 ms 完成 `AAudioStream_close`，首轮采样即见 `asl_input IDLE` 与 0 音轨（无输出侧 500 ms 尾排空） | 通过 |
| Supervisor 崩溃后 `AudioService` 存活认养 | `YAL-AL10`（API 29） | 10 s `parec` 录至中途 `am crash 14474` 杀掉 `:supervisor`，~1 s 后新进程 PID `18120` 就绪，`AudioService` 保持原 PID `14963`（`retainSelf=true`），`parec` 完整结束（`rc=0`，1,864,320 B / 9.710 s，`finite=True`，零值连段 ≤ 3 fr） | 通过 |
| `microphone` FGS、绿点 0 ms 熄灭与 5 s 降级宽限 | `Pixel_9a` AVD（API 35，仅功能） | 未授权 `parec` 91.1 ms 返 `Access denied` 且 `SupervisorService` 保持 `types=0x40000000`；授权开录后升至 `types=0x40000080`（`SPECIAL_USE \| MICROPHONE`），`AppOps RECORD_AUDIO (running)`，SystemUI `PrivacyItemController` 报 `TYPE_MICROPHONE` 且 `Has persistent privacy dot: true`。7 s 录音（越过 SystemUI 5 s 最短显示保持期）停录后 `+0.05 s` 首个采样点即见 `AppOps` 停止、`mic_items=0`、`Has persistent privacy dot: false`，而 `types=0x40000080` 保持至 `+2.53 s` 并在 `+5.53 s` 降回 `0x40000000`；退至桌面（`HOME`）停录后在 5 s 宽限内后台复录 2 s 成功（`rc=0`，362,496 B），复录停后 `+2.6 s` 仍持 `0x40000080`、`+6.1 s` 降回 `0x40000000` | 通过 |
| Supervisor 重启后 FGS 租约自动恢复 | `Pixel_9a` AVD（API 35，仅功能） | 12 s `parec` 中途 `am crash 5139` 杀掉 `:supervisor`，3 s 后新 `:supervisor` PID `6563` 就绪，`AudioService` 保持原 PID `5768`，`SupervisorService` 自动重放 `types=0x40000080`、`AppOps` 持续 `(running)`，`parec` 完整结束（`rc=0`，2,292,364 B） | 通过 |

> Android 15 平台行为说明：前台 `MainShellActivity` 启动的 `SupervisorService` 会由系统在 `ServiceRecord` 上锁存 `mAllowWiu_noBinding=PROC_STATE_TOP`（即使退至 `HOME`、超过 30 s `SERVICE_LAUNCH` 临时白名单或经历 `START_STICKY` 重启仍保持），而 `devtools`（`adb shell`）启动则带 `SYSTEM_UID`，因此常规前台启动后即使 5 s 宽限过期、后台重申 `0x40000080` 仍获 Android 15 放行；冷后台无豁免拒升（`SecurityException` / `ForegroundServiceStartNotAllowedException` 回滚并触发 `KILL_OUTPUTS`）的分支由宿主单测 `SupervisorFgsControllerTest`、`EmployeeHostBridgeTest` 与 `activity.rs` 覆盖。

### 4. Guest PipeWire / ALSA 插件路径受控 A/B（Release APK）

**本节在同机 Release 包上对比原生 `libpulse`、ALSA `pulse.conf` 与 Guest PipeWire `pulse-tunnel`（含 `WirePlumber`）在 `memfd + srbchannel` 模式下的 CPU、延迟与内存开销。** 结论：30 ms 低延迟同口径下，原生 `libpulse` 总 CPU 最低（播放 **58.50%** / 采集 **40.58%**）；Guest PipeWire 多经一层容器守护进程，播放增至 **81.10%**（+22.60 pp，**1.39×**）、采集增至 **53.13%**（+12.55 pp，**1.31×**），且 `WirePlumber` 稳态活跃 CPU 为 **0.00%**；ALSA 30 ms 缓冲 / 10 ms 周期因高频唤醒，播放达 **78.58%**（+20.08 pp，**1.34×**）、采集达 **98.04%**（+57.46 pp，**2.42×**），改用 ALSA 默认 500 ms 缓冲可将播放总 CPU 压至 **16.63%**（**0.28×**，端到端延迟约 478 ms）。

条件：Honor `YAL-AL10`（Kirin 980，Android 10 / API 29，`aaudio.mmap_policy=2` / `mmap_exclusive_policy=2`），源码 `03adf0659` + `guest/audio/assets/` 修复，`rosetta-release.apk`（全量 `opt`，`dexopt speed`），ARM64 8 核前台亮屏、不锁频；15 s 确定性 440 Hz `float32le` PCM/WAV 放于容器 `tmpfs`，热身 3 s 后采稳态 8 s（采样窗口内零探测，CPU% 按 `100% = 1 核` 计），3 轮串行交替顺序（`A→B→C`、`C→B→A`、`A→B→C`），每轮间隔确认 `AudioService` 回到 `IDLE`。全部路径均验证 `float32le`、`Resample method: n/a`、`memfd + srbchannel` 与 **0 次 Oboe/AudioFlinger 欠载**。

#### 播放路径（48 kHz 立体声 `float32le`，384 KB/s，1 路，3 轮中位数 `[min–max]`，括注首轮 R1）

| 路径与参数 | `AudioService` CPU% (`pa`/`sink`/`oboe`) | `Sentry` CPU% | 客体客户端 / `pipewire` / `wireplumber` | **合计（不含 `audioserver`）** `[R1]` | 相对 `A1` | `audioserver` | 硬件 / 流 / 缓冲延迟 (ms) | `AudioService` PSS |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `A1` 原生 `pacat --latency-msec=30` | 12.17 `[12.01–12.25]` (3.5/3.3/5.3) | 27.41 `[27.18–27.61]` | 19.01 / — / — | **58.50% `[58.44–58.55]`** `[58.44]` | 1.00× | 0.12% | 27.7 / 27.7 / 20.0 | 18.7 MiB (Native 3.1) |
| `A2` 原生 `pacat --latency-msec=40` | 10.49 `[9.14–10.77]` (2.3/2.9/5.0) | 22.85 `[19.93–23.41]` | 15.04 / — / — | **48.38% `[42.08–49.40]`** `[42.08]` | 0.83× | 0.23% | 27.8 / 27.5 / 25.0 | 19.0 MiB (Native 3.1) |
| `B1` ALSA `aplay`（30 ms / 10 ms 周期） | 10.28 `[10.23–10.35]` (2.4/2.8/5.0) | 38.20 `[37.44–38.24]` | 30.14 / — / — | **78.58% `[78.26–78.62]`** `[78.62]` | 1.34× | 0.12% | 25.1 / 27.9 / 20.0 | 19.0 MiB (Native 3.1) |
| `B2` ALSA `aplay`（默认 500 ms 缓冲） | 4.92 `[4.68–4.92]` (0.3/0.5/4.1) | 8.09 `[7.96–8.18]` | 3.75 / — / — | **16.63% `[16.37–16.76]`** `[16.76]` | 0.28× | 0.23% | 56.6 / 61.7 / 416.0 | 19.0 MiB (Native 3.1) |
| `PW_idle` PipeWire + WirePlumber 空闲 | 0.00 `[0.00–0.12]` (0.0/0.0/0.0) | 1.16 `[1.05–1.28]` | 0.00 / 0.47 / 0.12 | **1.75% `[1.64–1.75]`** `[1.64]` | — | 0.00% | 0.0 / 0.0 / 17.5 | 17.6 MiB (Native 3.2) |
| `C1` PipeWire `pw-play`（`pulse.latency=30`） | 14.43 `[14.17–14.77]` (5.0/4.2/5.1) | 32.33 `[32.16–32.81]` | 1.28 / 33.09 / 0.00 | **81.10% `[80.58–81.76]`** `[81.76]` | 1.39× | 0.35% | 26.3 / 27.5 / 17.5 | 16.9 MiB (Native 3.2) |

#### 采集路径（48 kHz 单声道 `float32le`，192 KB/s，1 路，3 轮中位数 `[min–max]`，括注首轮 R1）

| 路径与参数 | `AudioService` CPU% (`pa`/`src`/`oboe`) | `Sentry` CPU% | 客体客户端 / `pipewire` / `wireplumber` | **合计（不含 `audioserver`）** `[R1]` | 相对 `CA` | `audioserver` | 硬件 / 流 / 缓冲延迟 (ms) | `AudioService` PSS |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `CA` 原生 `parec --latency-msec=30` | 3.50 `[3.37–3.50]` (1.4/0.8/1.2) | 26.63 `[26.35–26.70]` | 10.61 / — / — | **40.58% `[40.46–41.28]`** `[40.58]` | 1.00× | 2.44% | 6.82 / 6.81 / 0.0 | 18.3 MiB (Native 3.1) |
| `CB` ALSA `arecord`（30 ms / 10 ms 周期） | 7.46 `[7.37–7.56]` (3.7/2.1/1.6) | 49.32 `[49.25–51.50]` | 40.31 / — / — | **98.04% `[96.78–99.27]`** `[96.78]` | 2.42× | 2.44% | 6.72 / 6.68 / 0.0 | 18.8 MiB (Native 3.1) |
| `CC` PipeWire `pw-record`（`pulse.latency=30`） | 4.78 `[4.76–4.90]` (2.2/1.3/1.3) | 26.36 `[26.01–26.91]` | 1.98 / 19.48 / 0.00 | **53.13% `[52.49–53.53]`** `[53.53]` | 1.31× | 2.45% | 6.78 / 6.79 / 0.0 | 17.6 MiB (Native 3.2) |

- **PipeWire 图调度与额外内存**：`pw-top` 显示播放量子 `QUANT=2048 @ 48 kHz`（42.7 ms，`asl_output` `WAIT 219 us–1.1 ms`、`BUSY 967 us–1.5 ms`，3 轮 `ERR=0`），采集量子 `QUANT=1024 @ 48 kHz`（21.3 ms，`asl_input` `WAIT 218 us–1.3 ms`、`BUSY 476–704 us`，3 轮 `ERR=0`；`pw-record` 第 1/2 轮 `ERR=0`、第 3 轮 `1`）。常驻容器侧 `pipewire` 占客体 `VmRSS` 33.9–36.5 MiB（宿主 Executor PSS 49.0–55.1 MiB），`wireplumber` 占宿主 Executor PSS 57.9–61.3 MiB；`B1`（ALSA 30 ms）第 1 轮出现 1 次客户端侧 ALSA underrun，第 2/3 轮为 0，全表 Oboe/AudioFlinger 硬件欠载均为 0。

---

## 成本归因

- **AAudio MMAP Exclusive + 无锁 Rewind**：绕过 Android AudioFlinger Mixer 直通硬件 DMA，让低延迟流直接由硬件 burst 锁定相位（5 ms burst 下最小水线为 10 ms）。长缓冲流则维持 64 ms 批量渲染以减少唤醒；遇到短流插播、调音量/静音或 Seek 时，通过无锁 SPSC Ring 立刻丢弃未提交队列，保证听感顺滑。
- **`memfd + srbchannel` 消除多流 PCM 拷贝**：4 路并发（1.54 MB/s）时，纯 `AF_UNIX` socket 要把全部 PCM 数据逐次拷过 Sentry 和内核缓冲；改用零拷贝共享内存池后，Sentry CPU 降了 56.8%、`pacat` 降了 61.5%、总 CPU 降了 **2.23×**，代价只是多占 +1.2 MiB PSS 和每客户端 +2 个 `eventfd`。注：`867d03a8` debug A/B 单流轻载下 Sentry 底噪偏高，来自该基线当时的平台轮询开销，到了多流高带宽下零拷贝的真实收益就完全显现了。
- **格式转换、混音与空闲归零**：`s16le` 与 `f32le` 的总 CPU 几乎持平（84.8% vs 85.4%）。停播排空后，系统会停掉 `pa_rtpoll` 定时器、关闭 Oboe 流、解除全部客体 memfd 映射并释放音频焦点，因此空闲 CPU 保持在 0.00%。
- **ALSA 插件与 Guest PipeWire 额外开销归因**：
  - **ALSA `pulse.conf` 周期唤醒放大**：`alsa-plugins-pulse` 在容器内经 `libpulse` 直连宿主 `AudioService`（无额外守护进程），但 `B1`/`CB` 设定 10 ms 周期后会显著提高客体与 Sentry 的 `poll`/信号唤醒频次，导致 30 ms 采集总 CPU 升至原生 `parec` 的 **2.42×**（Sentry `49.32%` vs `26.63%`，客户端 `40.31%` vs `10.61%`）；改用默认 500 ms 缓冲（`B2`）将 `configured` 放宽到 64 ms 后，总 CPU 骤降至 **16.63%**。
  - **Guest PipeWire `pulse-tunnel` 二次转发**：`pulse-tunnel.conf` / `pulse-tunnel-mic.conf` 显式声明 `F32LE` 48 kHz（消除默认 `S16LE` 往返转换，`Resample method: n/a`）并拆分播放/录音模板（规避未授 `RECORD_AUDIO` 时 PipeWire 1.2.7 `module-pulse-tunnel` 在 `PA_ERR_ACCESS` 回调重入 `pa_threaded_mainloop_lock` 导致 `SIGABRT`）。稳态路由完成后 `WirePlumber` 活跃 CPU 为 **0.00%**，额外 CPU 主要来自 `pipewire` 进程图调度与双段共享内存桥接（播放 `33.09%`、采集 `19.48%`），使总 CPU 升至原生 `libpulse` 的 **1.39×**（播放）与 **1.31×**（采集），并带来约 107–116 MiB 的容器侧常驻进程 PSS（`pipewire` + `wireplumber`）；空闲时两端流保持 `Corked`，宿主 `AudioService` 仍维持 **0.00%** CPU 与 0 硬件音轨。

---

## 覆盖缺口

| 未覆盖项 | 当前边界 |
|---|---|
| Release APK Shared vs Exclusive 同机 A/B | `YAL-AL10` Release 已完成 MMAP Exclusive 延迟、Rewind、逐线程 CPU%、`asl_input` 采集与 PipeWire/ALSA 插件 A/B；同机 Shared vs Exclusive 延迟与 CPU 对照尚待补采 |
| 物理真机 API 31+ FGS 与隐私指示灯复验 | `microphone` FGS 租约、系统绿点 0 ms 熄灭、5 s 降级宽限与 Supervisor 重启租约自动恢复已在 `Pixel_9a`（Android 15 / API 35）AVD 上完成功能闭环，待 Android 12–16 物理真机复验 |
| 外接音频设备与声学环回延迟 | 目前只测了本机扬声器与内置麦克风的软件上报延迟；蓝牙 A2DP/LE Audio、USB-C DAC 路由切换/断连恢复、仅支持 `I16` 的 MMAP 输出硬件分支以及端到端声学环回延迟尚待外设实测 |
