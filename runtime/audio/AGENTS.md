# runtime/audio 模块约定

本文件覆盖 `runtime/audio/native/`（Rust 音频服务、嵌入式 PulseAudio 17.0 / libsndfile 1.2.2 / speexdsp 1.2.1 Bazel 原生构建、Oboe 输出与 guest 配置）与 `runtime/audio/android/`（Android 侧 `AudioRole` 与焦点状态机），与[仓库约定](../../AGENTS.md)一起遵守；`CLAUDE.md` 是指向它的符号链接。

`runtime/audio/android`（包 `com.github.rosetta.sys.audio`）只依赖 `//framework/worker/runtime`（以 `@AutoService(RoleFactory::class)` 注册常驻顶层角色 `RoleKey("audio")` 对应的 `AudioRole`），并通过同域 Bazel 目标消费 `//runtime/audio/native` 产出的原生库、UniFFI Kotlin 绑定、`//runtime/audio/native:guest_payload`（打入 `assets/mnt.erofs` 内 `opt/audio/`）与 `assets/licenses/audio/`，不依赖 `//runtime/core/android`。App 选择是否引入 `//runtime/audio/android`；移除后 `//runtime/core/android` 与 Supervisor 保持原行为。

`AudioRole` 在独立常驻 Worker 进程中运行唯一全局 `pa_core` 与 Oboe 输出流，固定监听 `<filesDir>/audio/pulse/native`（目录本身永久保留以维持既有容器 `decorfs` 挂载的同 inode，仅重建 `native` socket），并设 `retainSelf = true` 跨越 Supervisor 重启；多容器同时播放由 PulseAudio 原生混音，全局只持有一份 Android 音频焦点。

`AudioSession` 挂在 `AudioRole` 的子协程作用域上，全部操作运行在主线程之外：`AudioServer` 以 `#[uniffi::export(async_runtime = "tokio")]` 将 `open`、`nextActivity`（`tokio::sync::watch` 携带 `PlaybackActivity(active, generation)`）、`setFocus` 与 `shutdown` 统一导出为原生 Kotlin `suspend fun`（阻塞的 PulseAudio 启停与析构在 Tokio `spawn_blocking` 中执行），Kotlin 侧以单协程 Actor（`Channel` 汇聚 `nextActivity()` 与 `QueuedWork.handler` 投递的 `AudioManager` 焦点回调）经纯状态机 `FocusStateMachine` 串行维护焦点状态（`AUDIOFOCUS_LOSS`/`FAILED` 按活动代际抑制旧流抢焦，新流启动自增 `generation` 自动恢复）。

`runtime/audio/native/assets/guest/` 存放 guest 客户端的文本配置，由 `//app:mnt_erofs` 打包进 APK 的 `assets/mnt.erofs`（镜像内 `opt/audio/`）。路径映射见 [运行资源](../../docs/subsystems/kernel/assets-and-rootfs.md)，架构设计见 [音频系统](../../docs/subsystems/media/audio.md)。

Android 输出直接消费官方 [Google Oboe 1.11.2](https://github.com/google/oboe/releases/tag/1.11.2) 发布归档（`MODULE.bazel` `@oboe` + `bazel/patches/oboe.patch` + `bazel/overlays/oboe.BUILD.bazel` 编译独立 16 KB 对齐 `liboboe.so`，暴露 ADPF 性能提示、`FilterAudioStream` 转发与设备子流采样率），在 `runtime/audio/native/src/oboe{,.rs,/bridge.{hpp,cc}}` 通过 `cxx.rs`（`#[cxx::bridge]`）对接 Rust。实时回调经独占 `ring::Consumer` 直读预分配 SPSC 环形缓冲并通过 Dekker `SeqCst` `eventfd`（`WakeEvent`）按低水线唤醒 `rosetta-sink`（`THREAD_PRIORITY_AUDIO`，nice -16），零中间拷贝、零堆分配、零互斥锁；设备操作、AAudio XRun 自适应与 PulseAudio 动态延迟控制由回调之外的所有者负责。

嵌入式 PulseAudio 17.0（`libpulse.so`、`libpulsecommon-17.0.so`、`libpulsecore-17.0.so`、`libprotocol-native.so`）、`libsndfile.so`（1.2.2）、`libspeexdsp.so`（1.2.1）、`liboboe.so`（Google Oboe 1.11.2）与 `librosetta_audio.so` 均由 Bazel（`MODULE.bazel` + `bazel/overlays/{libsndfile,speexdsp,pulseaudio,oboe}.BUILD.bazel` + `runtime/audio/native/BUILD.bazel`）直接面向 `android_arm64_api29` 编译，并与宿主其他原生库共享唯一 `libc++_shared.so` 与 `libmimalloc.so`（Bionic API 29–32 `<execinfo.h>` 兼容层复用共享模块 `//framework/compat/bionic:execinfo`，`runtime/audio/native/pulseaudio/` 仅保留 PulseAudio 专属的 `ltdl.h` 占位桩），全部 8 个音频 `.so` 均纳入 16 KB 页对齐与 Android API 29 符号审计门禁，不依赖 vcpkg、Corrosion、Meson 或 pkgconf。使用 `bazel run --config=local //tools/device -- audio-oboe -serial <序列号>` 检查 Oboe 输出。
