# arm64 系统调用基线

使用 gVisor `release-20261214.0`（`f1cf95c55505de6f1f4b4d6601f49f00c580a153`，由 `MODULE.bazel` 引入的 `bazel/overlays/remote_deps.MODULE.bazel` 中的 `gvisor_upstream.tests` 固定，与 `3rdparty/gvisor` 同一 release）的原版 syscall ELF，由 `//tests/upstream:bundle_{arm64,x86_64}` 与 `//tests/upstream:policy_json` 经 Bazel（支持本地或 BuildBuddy RBE，不依赖 Docker）声明式交叉编译并导出执行策略。验收环境为 API36（4 KiB 与 16 KiB 宿主页内核）、Jobs2；超时、分片、隔离目标与单跑复验口径统一见[gVisor 上游系统调用测试](../../docs/testing/conformance.md#gvisor-上游系统调用测试)。

这套 baseline 用于 **ARM64 验收**。保留 `--arch x86_64` 主动诊断能力，但 x64 的结果不纳入默认验收或自动队列；x64 验收使用 [Box64 官方测试集与 Wine 验证](../../docs/testing/conformance.md#box64-官方测试集与-wine-验证)。设备规则（清数据、安装时机、前台条件）见[测试总览](../../docs/testing/overview.md#设备规则)。

## 快速命令

```sh
bazel build //app:rosetta_debug //app:rosetta_android_test
adb -s <设备> uninstall com.github.asl.rosetta.test
adb -s <设备> uninstall com.github.asl.rosetta
adb -s <设备> install bazel-bin/app/outputs/apk/debug/rosetta-debug.apk
adb -s <设备> install bazel-bin/app/outputs/apk/androidTest/debug/rosetta-androidTest.apk
adb -s <设备> shell cmd package compile -m speed -f com.github.asl.rosetta
# upstream 会按需经 Bazel 构建 //tests/upstream 下的原版测试件、aux、运行库与 policy.json（开启 RBE 时推荐 --config=rbe_run）
bazel run --config=rbe_run //tests/device -- upstream --serial <设备> --supplemental-timeout 900
# 需要复验时，单独运行一个完整目标（仅构建对应单个目标与运行库）并把原始结果放入本轮目录
bazel run --config=rbe_run //tests/device -- upstream --serial <设备> --report <本轮>/single-runs/sigstop_test sigstop_test
bazel run --config=rbe_run //tests/device -- upstream-compare --reference-run <参考轮>/summary.json <本轮>/summary.json
```

## 常用子命令与参数

| 子命令 / 参数 | 作用与约束 |
|---|---|
| `bazel build //tests/upstream:bundle_{arm64,x86_64}` | 声明式预热全部 266 项原版测试件、辅助程序（`rseq`/`test_app` 等）、Debian 运行库与 `policy.json`（兼容 `--config=rbe`）；`upstream` 运行时也会按需自动触发 |
| `--supplemental-timeout 900` | 仅为缺少上游测试声明的补充诊断 ELF 设置超时预算，不覆盖上游目标；缺省时拒绝运行 |
| `--report <目录>` | 指定新的结果目录（缺省 `tests/build/reports/upstream-<时间>`）；已冻结目录不可覆盖 |
| 末尾 `<目标名...>` / `--filter` | 选择部分目标或定点过滤诊断；`--filter` 结果会记录过滤条件，不能冒充完整目标 |
| `upstream-compare --reference-run <参考>/summary.json <本轮>/summary.json` | 校验分片、时限、ELF/rootfs 指纹与 `single-runs/`，逐 target / shard / GTest body 检查零回退，并核对 `reference/pass-sets.json` 历史通过集合 |
| `--arch x86_64` | 切换 x64 主动诊断模式，见 [x64 诊断](../../docs/testing/conformance.md#x64-诊断) |

## 执行流程与产物

```mermaid
flowchart TB
    Input["部署原版 ELF · libs · aux 至 App 私有测试 rootfs"] --> Fixture["单次 instrumentation 阶段：执行 PTY · UDS · FIFO 与隔离目标"]
    Fixture --> Reclaim["回收全部测试夹具与容器并重开主界面"]
    Reclaim --> CLI["宿主机 devtools runsc 阶段：其余普通目标按 Jobs2 执行"]
    CLI --> Results["写出 freeze.json 与 summary.json · 保存逐子项日志与原始 OCI 输入"]
```

`devtools runsc` 运行在宿主机，经 adb content / 反向 gRPC 隧道接入设备（不推送设备版 `runsc`，详见 [DevTools CLI](../../docs/subsystems/devtools/overview.md)）。报告目录保存 `freeze.json`（绑定 APK / 测试 APK / 宿主 CLI SHA-256、ELF 指纹与 `dexopt` 状态）、`summary.json`、`bundles/`、`logs/<target>/` 与 `results/`。更多分片、夹具、隔离目标与超时细节见[gVisor 上游系统调用测试](../../docs/testing/conformance.md#gvisor-上游系统调用测试)、[内核装配](../../docs/subsystems/kernel/capabilities.md)与[统一验收契约](../../docs/testing/validation.md)。

## 独立探针

独占指令、x18、向量访存、字面量、缓存维护与 JIT 一致性的独立探针保留原入口，以 `--probe` 运行；它们不是 GTest，也不计入 baseline 成绩。上游模式没有枚举失败后的通过兜底。

```sh
bazel run --config=rbe_run //tests/device -- upstream --serial <设备> --probe exclusive_linear_test exclusive_branch_test x18_guest_test x18_memory_guest_test ld2_post_guest_test cache_maintenance_guest_test literal_guest_test jit_coherence_guest_test
```
