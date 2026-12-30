# runtime/codec 模块约定

本文件覆盖宿主硬件视频编解码服务 `CodecService`（`runtime/codec/{kotlin,rust}/`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构设计见 [docs/subsystems/media/codec.md](../../docs/subsystems/media/codec.md)。

## 模块边界

- 零其他 `runtime/*` 兄弟模块或 `//app` 依赖；归属可选 `split_codec`（同包打包 `libasl.codec.so` 与 `libasl.erofs.features.codec.so`）。
- `CodecService` 为按需共享单例（`SharedSingleton(idleTimeout = 60s)`、`retainSelf = true`，复用空令牌 `Binder`），监听 `<dataDir>/run/codec/video`（P2P D-Bus `dev.asl.Codec1`），承接 Sentry `/dev/video32`（硬解）与 `/dev/video33`（硬编），并经 `asl_media::ahb_pool` 跨进程零拷贝租借 AHB（测试复用 `MockAhbTransport`）。
- `CodecDriver` 双语义：显式 `dev.asl.codec=true` 缺装 `split_codec` 抛 `FeatureNotInstalledException`；由 `dev.asl.graphics=true` 联动时按 `AUTO` 静默跳过。

## 关键不变量与雷区

- **API 29 符号纪律与禁 `AMEDIAFORMAT_KEY_*`**：所有 `AMediaFormat` 键名一律使用 C 字符串字面量（如 `c"mime"`、`c"video-bitrate"`、`c"request-sync"`），**禁止引用 `AMEDIAFORMAT_KEY_*` 全局符号**，禁止手写 `extern "C"`。
- **解码回调线程**：`VideoDecoderHost` 复用独占 `:employee*` 进程的 `QueuedWork` 串行化解码命令与 `MediaCodec.Callback`，不额外创建 `HandlerThread`。
- **编码器严格析构顺序**：每个 `/dev/video33` 实例独占一条 `asl-enc-gl-<id>` 线程（空闲零 EGL 显存）；销毁必须按「停 GL 线程并释编码器引用 → 停输出任务 → `AMediaCodec_stop` + `delete` → GL 线程销毁 `EGLSurface` 与 `EglBlitter` → `ANativeWindow_release`」顺序执行，异步回调经注册表防 Drop-UAF。
- **CSD 缓存、配额与宿主测试**：自动缓存 `CODEC_CONFIG`（SPS/PPS/VPS）并在 `prepend_sps_pps` 时补全关键帧头部；单对端（`SO_PEERCRED.pid`）并发编解码上限为 4（超出返 `-EMFILE`）；依赖 `memfd`/seal 的宿主单测标 `target_compatible_with = ["@platforms//os:linux"]`（已移除非 Linux 模拟层）。
