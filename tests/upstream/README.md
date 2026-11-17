# arm64 系统调用基线

使用 gVisor `release-20261109.0`（`a0e6be6fb5e03d8ebea13592f36a097c7e9a41b9`，与 `third_party/gvisor` 的上游基线同一 release）的原版 syscall ELF，共 259 个目标。Bazel 只构建测试件；Android 产品沿用 Gradle/Rust/Go。验收环境为 API36、4 KiB、Jobs2；超时与分片必须对齐同一 release 的上游声明，见[时限规则](../../docs/development/upstream-tests.md#超时口径)。执行器直接解析并核对上游目标配置；254 个声明目标按原分片时限验收，其余 5 个 ELF 完整保留为单列补充诊断。相对上一 release 新增 `cgroup2_transfer_test`、`overlay_test`、`proc_keys_test`，没有删除。

这套 baseline 用于 **ARM64 验收**。保留 `TEST_ARCH=x86_64` 主动诊断能力，但 x64 的结果不纳入默认验收或自动队列；x64 验收使用[Box64 官方测试集](../../docs/development/x64-validation.md)。

```sh
./gradlew :app:assembleDebug :app:assembleDebugAndroidTest
adb -s <设备> uninstall com.github.rosetta.app.test
adb -s <设备> uninstall com.github.rosetta.app
adb -s <设备> install app/build/outputs/apk/debug/app-debug.apk
adb -s <设备> install app/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk
adb -s <设备> shell cmd package compile -m speed -f com.github.rosetta.app
(cd core && go build -o ../tests/build/runsc ./cmd/runsc)
tests/upstream/fetch_build.sh
RUNSC_DEVICE=<设备> JOBS=2 SUPPLEMENTAL_TIMEOUT=900 tests/upstream/runner.sh
tests/upstream/compare.py <本轮>/summary.json --reference-run <参考轮>/summary.json
```

`SUPPLEMENTAL_TIMEOUT=900`仅给没有上游测试声明的5个ELF设置补充诊断预算，不覆盖任何上游目标。缺少该显式值时停止运行并报告来源缺口；完整名单与预算来源见[时限规则](../../docs/development/upstream-tests.md#超时口径)。

`compare.py`先核对两轮的实际分片、截止时间和固定 release 策略，并要求原 ELF 与 rootfs 输入指纹一致，再以 `--reference-run` 指定的上一轮完整结果为参考，逐 target、shard、GTest body 检查零回退。body 通过集合是 `completed-failed`，所以参考目标或 shard 已失败时，其中原先通过的 body 也不能回退；参考中已通过但本轮未计划执行的覆盖同样不通过。另按 `reference/pass-sets.json` 中的历史通过集合(原 231 项、冻结 240 项、250 项及上一冻结 252 项)检查目标，并要求至少 229 项通过；不满足时以非零退出。

runsc 是 Mac 本机程序，通过指定 serial 的 adb content/反向 gRPC 隧道接入 Android。runner 在本机保留 OCI bundle；测试 ELF、rootfs 和宿主 bind 源仍交付到设备。不推送或运行设备版 runsc。接口与启动逻辑见[CLI 接入](../../docs/ipc/runsc-grpc.md)。

设备规则（清数据、安装时机、前台条件）见[测试](../../docs/development/testing.md#设备规则)。

安装后的 dexopt 见[构建](../../docs/development/building.md#常用命令)；`freeze.json` 记录实际的 `dexopt` 状态。已有固定 ELF 时无需再次 `fetch_build.sh`。`TARGETS='mount_test cgroup_test'` 选择目标；`GTEST_FILTER` 仅用于定点诊断，结果记录过滤条件，不能冒充完整目标。`TEST_RESULT_DIR` 指向新的结果目录；缺省使用 `tests/build/upstream/arm64/runs/<时间>`，已冻结目录不能覆盖。

## 执行与覆盖

```mermaid
flowchart LR
    Input["原 ELF / libs / aux<br/>App 私有测试 rootfs"] --> Fixture["一次 instrumentation<br/>PTY / UDS / connector / FIFO"]
    Fixture --> Reclaim["回收夹具与容器"]
    Reclaim --> CLI["Mac runsc / Provider / AIDL<br/>其他目标 Jobs2"]
    CLI --> Results["freeze.json / summary.json<br/>逐子项输出与原 OCI 输入"]
```

原ELF在guest内枚举完整GTest索引。所有分片数量和one_sandbox均来自固定release；禁用body保留索引，按上游索引选取后才排除不执行项。同一分片的枚举、创建、全部子项和回收共用上游时限，排队的分片尚不计时。每个one_sandbox=False子项使用新Kernel，同分片顺序执行，最多两个分片并发。distribution保持单Kernel完整16项及原工作量，结果单列为补充诊断。

测试 APK 中的外部夹具处于真实 App UID/SELinux 域，PTY 副端经既有 stdin FD 导入。instrumentation 起止会让 AMS 终止包进程，因此外部阶段结束后才运行 CLI。宿主 ioctl/hardlink 拒绝保留原失败；原版 skip 保留；过滤零匹配、缺少子项、夹具失败和超时均不能记 PASS。

夹具阶段结束后，runner 先打开已安装 App 的主界面，再接入 CLI。部分真机 ROM 在 instrumentation 结束后拒绝 shell 从后台启动前台服务；打开界面恢复正常启动条件，不修改后台策略、APK 或 guest 工作量。准备发生在 CLI 目标计时开始前。

原 arm64 ELF 明确没有链接测试项时仍运行原入口，以 `empty_compiled_target` 单列原退出结果，不宣称 x86 能力。原程序在最后一个测试 body 主动成功退出的路径以启动记录和原退出码核对；其他子项必须有结束记录，断言失败不能覆盖为成功。stdout/stderr 分开保存。

`freeze.json` 绑定实际安装 APK/测试 APK、runsc、ELF 指纹及设备环境；`bundles/` 保存实际 OCI，`logs/<target>/` 保存枚举、逐次执行和覆盖集合，`results/` 保留逐目标 PASS/FAIL。成绩只属于这份安装产物，不用预期失败清单抵消失败。完整目标集与历史 231、240、250 及上一冻结 252 通过集合逐项比较，至少 229 项通过且零回退。

隔离、夹具和验收细节见[测试接入](../../docs/development/upstream-tests.md)、[内核装配](../../docs/runtime/kernel-capabilities.md)和[统一验收](../../docs/development/validation.md)。运行资源仍经 assets API/内存 guest tmpfs 提供；测试 rootfs 的原 Linux 测试件不改变产品资源来源。部署卸载重装，不迁移旧 DB。

独占指令、x18、向量访存、字面量和缓存维护的独立探针保留原入口，明确选择 probe 模式；它们不是 GTest，也不计入 baseline 成绩。上游模式没有枚举失败后的通过兜底。

```sh
tests/upstream/build_guest_probes.sh
TEST_KIND=probe TEST_BIN_DIR="$PWD/tests/build/probes/arm64/bin" \
  TARGETS='exclusive_linear_test exclusive_branch_test x18_guest_test x18_memory_guest_test ld2_post_guest_test cache_maintenance_guest_test literal_guest_test' \
  RUNSC_DEVICE=<设备> tests/upstream/runner.sh
```

隔离目标通过测试APK的公开AIDL执行器运行，每子项独立Kernel；两个执行入口共用由上游解析的分片清单与独立时限。普通目标继续走Mac CLI。CLI 超时先 SIGTERM 有界收尾，再必要时强杀，结果仍记超时。详见[隔离目标的执行](../../docs/development/upstream-tests.md#隔离目标的执行)。
