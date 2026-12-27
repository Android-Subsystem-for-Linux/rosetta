# runtime/codec 模块约定

本文件覆盖独立宿主硬件视频编解码服务 `CodecService`（Rust `runtime/codec/rust/` -> `libasl.codec.so` 与 Kotlin `runtime/codec/kotlin/` -> `com.github.asl.sys.codec`），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。架构设计见 [docs/subsystems/media/codec.md](../../docs/subsystems/media/codec.md)。

## 模块边界

- `runtime/codec/rust`（crate `asl-codec`，产出 `libasl.codec.so`）复用 `//framework/dbus`、`//contracts/dbus`、`//framework/media:asl_media`、`//framework/ndk:asl_ndk_compat` 与 `//bindings/libyuv:asl_libyuv`，**不依赖**任何其他 `runtime/*` 兄弟模块或 `//app`。
- `runtime/codec/kotlin`（包 `com.github.asl.sys.codec`，UniFFI 绑定包 `com.github.asl.sys.codec.bindings`，归属可选 `split_codec` Split APK，同包打包 `libasl.codec.so` 与 `lib/arm64-v8a/libasl.erofs.features.codec.so`）仅依赖 `//framework/container/kotlin:driver` 与 `//framework/{foundation/kotlin,process/api}`（复用默认空令牌 `Binder`，零 `@BinderService` 依赖），以 `@AutoService(EmployeeFactory::class)` 注册按需共享顶层单例服务 `EmployeeType("codec")`（继承 `ManagedSessionService`、`EmployeeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = 60.seconds)`，`retainSelf = true`），以 `@AutoService(ContainerDriver::class)` 注册 `CodecDriver`（显式 `dev.asl.codec=true` 强制需要 `split_codec`，`dev.asl.graphics=true` 缺省按 `AUTO` 语义在缺装 `split_codec` 时静默跳过），监听 `<dataDir>/run/codec/video`（P2P D-Bus `dev.asl.Codec1`），零活跃连接与编解码实例时通过 `notifyIdleStateChanged()` 触发 60 秒空闲回收。
- 统一承接 Sentry `/dev/video32`（硬解）与 `/dev/video33`（硬编）请求，进程内共享 `LocalFrameStore`（句柄区间 `0xC000_0000..=0xFFFF_FFFF`），并经 `asl_media::ahb_pool` 的 `AhbPoolSender` / `AhbPoolReceiver` 支持零拷贝跨进程 AHB 租约。

## 关键不变量

- **API 29 ELF 符号纪律**：仅静态链接 NDK API <= 29 符号（`libmediandk.so`、`libnativewindow.so`、`libEGL.so`、`libGLESv3.so`、`libandroid.so`）与独立共享库 `libyuv.so` / `libc++_shared.so`；所有 `AMediaFormat` 键名一律使用 C 字符串字面量（如 `c"mime"`、`c"video-bitrate"`、`c"request-sync"`），禁止引用 `AMEDIAFORMAT_KEY_*` 全局符号，禁止手写 `extern "C"` 块。
- **解码回调线程**：`VideoDecoderHost` 复用当前 `CodecService` 独占 `:employee*` 进程的 `QueuedWork`（`QueuedWork.dispatcher` 与 `QueuedWork.handler`）串行化解码命令与 `MediaCodec.Callback`，不额外创建 `HandlerThread`。
- **纯 Rust NDK 编码与严格析构顺序**：每个 `/dev/video33` 编码实例独占一条 GL + 输入工作线程（`asl-enc-gl-<id>`，空闲零 EGL 显存占用），异步 `AMediaCodec_setAsyncNotifyCallback` 经注册表防 Drop-UAF；销毁时严格按「暂停 GL 线程并释放编码器引用 -> 停止输出任务 -> `AMediaCodec_stop` + `AMediaCodec_delete` -> GL 线程销毁 `EGLSurface` 与 `EglBlitter` -> `ANativeWindow_release`」顺序执行。
- **CSD 缓存与配额保护**：编码输出自动缓存 `CODEC_CONFIG`（SPS/PPS/VPS）并在开启 `prepend_sps_pps` 时为缺失头部字节的每个关键帧前置拼接；单对端（`SO_PEERCRED.pid`）并发编解码实例上限为 4，超出返回 `-EMFILE`。
