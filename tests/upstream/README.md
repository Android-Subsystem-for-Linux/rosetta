# ARM64 gVisor 系统调用基线（`upstream`）

执行协议、分片时限与 x64 诊断口径见[gVisor 上游系统调用测试](../../docs/testing/conformance.md#gvisor-上游系统调用测试)，设备规则见[测试索引](../../docs/testing/overview.md#设备规则)，最新结果见[验收结果](../../docs/results/acceptance.md)。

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

# 3. 可选：预热测试包 / x64 主动诊断 / 独立硬件探针
bazel build //tests/upstream:bundle_{arm64,x86_64}
bazel run --config=rbe_run //tests/device -- upstream --serial <设备> --arch x86_64 --supplemental-timeout 900
bazel run --config=rbe_run //tests/device -- upstream --serial <设备> --probe exclusive_linear_test x18_guest_test jit_coherence_guest_test
```
