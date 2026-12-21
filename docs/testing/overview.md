# 测试

[文档目录](../README.md) · [构建](../development/building.md) · [验收契约](validation.md) · [测量方法](performance.md)

按改动影响选择定点测试，再用完整验收检查回退。要验证什么见[验收契约](validation.md)，结果见[验收结果](../results/acceptance.md)。

```mermaid
flowchart TB
    C["1. 确认改动影响范围"] --> Q["2. 统一静态质量门与宿主测试"]
    Q --> T["3. 对应子系统设备定点测试"]
    T --> A["4. 同一安装产物的完整基线验收"]
    A --> P["5. 涉及热路径时真机复测分层性能"]
```

命令中的设备序列号和 CPU 掩码必须显式指定；设备实验串行执行，不同时运行 baseline 或其他 CPU 压力程序。baseline、target、shard 的含义见[术语表](../guide/glossary.md)。

## 设备规则

- 正在运行容器或 baseline 时不安装 APK：包管理器会重启应用，所有容器随之终止。
- 安装后执行一次 dexopt（`cmd package compile -m speed -f com.github.asl.rosetta`），原因见[构建](../development/building.md#常用命令)。
- 版本升级按空数据部署。需要保留设备安装状态的定点实验，应单独记录清数据与安装方式，不能把它当作升级兼容验证。
- 测试入口先正常打开已安装 App 的主界面并保持前台。部分真机 ROM 在 instrumentation 结束或覆盖安装后会拒绝 shell 从后台启动前台服务，或使后台执行线程停滞且不消耗 CPU；打开主界面后恢复，根因未定位。不修改电源或后台策略；停滞或超时的原记录不改写为通过。
- 模拟器只证明正确性；性能结论在真机得出，条件见[测量方法](performance.md#条件)。
- 设备存储不足时 Android 可能回收应用缓存；阈值取决于系统。运行前检查 `/data` 余量，长期输入放在持久文件目录。

### 枚举时两条 runsc 连接同时中断

Jobs2 的两条 runsc 连接共用一个 Boss。验收期间保持 Rosetta 在前台，保留最近任务，并保持设备的调试应用设置不变。Redmi 上的 AMS 在设置调试应用时会以 `set debug app` 为由强停整个包，从最近任务划掉 Rosetta 时会以 `SwipeUpClean` 为由终止 App 和 Boss。

在运行器启动前用 `adb -s <序列号> logcat -v threadtime -b system -b events` 记录设备日志。将两个 `discovery/stderr.log` 的时间与 `am_kill`、`am_proc_died` 和 `am_proc_start` 中的 Boss PID 对齐。主机终止运行器时也会取消连接，此时两条 runsc 可同时退出而设备上的 Boss 保持原 PID。

## 测试层次

| 层次 | 入口 |
|---|---|
| 静态检查与宿主测试 | `bazel test --build_tests_only //...`，见[质量检查](../development/quality.md) |
| QEMU user-mode ARM64 测试 | Linux x86_64 / BuildBuddy RBE 下随 `bazel test --build_tests_only //...` 自动执行（预编译静态 `qemu-aarch64`，零源码编译），覆盖 `//contracts/abi/go/hosted:hosted_qemu_test`、`//runtime/core/go/sentry/pkg/sentry/boot:boot_qemu_test` 与 `//runtime/core/rust:shim_qemu_test`（653 项进程内 ARM64 DBT 执行、SHC3 缓存与内存/文件单测） |
| 设备测试入口 | `bazel run //tests/device -- COMMAND [flags]`，不带参数时列出全部命令；报告写到 `tests/build/reports/` |
| Android 首页 | 安装同一签名的 App 和测试 APK 后运行 `bazel run --config=local //tests/device -- instrument --serial <序列号> com.github.asl.rosetta.DashboardLaunchTest`。通过网页桥打开未连接的显示页，验证返回后同一 Activity 重新附着原 WebView；另两个用例通过 `chrome://kill` 检验渲染进程退出后的路由恢复、再次失败时的错误卡和重试。 |
| Rust 设备测试 | [tests/hosted](../../tests/hosted/README.md) |
| Go 设备测试 | `bazel run //tests/device -- go --serial <设备> [--run REGEX] [--root]`：大部分包依赖 linux/android 的 gVisor 代码，交叉编译后在设备上运行；boot/decorfs 包里创建宿主特殊节点的测试需要 userdebug 设备与 `--root` |
| 执行级探针 | DBT 热路径改动必须有能逐条检查翻译结果并实际执行的探针，只看反汇编不够 |
| ARM64 baseline | 固定 release 的全部 gVisor 原版目标，见[上游测试接入](upstream-tests.md)与 [tests/upstream](../../tests/upstream/README.md) |
| x64 | Box64 官方测试集，见 [Box64 官方测试](x64-validation.md) |
| 性能 | 分层测量，见[测量方法](performance.md) |
| 图形堆栈基准与回归门禁 | `bazel run --config=local //tests/device -- graphics --serial <序列号>`（原生与容器同源 9 项回归门禁与微探针，输出 JSONL 至 `tests/build/reports/`）、`graphics-compare <基线.jsonl> <候选.jsonl>` 及 `gpubench --serial <序列号> --mask <CPU 掩码> --suite gfxbench4|gfxbench5|vkmark|all`（开源 GFXBench 4.0 GLES 3.0/3.1、GFXBench 5.0 Aztec Ruins ES 3.2/Vulkan 与 `vkmark` Vulkan 双端原生对照） |
| 网络子系统基准 | `bazel run --config=local //tests/device -- netbench --serial <序列号> [--paths all|LIST] [--duration 5] [--rounds 1]`（预编译 ARM64 `iperf3` + `netperf` 覆盖原生 `lo`、容器 `lo`、`host` 直通、`sandbox`、`bridge`、容器间与 `-p` 发布端口 7 条路径及分进程 CPU 占比，见 [tests/bench/net](../../tests/bench/net/README.md)） |

### Guest 音频播放

使用 Debian glibc 的 arm64 或 x86-64 rootfs，安装 `pactl`、`pacat`、`paplay`、`aplay` 和发行版 ALSA Pulse 插件，并提供 `/tone.wav`。以下用例以 UID 1000 运行，使用明确允许宿主 Unix socket 的测试 OCI 配置，显式传入只读 bind 和 `PULSE_SERVER`，检查 APK 内的模板和实际播放。

```sh
bazel run //tests/device -- runsc --serial "$DEVICE_SERIAL" --rootfs "$ANDROID_ROOTFS" --run '^TestGuestPulsePlayback$'
```

### 宿主 runsc 集成测试

先安装同次构建的 debug APK 与测试 APK，并在 App 数据目录准备包含 `/bin/busybox` 的 ARM64 rootfs。非 root 的 guest 用户也必须能进入根目录和 `/bin`、执行 BusyBox；可使用上游测试准备的 `files/upstream-rootfs-arm64`。以下命令从仓库根目录运行；`DEVICE_SERIAL` 为设备序列号，`ANDROID_ROOTFS` 为该 rootfs 的 Android 绝对路径：

```bash
bazel run //tests/device -- runsc --serial "$DEVICE_SERIAL" --rootfs "$ANDROID_ROOTFS"
```

可用 `--run` 选取定点用例，例如 `--run ^TestAndroidLifecycle$/short_init_retains_exit`。

`DevToolsBindingTest` 是独立自包含的 instrumentation 测试，可直接通过 `bazel run --config=local //tests/device -- instrument --serial "$DEVICE_SERIAL" com.github.asl.rosetta.DevToolsBindingTest` 运行；`RunscWaitTest` 由宿主驱动启动，直接运行会因缺少驱动参数而跳过。测试用的宿主 CLI 由 `//devtools/python/cli:devtools` 构建，宿主环回/解析测试由 `//devtools/python/cli:devtools-tests` 提供（含在 `bazel test //devtools/python/cli/...`）；`tests/devtools/` 下的设备端黑盒回归以 `devtools --device` 前缀调用 `runsc`，执行前须结束其他容器任务（部分用例会主动终止自己的容器与 Boss）：

| 用例（`tests/devtools/`） | 覆盖范围 |
|---|---|
| `TestAndroidWait` | 保留容器的退出码、JSON 转义、无 bundle 状态、并发等待、取消与 Sentry 进程死亡 |
| `TestAndroidProvider` | Boss 进程死亡时同进程 `DevToolsProvider` 会话立即中断、`run` 与 `wait` 均报错退出 |
| `TestAndroidPS` | shell/fork 父子进程 PID 对照 `$$`/`$!`、UID/PPID/PGID/无 TTY、暂停/恢复查询及删除后报错 |
| `TestAndroidExecDefaults` | exec 继承非默认 OCI process、不擅自注入 PATH，`--cwd` 与重复 `--env` 仅作用于当次调用 |
| `TestAndroidMetricServer` | 真实宿主机 HTTP 服务，Prometheus 文本解析合并运行/暂停容器同名指标、前缀/过滤与停止容器剔除 |
| `TestAndroidSandboxExec` | 从上游 textproto 启动分离容器，核对 Android bind、guest tmpfs、选择性宿主环境及容器 ID 供 `exec`/`wait` |
| `TestAndroidTrace` | ARM64 `write` 事件会话、无读者填充丢弃计数（`trace list`）、宿主机解码原始事件与删除会话后正常 EOF |
| `TestAndroidLifecycle` | create/start 分步、重复命令、`run --detach`、stdin EOF 与大块输出、Boss 死亡后分离容器继续写出、短 init 退出后 `state/list`、启动失败清理、Employee PID/暂停标记与已删宿主配置的 annotations 保留 |
| `TestAndroidRestore` | 前台/分离容器保存与双模式恢复：保留 tmpfs、从原执行位置继续、stdio 类型/EOF/超管容量 stdout/stderr、退出码、删除语义与缺失镜像清理 |
| `TestGuestPulsePlayback` | UID 1000 客体 PulseAudio/ALSA 播放验证（见上节[Guest 音频播放](#guest-音频播放)） |

### Employee 与空闲 stub

[ExecutorPressureTest](../../app/base/src/androidTest/kotlin/com/github/asl/rosetta/ExecutorPressureTest.kt) 验证并发 exec 下的原 Employee ID/Binder 复用、组件槽位压力触发 `EmployeeControl.trim` 退役空闲 executor（保留活跃容器继续运行、暂停/恢复）以及容器删除后原 Binder 全部死亡。当前空闲池上限为自适应 `ceil(peak / 2)`（下限 1、上限 8，见[空闲 executor 复用](../subsystems/process/lifecycle.md#空闲-executor-复用池)）；压力测试的断言基数需与当前上限保持同步。预留压力不等同于同时运行组件池上限数量的进程。改动空闲复用时，分别测量首次出生、池命中、unmap/失效与回收阶段，验证同 PC 新代码、旧映射/FD 不可用、停止无残留，并复验 wait/sigstop。

工种框架的验收：新增不使用 DB 的测试 Trade 及其 Factory 后即可发现、启动、停止、恢复；另验证使用 Context/业务 DB 的工种、公开嵌套 Factory、重复 ID、参数错配、并发初始化、工种不共享、枚举不装 native、取消/关闭、release SPI 打包与冷启动成本。

### DBT 缓存

shim 的库测试 `runtime::cache::` 在设备上验证持久缓存的跨实例可见、半个索引项的截断、两代轮换与上一代命中的前移、坏包按未命中处理，以及目录被清空后由下一个写者重建：`bazel run --config=local //tests/device -- shim --serial SERIAL --no-emission -- runtime::cache::`。[ExecutorPressureTest](../../app/base/src/androidTest/kotlin/com/github/asl/rosetta/ExecutorPressureTest.kt) 经正常 Employee 执行路径写入持久包，并验证删除容器后包仍在、平台清空 `code_cache` 后运行中的容器继续执行且新容器重新发布。运行 App 测试前按上游测试脚本准备 ARM64 rootfs。

## 工具说明

| 工具 | 内容 |
|---|---|
| [tests/hosted](../../tests/hosted/README.md) | shim 的库测试与设备测试；[hosted-tests](../../tests/hosted/hosted-tests/README.md)、[queue-tests](../../tests/hosted/queue-tests/README.md)、[syscall-tests](../../tests/hosted/syscall-tests/README.md) |
| [tests/upstream](../../tests/upstream/README.md) | gVisor 原版 syscall 测试 runner |
| `tests/graphics` | 图形堆栈端到端 9 项回归门禁与微探针（48 上下文容量、跨组 EGLImage/GBM、并发 pipe 尾延迟、压缩纹理、MobileGlues、持久映射缓冲、DRM `XRGB8888`/`ABGR8888` Tier 1 直扫审计与 `EGL mtrack` 泄漏） |
| `tests/bench/gpu` | 公开 GPU 基准：开源 Kishonti GFXBench 4.0（5 项官方 1920×1080 离屏 GLES 3.0/3.1，ETC2）、GFXBench 5.0（4 项官方 Aztec Ruins 1080p/1440p 离屏 ES 3.2 + Headless Vulkan，ASTC）与 `vkmark`（Vulkan + 离屏 WSI 插件）双端（Android 原生 + Linux 容器）全 Bazel 构建目标与资产归档 |
| [tests/bench/cpu](../../tests/bench/cpu/README.md) | 公开 CPU 基准（CoreMark、SciMark2、7-Zip、SQLite speedtest1）的四路对照 |
| [tests/bench/net](../../tests/bench/net/README.md) | 公开网络基准（预编译 ARM64 `iperf3 3.20` + `netperf 2.7.0`）的 7 路径吞吐、延迟、建连与分进程 CPU 对照 |
| [tests/ntsync](../../tests/ntsync/README.md) | ntsync 官方 selftests 与契约测试 |
