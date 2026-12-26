# 测试

[文档目录](../README.md) · [构建](../development/building.md) · [验收契约](validation.md) · [测量方法](performance.md)

按改动影响选择定点测试，再用完整验收检查回退。验收范围见[验收契约](validation.md)，实测记录见[验收结果](../results/acceptance.md)。

```mermaid
flowchart TB
    C["1. 确认改动影响范围"] --> Q["2. 统一静态质量门与宿主测试"]
    Q --> T["3. 对应子系统设备定点测试"]
    T --> A["4. 同一安装产物的完整基线验收"]
    A --> P["5. 涉及热路径时真机复测分层性能"]
```

命令中的设备序列号与 CPU 掩码须显式指定；设备实验串行执行，不同时运行 baseline 或其他 CPU 压力程序。术语含义见[术语表](../guide/glossary.md)。

## 设备规则

- 运行容器或 baseline 期间不安装 APK：包管理器会重启应用并终止全部容器。
- 安装后执行一次 dexopt（`cmd package compile -m speed -f com.github.asl.rosetta`），说明见[构建](../development/building.md#常用命令)。
- 版本升级按空数据部署；需要保留安装状态的定点实验应单独记录清数据与安装方式，不作为升级兼容验证。
- 运行测试前先打开已安装 App 的主界面并保持前台：部分真机 ROM 在 instrumentation 结束或覆盖安装后会拒绝 shell 从后台启动前台服务或使后台线程停滞。不修改系统电源或后台策略，停滞与超时如实保留。
- 模拟器只用于验证正确性；性能结论必须在真机得出，条件见[测量方法](performance.md#条件)。
- 运行前检查 `/data` 剩余空间，避免系统回收应用缓存；长期输入放在持久文件目录。

## 测试层次

| 层次 | 入口与覆盖范围 |
|---|---|
| 静态检查与宿主单测 | `bazel test --build_tests_only //...`，见[质量检查](../development/quality.md)。 |
| QEMU user-mode ARM64 测试 | Linux x86_64 / RBE 下随 `bazel test //...` 自动运行 5 组 `qemu_aarch64_test` 与推理 rootfs 冒烟（预编译静态 `qemu-aarch64`），目标清单见表下说明。 |
| 设备测试总控 | `bazel run --config=local //tests/device -- COMMAND [flags]`（不带参数列出全部子命令），报告输出至 `tests/build/reports/`。 |
| Android 仪表盘与首页 | `//tests/device -- instrument --serial <序列号> com.github.asl.rosetta.DashboardLaunchTest`：验证显示页跳转后返回原 Activity 复用 WebView，及 `chrome://kill` 后的渲染进程恢复与重试。 |
| Rust 执行端与设备单测 | `shim`、`hosted`、`queue`、`syscall`、`execution`、`floating`、`wine-probe`，详见 [tests/hosted](../../tests/hosted/README.md) 与 [Box64 / Wine 测试](x64-validation.md)。 |
| Go 设备单测 | `//tests/device -- go --serial <序列号> [--run REGEX] [--root]`：在设备运行依赖 Android/Linux 的 Go 包测试；`boot`/`decorfs` 创建宿主特殊节点用例需 userdebug 设备加 `--root`。 |
| 执行级探针 | DBT 热路径改动须提供逐条校验翻译结果并实际执行的探针，不只看反汇编。 |
| ARM64 baseline | `//tests/device -- upstream --serial <序列号>`，固定 release 全部原版 gVisor syscall 目标，见[上游测试接入](upstream-tests.md)。 |
| x86 / x64 与 Wine | `//tests/device -- box64 --arch all --serial <序列号>`、`wine-probe` 与 `wine`（参考 Wine 11 容器 E2E），见 [x64 与 Wine 验证](x64-validation.md)。 |
| NT 同步设备 | `//tests/device -- ntsync --serial <序列号>`，运行官方 Linux `ntsync` selftests 与契约测试，见 [NT 同步设备测试](ntsync-validation.md)。 |
| 宿主加速推理 | `//tests/device -- inference --serial <序列号>`，运行原版 `tritonclient[grpc]` 原始载荷、`/dev/shm` 零拷贝、双容器隔离与生命周期压测。 |
| 图形堆栈与 GPU 基准 | `graphics`（原生与容器 9 项回归门禁）、`graphics-compare` 及 `gpubench --suite gfxbench4\|gfxbench5\|vkmark\|all`。 |
| 音频输出探针 | `//tests/device -- audio-oboe --serial <序列号>`（独立 Oboe 通路/欠载/延迟探测）与容器端 `TestGuestPulsePlayback`。 |
| CPU 与网络基准 | `cpubench`（CoreMark/SciMark2/7-Zip/SQLite 四路对照）与 `netbench`（`iperf3` + `netperf` 7 路径吞吐、延迟与 CPU 归因），见[性能测量方法](performance.md)。 |

QEMU user-mode ARM64 覆盖的 5 组 `qemu_aarch64_test` 为：`//contracts/abi/go/hosted:hosted_qemu_test`、`//runtime/sentry/go/pkg/sentry/boot:boot_qemu_test`、`//runtime/sentry/go/pkg/sentry/extensions/xta64:xta64_qemu_test`、`//runtime/executor/rust:shim_qemu_test` 与 `//tests/guest-erofs:guest_erofs_mount_qemu_test`（另含 `//tests/inference:rootfs_import_smoke_test`）。

### 宿主 runsc 集成测试

安装同次构建的 debug APK 与测试 APK，并在 App 数据目录准备含 `/bin/busybox` 的 ARM64 rootfs（非 root guest 须可访问 `/` 与 `/bin`，可复用上游测试的 `files/upstream-rootfs-arm64`）：

```sh
bazel run --config=local //tests/device -- runsc --serial "$DEVICE_SERIAL" --rootfs "$ANDROID_ROOTFS"
# 定点用例示例
bazel run --config=local //tests/device -- runsc --serial "$DEVICE_SERIAL" --rootfs "$ANDROID_ROOTFS" --run '^TestAndroidLifecycle$/short_init_retains_exit'
```

`DevToolsBindingTest` 为独立 instrumentation 测试，可直接通过 `//tests/device -- instrument --serial "$DEVICE_SERIAL" com.github.asl.rosetta.DevToolsBindingTest` 运行；`RunscWaitTest` 由宿主驱动拉起。执行 `tests/devtools/` 回归前须结束其他容器任务（部分用例会主动终止容器与 Supervisor）：

| 用例（`tests/devtools/`） | 覆盖范围 |
|---|---|
| `TestAndroidWait` | 退出码保留、JSON 转义、无 bundle 状态、并发等待、取消与 Sentry 死亡 |
| `TestAndroidProvider` | Supervisor 死亡时 `DevToolsProvider` 会话立即中断，`run` 与 `wait` 均报错退出 |
| `TestAndroidPS` | 父子 PID 对照 `$$`/`$!`、UID/PPID/PGID/无 TTY、暂停/恢复查询与删除后报错 |
| `TestAndroidExecDefaults` | exec 继承非默认 OCI process、不注入 PATH，`--cwd` 与 `--env` 仅作用于当次调用 |
| `TestAndroidMetricServer` | 宿主机 HTTP 服务合并运行/暂停容器同名 Prometheus 指标、前缀过滤与停止容器剔除 |
| `TestAndroidSandboxExec` | 从 textproto 启动分离容器，核对 bind、tmpfs、选择性宿主环境及 `exec`/`wait` |
| `TestAndroidTrace` | ARM64 `write` 事件会话、丢弃计数、宿主机解码与删除会话后正常 EOF |
| `TestAndroidLifecycle` | create/start 分步、`run --detach`、stdin EOF 与大输出、Supervisor 死亡后分离容器续写、短 init 退出与 annotations 保留 |
| `TestAndroidRestore` | 前台/分离容器保存与双模式恢复：tmpfs 保留、断点续跑、stdio/退出码与缺失镜像清理 |
| `TestGuestPulsePlayback` | 需含 `pactl`/`pacat`/`paplay`/`aplay`、ALSA Pulse 插件与 `/tone.wav` 的 Debian glibc rootfs；以 UID 1000 显式传入只读 bind 与 `PULSE_SERVER`，核对 APK 模板与真实播放 |

### Employee 与空闲 stub

- [ExecutorPressureTest](../../app/base/src/androidTest/kotlin/com/github/asl/rosetta/ExecutorPressureTest.kt) 覆盖并发 exec 下的原 Employee ID/Binder 复用、槽位压力触发 `EmployeeControl.trim` 退役空闲 executor 及容器删除后 Binder 死亡；断言基数须与自适应空闲池上限 `ceil(peak / 2)`（下限 1、上限 8，见[空闲 executor 复用池](../subsystems/process/lifecycle.md#空闲-executor-复用池)）一致。
- 改动空闲复用时须分别测量首次出生、池命中、unmap/失效与回收阶段，验证同 PC 新代码、旧映射/FD 不可用、停止无残留并复验 `wait`/`sigstop`。
- 角色框架验证涵盖无 DB 测试 Role/Factory 自动发现与生命周期、Context/业务 DB 角色、重复 ID、参数错配、并发初始化、不共享、枚举不装 native、release SPI 打包与冷启动成本。

### DBT 缓存

- 设备库测试：`bazel run --config=local //tests/device -- shim --serial <序列号> --no-emission -- runtime::cache::`，覆盖跨实例可见、半索引截断、两代轮换与命中前移、坏包按未命中处理及目录清空重建。
- 完整 APK 路径由 `ExecutorPressureTest` 覆盖：验证正常 Employee 写入持久包、删除容器后包保留，以及清空 `code_cache` 后运行中容器继续执行且新容器重新发布。

## 工具说明

| 套件目录 | 职责 |
|---|---|
| `tests/device` | 设备测试与基准编排 CLI（`bazel run //tests/device -- --help`） |
| [tests/hosted](../../tests/hosted/README.md) | shim 库测试与设备互通测试（[hosted-tests](../../tests/hosted/hosted-tests/README.md)、[queue-tests](../../tests/hosted/queue-tests/README.md)、[syscall-tests](../../tests/hosted/syscall-tests/README.md)） |
| [tests/upstream](../../tests/upstream/README.md) | gVisor 原版 syscall 测试构建、策略导出与对比工具 |
| `tests/devtools` | 宿主机 `devtools` CLI 与 Android `DevToolsProvider` 黑盒回归 |
| `tests/graphics` | 图形堆栈 9 项回归门禁与微探针（48 上下文、跨组 EGLImage/GBM、压缩纹理、MobileGlues、持久映射、KMS Tier 1 直扫与 `EGL mtrack` 泄漏） |
| `tests/desktop` | Phosh、Plasma Mobile 等原生 Linux 桌面容器参考镜像与验收夹具 |
| `tests/inference` | 宿主加速推理 KServe v2 / Triton 客体测试 rootfs、QEMU 导入冒烟与设备端端到端套件 |
| [tests/wine](../../tests/wine/README.md) | 原生 ARM64 Wine 11 参考容器镜像（Hangover 11.16 + Mono + Gecko + DXVK + VKD3D-Proton）与 `wine_stack_probe_{x64,x86}` 端到端自检 |
| `tests/ntsync` | Linux 官方 `ntsync` selftests 与补充契约/性能探针，见 [tests/ntsync](../../tests/ntsync/README.md) |
| `tests/interop`、`tests/guest-erofs` | Go Sentry 扩展 ↔ Rust 蓝牙/摄像头/TPM 宿主互操作测试；`core.erofs` 布局与 QEMU ARM64 挂载测试 |
| `tests/hilt`、`tests/split-smoke`、`tests/gobind` | Split Hilt 2.61 端到端单测、最小 Split APK/AAB 冒烟审计与 JVM ↔ Go JNA 集成测试 |
| `tests/bench/{cpu,gpu,net}` | 公开基准套件：[CPU（cpubench）](../../tests/bench/cpu/README.md)、GPU（GFXBench 4.0/5.0 与 `vkmark`）、[网络（netbench）](../../tests/bench/net/README.md) |
