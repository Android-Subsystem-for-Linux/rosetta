# 测试与工具索引

[文档目录](../README.md) · [构建](../development/building.md) · [质量检查](../development/quality.md) · [验收契约](validation.md) · [一致性套件](conformance.md) · [测量方法](performance.md)

**开发期间按改动影响范围运行静态质量门和对应的设备定点测试；合入前，必须用同一份安装产物跑完基线回归以及必要的性能复测。** 通过标准见[验收契约](validation.md)，外部上游套件执行规则见[一致性套件](conformance.md)，最新实测数据见[验收结果](../results/acceptance.md)。

```mermaid
flowchart TB
    C["1. 确认改动影响范围"] --> Q["2. 统一静态质量门与宿主测试"]
    Q --> T["3. 对应子系统设备定点测试"]
    T --> A["4. 同一安装产物的基线与兼容验收"]
    A --> P["5. 涉及热路径时真机分层性能复测"]
```

命令中的设备序列号（`--serial`）和 CPU 掩码（`--mask`）都必须显式指定。同一台设备上的实验必须串行跑，不能同时开其他压力负载，以免互相干扰结果。

## 设备规则

- **跑容器或 baseline 期间不要安装 APK**：Android 包管理器覆盖安装时会重启整个应用进程，直接杀掉所有正在运行的容器。
- **装包后先执行一次 dexopt**：运行 `cmd package compile -m speed -f com.github.asl.rosetta` 让系统预编译字节码，详见[构建指南](../development/building.md#常用命令)。
- **版本升级一律从空数据起步**：如需在某个定点实验里保留既有安装状态，必须单独注明清数据和安装方式，不能把它当成升级兼容结论。
- **测试前先打开已安装 App 的主界面并保持前台**：部分真机 ROM 在 instrumentation 结束或覆盖安装后，会拒绝 adb shell 从后台拉起前台服务，或者直接冻结后台线程。测试期间不要修改系统电源策略，遇到停滞或超时必须如实保留。
- **模拟器只用于验证正确性**：任何性能结论都必须在真机上测量，具体条件见[测量方法](performance.md#条件)。
- **运行前检查 `/data` 剩余空间**：空间告急时系统会自动回收应用缓存；需要长期使用的测试输入应放在持久文件目录。

## 测试层次

| 层次 | 入口与覆盖范围 |
|---|---|
| 静态检查与宿主单测 | `bazel test --build_tests_only //...`，完整门禁与审计清单见[质量检查](../development/quality.md) |
| QEMU user-mode ARM64 | 在 Linux x86_64 或 RBE 上随 `bazel test //...` 自动运行 5 组 `qemu_aarch64_test`（`hosted`、`boot`、`xta64`、`shim`、`guest-erofs`）以及 `//tests/inference:rootfs_import_smoke_test` |
| 设备测试总控 | `bazel run --config=local //tests/device -- COMMAND [flags]`（不带参数可列出全部子命令），报告统一写入 `tests/build/reports/` |
| Android 仪表盘、基础框架与 `gobind` | `//tests/device -- instrument --serial <序列号> <测试类>`（打包于 `//app:rosetta_android_test`）：验证 WebView 复用与渲染恢复（`DashboardLaunchTest`），以及真实 ART + `QueuedWork.queue` 下的单向 JNA 与 `OwnedNativeBuffer` 零拷贝（`buildtools.gobind.tests.GobindJnaIntegrationTest` / `GobindOwnedIntegrationTest`） |
| 执行端（Rust）与 Hosted 单测 | `shim`、`hosted`、`queue`、`syscall`、`execution`、`floating`、`wine-probe`，详见 [tests/hosted](../../tests/hosted/README.md) |
| 设备端 Go 单测 | `//tests/device -- go --serial <序列号> [--run REGEX] [--root]`：在设备上跑依赖 Android/Linux 环境的 Go 单测；`boot` 与 `decorfs` 涉及特殊节点创建时，需在 userdebug 设备上加 `--root` |
| 执行级探针 | 只要改动 DBT（动态二进制翻译）热路径，就必须提供能实际执行并逐条核对翻译结果的探针，不能只看反汇编 |
| ARM64 gVisor 基线 | `//tests/device -- upstream --serial <序列号>`，详见[gVisor 上游测试](conformance.md#gvisor-上游系统调用测试) |
| x86 / x64 与 Wine | `//tests/device -- box64 --arch all`、`wine-probe` 与 `wine`（Wine 11 容器 E2E），详见[Box64 与 Wine 验证](conformance.md#box64-官方测试集与-wine-验证) |
| NT 同步设备 | `//tests/device -- ntsync --serial <序列号>`，详见[Linux ntsync 设备测试](conformance.md#linux-ntsync-设备测试) |
| 宿主加速推理 | `//tests/device -- inference --serial <序列号>`：验证原版 `tritonclient[grpc]`、`/dev/shm` 零拷贝、双容器隔离与生命周期压测 |
| 图形堆栈与 GPU 基准 | `graphics`（原生与容器 9 项回归门禁）、`graphics-compare` 以及 `gpubench --suite gfxbench4\|gfxbench5\|vkmark\|all` |
| 音频输出探针 | `//tests/device -- audio-oboe --serial <序列号>`（独立探测 Oboe 输出通路、欠载与延迟）以及容器端 `TestGuestPulsePlayback` |
| CPU 与网络基准 | `cpubench`（CoreMark / SciMark2 / 7-Zip / SQLite 四路对照）与 `netbench`（`iperf3` + `netperf` 7 条网络路径的吞吐、延迟与 CPU 归因），见[测量方法](performance.md) |

### 宿主 runsc 集成测试

先安装同一次构建的 debug APK 和测试 APK，并在 App 数据目录准备好包含 `/bin/busybox` 的 ARM64 rootfs（非 root 客体必须能访问 `/` 和 `/bin`，可直接复用 `files/upstream-rootfs-arm64`）。运行前先结束设备上的其他容器任务，因为部分用例会主动杀掉容器和 Supervisor 来验证容错：

```sh
bazel run --config=local //tests/device -- runsc --serial "$DEVICE_SERIAL" --rootfs "$ANDROID_ROOTFS"
# 定点用例示例
bazel run --config=local //tests/device -- runsc --serial "$DEVICE_SERIAL" --rootfs "$ANDROID_ROOTFS" --run '^TestAndroidLifecycle$/short_init_retains_exit'
```

`DevToolsBindingTest` 可通过 `//tests/device -- instrument --serial "$DEVICE_SERIAL" com.github.asl.rosetta.DevToolsBindingTest` 单独运行；`RunscWaitTest` 则由宿主机驱动自动拉起。`tests/devtools/` 下的黑盒回归覆盖如下：

| 用例 | 覆盖范围 |
|---|---|
| `TestAndroidWait` / `TestAndroidProvider` | 退出码保留、并发等待与取消、Supervisor 死亡时 Provider 立即中断 |
| `TestAndroidPS` / `TestAndroidExecDefaults` | PID/UID/PPID/PGID 与暂停状态查询；`exec` 继承非默认 OCI process 配置，以及 `--cwd`/`--env` 作用域 |
| `TestAndroidMetricServer` / `TestAndroidTrace` | Prometheus 指标合并与容器停止后剔除；ARM64 `write` 事件追踪会话、解码与 EOF |
| `TestAndroidSandboxExec` / `TestAndroidLifecycle` | 分离容器、`create`/`start` 分步启动、`run --detach`，以及 Supervisor 死亡后分离容器继续写入并保留 annotations |
| `TestAndroidRestore` | 前台与分离容器的保存和双模式恢复：tmpfs 内容保留、断点续跑、stdio 与退出码还原，以及镜像缺失时的清理 |
| `TestGuestPulsePlayback` | Debian glibc rootfs 以 UID 1000 显式传入 `PULSE_SERVER`，验证 APK 模板与真实音频播放 |

### Employee 与空闲 stub

- [ExecutorPressureTest](../../app/base/src/androidTest/kotlin/com/github/asl/rosetta/ExecutorPressureTest.kt) 覆盖高并发 `exec` 下复用原 Employee ID 和 Binder、槽位紧张时触发 `EmployeeControl.trim` 退役空闲 executor，以及容器删除后 Binder 确认死亡。断言基数对齐自适应空闲池上限 `ceil(peak / 2)`（范围 1–8，见[空闲 executor 复用池](../subsystems/process/lifecycle.md#空闲-executor-复用池)）。
- 只要改动空闲复用逻辑，就必须分别测量首次冷启动、命中复用池、unmap 与失效、回收四个阶段的耗时；同时确认同一 PC 写新代码后行为正确、旧映射和旧 FD 已不可访问、停止后无进程残留，并复测 `wait` 和 `sigstop`。
- 进程框架单测覆盖无 DB 的 `EmployeeType`/`EmployeeFactory` 自动发现、重复 ID 报错、参数错配、并发初始化、枚举 `EmployeeType` 时不提前加载 native 库，以及 release SPI 打包。

### DBT 缓存

- **设备库测试**：运行 `bazel run --config=local //tests/device -- shim --serial <序列号> --no-emission -- runtime::cache::`，验证跨实例可见、半索引截断恢复、两代轮换与命中前移、坏包自动退回以及目录清空后重建。
- **完整 APK 链路**：由 `ExecutorPressureTest` 覆盖，验证持久缓存包写入、容器删除后缓存保留，以及清空 `code_cache` 后运行中的容器不受影响、新启动的容器自动重新发布缓存。

## 测试套件目录

| 套件目录 | 职责 |
|---|---|
| `tests/device` | 设备测试与基准编排 CLI（`bazel run --config=local //tests/device -- --help`） |
| [tests/hosted](../../tests/hosted/README.md) | shim 库测试与设备互通测试（[hosted-tests](../../tests/hosted/hosted-tests/README.md)、[queue-tests](../../tests/hosted/queue-tests/README.md)、[syscall-tests](../../tests/hosted/syscall-tests/README.md)） |
| [tests/upstream](../../tests/upstream/README.md) | gVisor 原版 syscall 测试构建、策略导出与对比工具 |
| `tests/devtools` | 宿主机 `devtools` CLI 与 Android `DevToolsProvider` 黑盒回归 |
| `tests/graphics` | 图形堆栈 9 项回归门禁与微探针（48 上下文、跨组 EGLImage/GBM、压缩纹理、MobileGlues、持久映射、KMS 直扫与 `EGL mtrack` 泄漏检查） |
| [tests/images](../../tests/images/README.md) | 按 `desktop/`（Phosh、Plasma Mobile）、`compat/`（ARM64 Wine 11）与 `apps/`（DeepSeek Harness `dsh`）分层的测试与参考容器镜像 |
| `tests/inference` | KServe v2 / Triton 客体测试 rootfs、QEMU 导入冒烟与设备端端到端套件 |
| `tests/wine` | 原生 ARM64 Wine 11 `wine_stack_probe_{x64,x86}` Win32 端到端探针（对应容器镜像见 [tests/images/compat/wine](../../tests/images/compat/wine/README.md)） |
| [tests/ntsync](../../tests/ntsync/README.md) | Linux 官方 `ntsync` selftests 以及补充契约和性能探针 |
| `tests/interop` · `tests/guest-erofs` | Go 侧 Sentry 与 Rust 扩展的互操作测试；`core.erofs` 布局校验与 QEMU ARM64 挂载测试 |
| `tests/hilt` · `tests/split-smoke` · `tests/gobind` | Split Hilt 2.61 单测、最小 Split APK/AAB 冒烟审计，以及打包进 `rosetta-androidTest.apk` 的 Android ART ↔ Go 单向 JNA 与 `OwnedNativeBuffer` 零拷贝 instrumentation 测试 |
| `tests/bench/{cpu,gpu,net}` | 公开基准套件：[CPU（cpubench）](../../tests/bench/cpu/README.md)、GPU（GFXBench 4.0/5.0 与 `vkmark`）、[网络（netbench）](../../tests/bench/net/README.md) |
