# ARM64 ntsync 测试

构建、设备运行、原版 Linux 测试的保留规则、性能口径和输入指纹见[NT 同步设备测试](../../docs/testing/ntsync-validation.md)。设备实现契约见[NT 同步设备](../../docs/subsystems/kernel/capabilities.md#nt-同步设备)。

`bazel run //tools/device -- ntsync-build` 校验固定 Linux 原文件并生成三个 guest ELF；`bazel run //tools/device -- ntsync -serial <设备>` 经既有 runsc 测试接入运行它们，核对完整 TAP 覆盖并保存原始结果。原测试件与性能探针不属于 gVisor syscall baseline。
