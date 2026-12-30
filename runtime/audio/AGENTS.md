# runtime/audio 模块约定

本文件覆盖宿主音频扩展（`runtime/audio/{kotlin,rust,assets}/`）与客体配置（`guest/audio/`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构见 [docs/subsystems/media/audio.md](../../docs/subsystems/media/audio.md)。

## 模块边界

- `runtime/audio/kotlin` 仅依赖 `framework/{foundation/kotlin/core,process/api,container/kotlin/driver}` 与 `contracts/parcel/process`，零其他 `runtime/*` 兄弟模块或 `//app` 依赖；归属可选 `split_audio`（缺装抛 `FeatureNotInstalledException`）。
- `AudioService` 为按需共享单例（`SharedSingleton`、`retainSelf = true`，复用空令牌 `Binder` 零 `@BinderService`），全局运行唯一 `pa_core`（`asl_output` 48 kHz 立体声 / `asl_input` 48 kHz 单声道，后者经 `pa_core_set_configured_default_source` 锁定为默认源且**绝不污染 `core->default_sample_spec` 或设 `PA_AVAILABLE_NO`**），监听 `<dataDir>/run/audio/pulse/native`——**必须保留目录 inode 仅重建 `native` socket**，防破坏已有容器 `decorfs` 挂载。
- 嵌入式 PulseAudio 17.0、`libsndfile`、`libspeexdsp` 与 Google Oboe 1.11.2 分别由 `//bindings/pulseaudio` 与 `//bindings/oboe`（就近 `overlay.BUILD.bazel`）拆为独立 `.so` 并通过 API 29 / 16 KiB ELF 审计；客体配置打包至 `libasl.erofs.features.audio.so`。

## 关键不变量与雷区

- **播放焦点与采集授权严格分离**：`AudioSession` 拆为两个独立 Actor——采集链路**绝不申请 `USAGE_MEDIA` 音频焦点，亦不因播放焦点丢失而暂停**；播放焦点按代际（`generation`）防旧流抢焦。
- **采集钩子与实时线程零 JNI**：所有 `PA_CORE_HOOK_SOURCE_OUTPUT_*` 钩子严格过滤 `source == asl_input`（绝不触碰 `asl_output.monitor`）；`_FIXATE` 同步查 `RECORD_AUDIO`（未授权即返 `PA_HOOK_CANCEL`），`asl-source` 实时线程仅消费 `watch` 与无锁原子状态，零 JNI/ART 回调。
- **麦克风 FGS 与 0 ms 熄灯**：API 30+ 需求上升沿向 `SupervisorService` 租借 `microphone` FGS；拒绝或撤销立即 `pa_source_output_kill` 断开 `asl_input` 流；需求下降沿以 0 ms 立即关闭 Oboe 输入流并释租（零尾排空）。
- **Oboe 实时回调禁阻塞**：输出/采集回调只访问无锁 SPSC 环与独立 `WakeEvent`（零堆分配、零拷贝、零互斥锁）；全双工 `openStream()` 由 `bindings/oboe` 全局 `OPEN_LOCK` 串行化；采集流保留 Oboe 最大输入 FIFO，不缩 buffer、不跑 `XRunTuner`。

## 验证命令

```sh
bazel run --config=local //tests/device -- audio-oboe --serial <序列号>
```
