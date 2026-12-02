# audiosys 模块约定

本模块只依赖 `:arch`（以 `@AutoService(RoleFactory::class)` 注册常驻顶层角色 `RoleKey("audio")` 对应的 `AudioRole`），不依赖 `:core`。App 选择是否引入 `:audiosys`；移除后 `:core` 与 Supervisor 保持原行为。

`AudioRole` 在独立常驻 Worker 进程中运行唯一全局 `pa_core` 与 Oboe 输出流，固定监听 `<filesDir>/audio/pulse/native`（目录本身永久保留以维持既有容器 `decorfs` 挂载的同 inode，仅重建 `native` socket），并设 `retainSelf = true` 跨越 Supervisor 重启；多容器同时播放由 PulseAudio 原生混音，全局只持有一份 Android 音频焦点。

`AudioSession` 挂在 `AudioRole` 的子协程作用域上，所有操作运行在主线程之外：阻塞的 native 启停与 `setFocus` 在 `Dispatchers.IO` 执行，播放需求经 UniFFI 导出的可挂起 `AudioServer.nextActivity()` 驱动，焦点状态机与 `AudioManager` 回调串行运行在 `com.github.rosetta.arch.QueuedWork` 的 `dispatcher`/`handler` 上。

`src/main/assets/mnt/files/audio/` 存放 guest 客户端的文本配置；App 依赖本模块时，AGP 将其合并进 APK 的资源树。路径映射见 [运行资源](../docs/runtime/assets.md)。

Android 输出使用 Cargo.lock 固定的 oboe-rs 和随 oboe-sys 构建的 Oboe。实时回调只访问预分配的 PCM 和原子状态。设备操作及 PulseAudio 控制由回调之外的所有者负责。

`:audiosys:buildAudio` 通过 `cmake/vcpkg/ports/pulseaudio` overlay port 与 Corrosion 构建 arm64/API 26 的宿主 release 库（Bionic API 26–32 兼容层位于该 overlay port 内）。使用 `./gradlew device --args='audio-oboe -serial <序列号>'` 检查 Oboe 输出。
