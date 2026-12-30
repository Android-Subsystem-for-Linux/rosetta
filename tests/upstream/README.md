# ARM64 gVisor 系统调用基线（`upstream`）

本套件用于构建并运行未修改的 gVisor 上游系统调用测试集，是 ARM64 核心兼容基线。执行规则、分片时限与 x64 诊断口径见[gVisor 上游系统调用测试](../../docs/testing/conformance.md#gvisor-上游系统调用测试)，设备准备规则见[测试索引](../../docs/testing/overview.md#设备规则)，最新实测见[验收结果](../../docs/results/acceptance.md)。

```sh
# 1. 构建并全新安装同提交产物 + dexopt
bazel build //app:rosetta_debug //app:rosetta_android_test
adb -s <设备> uninstall com.github.asl.rosetta.test; adb -s <设备> uninstall com.github.asl.rosetta
adb -s <设备> install bazel-bin/app/outputs/apk/debug/rosetta-debug.apk
adb -s <设备> install bazel-bin/app/outputs/apk/androidTest/debug/rosetta-androidTest.apk
adb -s <设备> shell cmd package compile -m speed -f com.github.asl.rosetta

# 2. 运行全量基线、单目标复验与三层零回退对比
bazel run --config=rbe_run //tests/device -- upstream --serial <设备> --supplemental-timeout 900
bazel run --config=rbe_run //tests/device -- upstream --serial <设备> --report <本轮>/single-runs/sigstop_test sigstop_test
bazel run --config=rbe_run //tests/device -- upstream-compare --reference-run <参考轮>/summary.json <本轮>/summary.json

# 3. 可选：预热测试包 / x64 主动诊断 / 全部 8 个独立硬件探针（非 GTest，不计入 baseline）
bazel build //tests/upstream:bundle_{arm64,x86_64}
bazel run --config=rbe_run //tests/device -- upstream --serial <设备> --arch x86_64 --supplemental-timeout 900
bazel run --config=rbe_run //tests/device -- upstream --serial <设备> --probe \
  exclusive_linear_test exclusive_branch_test x18_guest_test x18_memory_guest_test \
  ld2_post_guest_test cache_maintenance_guest_test literal_guest_test jit_coherence_guest_test
```

## 必填约束与防误用

- **`--supplemental-timeout 900` 必须显式填写**（不填会直接拒绝启动）：这个超时只给 5 个缺少上游声明的补充诊断 ELF 用，绝不会覆盖其余上游目标的原版预算。
- **`--report <目录>` 必须指向新目录**：已经冻结的报告目录不允许覆盖，防止误毁验收证据。
- **不要拿 `--filter` 结果冒充完整通过**：传入 `--filter` 时，过滤条件会被写入结果摘要，不能充当完整目标验收通过。
- **8 个 `--probe` 独立探针不计入 baseline**：它们专门检查独占指令线性/分支、`x18` 寄存器与访存、`ld2` 后增量、缓存维护、字面量与 JIT 一致性，不属于 GTest 套件，也不算作 baseline 成绩。
