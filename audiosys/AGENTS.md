# audiosys 模块约定

本模块只依赖 `:arch`（实现 `com.github.rosetta.arch.SentryExtension`），不依赖 `:core`。App 选择是否引入 `:audiosys`；移除后 `:core` 与 Supervisor 保持原行为。

`src/main/assets/mnt/files/audio/` 存放 guest 客户端的文本配置；App 依赖本模块时，AGP 将其合并进 APK 的资源树。路径映射见 [运行资源](../docs/runtime/assets.md)。

Android 输出使用 Cargo.lock 固定的 oboe-rs 和随 oboe-sys 构建的 Oboe。实时回调只访问预分配的 PCM 和原子状态。设备操作及 PulseAudio 控制由回调之外的所有者负责。

`:audiosys:buildAudio` 通过 `cmake/vcpkg/ports/pulseaudio` overlay port 与 Corrosion 构建 arm64/API 26 的宿主 release 库（Bionic API 26–32 兼容层位于该 overlay port 内）。使用 `./gradlew device --args='audio-oboe -serial <序列号>'` 检查 Oboe 输出。
