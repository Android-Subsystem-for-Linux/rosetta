# 4 KiB Android FGS 专项探针

该诊断 APK 有两个独立的前台 Service 进程。两者先在 ART 中各预留 256 GiB 空 memfd 虚拟窗口；测试命令可再加载仅供诊断的 Go `c-shared` 运行时及 Gum/Rust。guest 指令仍在 Service PID 的原生线程执行。探针成功后主动结束该 PID，因此这不是产品生命周期验收。

## 构建

从仓库根目录执行：

```sh
git submodule update --init --recursive third_party/frida-gum
cmake -S core -B .tools/cmake-gum-probe -G Ninja -DCMAKE_TOOLCHAIN_FILE=/Users/luke/Library/Android/sdk/ndk/30.0.16248370/build/cmake/android.toolchain.cmake -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-26
cmake --build .tools/cmake-gum-probe --target frida_gum_devkit
GOOS=android GOARCH=arm64 CGO_ENABLED=1 CC=/Users/luke/Library/Android/sdk/ndk/30.0.16248370/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android26-clang go build -buildmode=c-shared -o .tools/target/aarch64-linux-android/debug/libgoprobe.so tests/gum_fgs_probe/go_runtime/main.go
# 探针已剥离到 a64shim/probes 独立 crate(生产 a64shim 无探针特性)。
# liba64shim.so 由 :a64shim gradle 模块产出;liba64shim_probes.so 用下式手工构建;
# libgoprobe.so 的构建见下文。
ANDROID_NDK=/Users/luke/Library/Android/sdk/ndk/29.0.14033849 ROSETTA_GUM_DEVKIT=$PWD/third_party/frida-gum/build/rosetta-android-arm64/gum/devkit CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=/Users/luke/Library/Android/sdk/ndk/29.0.14033849/toolchains/llvm/prebuilt/darwin-x86_64/bin/clang RUSTFLAGS="-Clink-args=--sysroot=/Users/luke/Library/Android/sdk/ndk/29.0.14033849/toolchains/llvm/prebuilt/darwin-x86_64/sysroot -Cdefault-linker-libraries=yes -Clink-args=--target=aarch64-none-linux-android26" cargo build --manifest-path a64shim/probes/Cargo.toml --locked --target aarch64-linux-android
./gradlew :tests:gum_fgs_probe:assembleDebug --offline --no-daemon
adb install -r tests/gum_fgs_probe/build/outputs/apk/debug/gum_fgs_probe-debug.apk
```

构建机还需安装 Android NDK r29，供固定 fork 使用的 Frida 官方构建链调用；应用及 Rust 仍使用上面指定的 NDK r30。Frida 的版本锁定依赖缓存放在其源码树的忽略目录 `deps/`，生成件放在 `build/rosetta-android-arm64/`，均不提交。设备须是 Android ARM64、4 KiB 页；本次设备为 API 36 模拟器 `emulator-5554`。先以 `adb shell getconf PAGESIZE` 核对为 `4096`。这里的 Java `Os.memfd_create` 只在 API 30+ 可调用；**该诊断包尚未验证 API 26–29**，产品 Rust 实现不能依赖 Java 此 API。

## 运行

将下列命令中的 `MODE` 换成 `product_window_go`、`code_map_go`、`code_map_fault_go`、`offset_go`、`guard_go`、`fault_go`、`entry_go`、`entry_call_go`、`entry_call_offset_go`、`interrupt_go`、`interrupt_direct_go`、`interrupt_preserve_go`、`interrupt_threads_go`、`interrupt_jit_go`、`bench_raw_go`、`bench_go`、`bench_pair_go`、`poll_bench_raw_go` 或 `poll_bench_go`：

```sh
adb shell am start-foreground-service -n 'com.github.rosetta.gumprobe/.OffsetProbeService\$A' --es probe_mode MODE
adb shell am start-foreground-service -n 'com.github.rosetta.gumprobe/.OffsetProbeService\$B' --es probe_mode MODE
adb logcat -d -s GumOffsetProbe:I RosettaGumNative:I
```

`GumOffsetProbe` 的 `role`、`pid`、`base`、`capacity_gib` 证明进程与窗口；`RosettaGumNative` 的 `*_PASS` 是该模式的机器检查结果。Service 在记录预留结果后等待 5 秒再进入 native 探针，此时可用 `adb shell dumpsys activity services com.github.rosetta.gumprobe` 核对两者为 `isForeground=true`；本次快照在 [FGS 状态](results/2026-09-27-fgs-state.txt)。原始过滤日志在 [4 KiB 日志](results/2026-09-27-4k-logcat.txt)；包含开发期间修正前的失败记录，按时间与 PID 对照最终结果。

固定 fork 下，`interrupt_go` 在全 32 个 Q 寄存器检查后应输出 `SAFE_POINT_PASS bad_mask=0x0`；原版 Gum 的失败对照保存在 [旧日志](results/2026-09-27-4k-logcat.txt)。`interrupt_direct_go` 和 `interrupt_preserve_go` 仍是诊断路径，不进入正式热路径。依据见 [向量状态修复](../../docs/gum-fpsimd-review.md)。

`entry_call_go` 使用 Stalker 跟踪下的普通原生调用进入 guest，`entry_call_offset_go` 再将该入口接到两个不同基址的低逻辑地址客体；两者不读取 Gum 缓存体地址。双 FGS 结果在[补丁库日志](results/2026-09-27-fork-logcat.txt)。

`product_window_go` 不使用 Java 的固定地址预留；先加载诊断 Go 运行时，再加载带早期 Rust 预留逻辑的 `a64shim`，在两个 FGS 进程验证逻辑低页 `G` 映射到各自窗口、恢复空底板，并记录实际宿主基址。该模式需以 `window-probes` 功能构建 native 库。4 KiB 模拟器中两个进程均取得 256 GiB 容量；这次 ASLR 恰好给出了相同基址，独立基址能力另由多次原生进程探针验证。

`code_map_go` 与 `code_map_fault_go` 使用不同基址的两个 256 GiB 窗口，先加载 ART＋诊断 Go 运行时，再让各自的 Rust 原生线程执行 Gum 内部地址映射。前者验证缓存命中的调用返回及逻辑寄存器，后者验证越界目标和故障时 x16/x17。结果分别见[调用日志](results/2026-09-27-code-map-logcat.txt)与[故障日志](results/2026-09-27-code-map-fault-logcat.txt)。这两项仍是探针，不代表正式 guest 或 baseline。

Shell 原生探针可直接运行 `/data/local/tmp/rosetta_stalker_public_entry_probe --offset`、`--guard`、`--fault`、`--bench`、`--bench-pair`，以及 `/data/local/tmp/rosetta_stalker_safe_point_probe --jit`、`--two-threads`、`--poll-bench`；其执行环境没有 ART/Go，不能替代上面的 FGS 测试。

向量边界最小复现另用 `stalker_vector_minimal_probe`：固定 fork 下，普通运行和 `--clobber-in-transform` 均应输出 `gum_mask=0x0 callout_bad=0x0`。它故意让宿主 Transformer 回调改写按 C ABI 可随意使用的 q16–q18，以检验 Gum 是否为 guest 保存这些寄存器；原版 Gum 的失败值为 `gum_mask=0xe callout_bad=0x70000`。源码和判断见 [向量状态修复](../../docs/gum-fpsimd-review.md)。
