# NT 同步设备测试

[文档目录](../README.md) · [设备契约](../subsystems/kernel/capabilities.md#nt-同步设备) · [统一验收](validation.md) · [术语表](../guide/glossary.md)

**NT 同步设备使用三层测试：Go 状态与竞态单测、真实 guest ioctl 下的 Linux 官方 selftests，以及补充契约测试。** 官方测试保持原源码、参数、判定与 skip 行为，用于核对上游语义；契约测试核对本项目的对象、取消与关闭行为。这些专用测试不计入 gVisor syscall baseline。

```mermaid
flowchart TB
    S["固定 Linux 内核 ntsync selftests<br/>@linux_ntsync_selftests"] --> B["Bazel //tests/ntsync:all_bins<br/>交叉编译静态 ARM64 musl ELF"]
    C["本项目补充契约与性能探针"] --> B
    B --> R["经 devtools runsc 在容器内执行"]
    R --> V["核对 TAP 覆盖、退出码与原始结果"]
```

## 构建测试件

固定提交（`0fcb05b72344f40806cbe810de8872f1698bf053`）的 8 份 Linux 原文件由 `bazel/overlays/remote_deps.MODULE.bazel` 声明为 `@linux_ntsync_selftests`。`//tests/ntsync:all_bins` 通过 `//bazel/platforms:linux_arm64_musl` 直接交叉编译三个静态 ARM64 ELF（官方 `ntsync.c` 不额外添加优化参数，驱动与文档仅作核对输入不编入产品），无需宿主 Docker：

```sh
bazel build //tests/ntsync:all_bins
```

| 测试件 | 覆盖范围 |
|---|---|
| `linux_ntsync_test` | 官方信号量、互斥量、事件、any/all、alert、唤醒、竞争与参数检查 |
| `ntsync_contract_test` | 在途等待关闭 FD、信号中断与重启、输出故障后提交、REALTIME、重复 FD、跨进程传递与实例身份 |
| `ntsync_bench_test` | 10000 次无阻塞 wait/release 对与四线程共 8000 次互斥量获取的绝对耗时 |
| Go `extensions/ntsync` 测试 | pulse 不丢失、all 不部分获取、废弃状态、复制故障与并发取消 |
| Go `boot` 测试 | 实际 Kernel 装配后的 devtmpfs 节点、权限与独立 open |

## 运行

安装与设备规则见[设备规则](overview.md#设备规则)：

```sh
bazel build //app:rosetta_debug //app:rosetta_android_test
# 按统一验收说明部署；安装结束后固定 APK，不再改装。
adb -s <设备> shell cmd package compile -m speed -f com.github.asl.rosetta
bazel run --config=local //tests/device -- ntsync --serial <设备>
```

运行器以 upstream 独立探针模式复用现有 guest rootfs 与 runsc 接入，核对 TAP 输出是否完整覆盖原源码中的全部测试名（失败、缺失、重复、额外项与非零退出均判失败，skip 单列）。官方时间命名空间测试依赖 `/proc/self/ns/time`，当前 gVisor 不提供该接口，因此保留原测试的 skip，不改源码。

结果默认写至 `tests/build/reports/ntsync-<时间>/`（可用 `--report` 指定），保存原始日志、逐项结果、OCI 输入及 APK/ELF 摘要；`ntsync-results.json` 记录原测试覆盖、skip 与性能探针原始数据。

Go 测试通过 `bazel run --config=local //tests/device -- go --serial <设备> --run <过滤>` 在设备上执行：`boot`/`decorfs` 集成测试需 userdebug 设备加 `--root`，扩展自身的状态测试不需要 root。Go 测试使用内存合成的微型 EROFS，不能替代安装 APK 后的进程内 `AssetSlices`（`lib/arm64-v8a/libasl.erofs.*.so` 直映）与 guest ioctl 验证。

## 性能读法

性能探针在 guest 内计时，每对 wait/release 耗时包含两次 guest ioctl、DBT/Sentry 切换、FD 查找、用户内存复制与同步逻辑，不是 Go 状态函数的单独成本；多线程结果另含线程创建与调度开销。

没有宿主原生 `/dev/ntsync` 的设备只报告当前绝对成本，不声称相对原生倍数或 Wine 游戏收益。

## 测试输入来源

- 8 份 Linux 原文件的提交与 SHA-256 锁定在 `bazel/overlays/remote_deps.MODULE.bazel`（`@linux_ntsync_selftests`）与 [MODULE.bazel.lock](../../MODULE.bazel.lock)。
- 单次运行输入由报告目录的 `freeze.json`、`staged-elf.json` 与 `ntsync-results.json`（含 `linux_source` 摘要清单）绑定。
- 原始 TAP 与补充测试日志保存在报告目录的 `logs/`；完整 baseline 维护见[上游测试接入](upstream-tests.md)。
