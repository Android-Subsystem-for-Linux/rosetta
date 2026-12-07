# arm64 系统调用基线

使用 gVisor `release-20261109.0`（`a0e6be6fb5e03d8ebea13592f36a097c7e9a41b9`，与 `3rdparty/gvisor` 的上游基线同一 release）的原版 syscall ELF，共 259 个目标。验收环境为 API36、4 KiB、Jobs2；超时与分片必须对齐同一 release 的上游声明，见[时限规则](../../docs/testing/upstream-tests.md#超时口径)。执行器直接解析并核对上游目标配置；254 个声明目标按原分片时限验收，其余 5 个 ELF 完整保留为单列补充诊断。相对上一 release 新增 `cgroup2_transfer_test`、`overlay_test`、`proc_keys_test`，没有删除。

这套 baseline 用于 **ARM64 验收**。保留 `-arch x86_64` 主动诊断能力，但 x64 的结果不纳入默认验收或自动队列；x64 验收使用[Box64 官方测试集](../../docs/testing/x64-validation.md)。

```sh
bazel build //app:rosetta_debug //app:rosetta_android_test
adb -s <设备> uninstall com.github.rosetta.app.test
adb -s <设备> uninstall com.github.rosetta.app
adb -s <设备> install bazel-bin/app/outputs/apk/debug/rosetta-debug.apk
adb -s <设备> install bazel-bin/app/outputs/apk/androidTest/debug/rosetta-androidTest.apk
adb -s <设备> shell cmd package compile -m speed -f com.github.rosetta.app
bazel run --config=local //tools/device -- upstream-build
bazel run --config=local //tools/device -- upstream -serial <设备> -supplemental-timeout 900
# 需要复验时，单独运行一个完整目标并把原始结果放入本轮目录
bazel run --config=local //tools/device -- upstream -serial <设备> -report <本轮>/single-runs/sigstop_test sigstop_test
bazel run --config=local //tools/device -- upstream-compare -reference-run <参考轮>/summary.json <本轮>/summary.json
```

`upstream-build` 在 Linux 容器（Docker，arm64）里用固定 release 指定的 Bazel 构建测试件，并用 Bazel 自己对同一组规则的求值逐项核对解析出的执行策略；产物在 `tests/build/upstream/<架构>/`，已有测试件时无需重跑。宿主上的 Docker 须能挂载仓库所在目录（colima 需 `--mount`）。

`-supplemental-timeout 900` 仅给没有上游测试声明的 5 个 ELF 设置补充诊断预算，不覆盖任何上游目标。缺少该值时停止运行并报告来源缺口；完整名单与预算来源见[时限规则](../../docs/testing/upstream-tests.md#超时口径)。

全量并发未过、完整单跑通过的目标计为验收通过。原全量 `summary.json` 保留实际退出结果，比较器在本轮和参考轮中读取各自的 `single-runs/<目标名>/`。[单跑的证据与验收口径](../../docs/testing/upstream-tests.md#超时口径)

`upstream-compare` 先核对两轮的实际分片、截止时间和固定 release 策略，并要求原 ELF 与 rootfs 输入指纹一致，再以 `-reference-run` 指定的上一轮完整结果为参考，逐 target、shard、GTest body 检查零回退。body 通过集合是 `completed-failed`，所以参考目标或 shard 已失败时，其中原先通过的 body 也不能回退；参考中已通过但本轮未计划执行的覆盖同样不通过。另按 `reference/pass-sets.json` 中的历史通过集合(原 231 项、冻结 240 项、250 项及上一冻结 252 项)检查目标，并要求至少 229 项通过；不满足时以非零退出。

`devtools runsc` 是宿主程序，通过指定 serial 的 adb content/反向 gRPC 隧道接入 Android。运行器在本机保留 OCI bundle；测试 ELF、rootfs 和宿主 bind 源仍交付到设备。不推送或运行设备版 runsc。接口与启动逻辑见[CLI 接入](../../docs/subsystems/devtools/overview.md)。

设备规则（清数据、安装时机、前台条件）见[测试](../../docs/testing/overview.md#设备规则)。

安装后按[构建说明](../../docs/development/building.md#常用命令)执行 dexopt。`freeze.json` 的 `dexopt` 取自产品包的 ARM64 编译状态。如果 ROM 的包信息缺少该字段，运行器用 `oatdump --header-only` 读取已安装 APK 对应的 `base.odex` 中的 `compiler-filter`。

命令行末尾的目标名选择部分目标，如 `upstream -serial <设备> mount_test cgroup_test`；`-filter` 仅用于定点诊断，结果记录过滤条件，不能冒充完整目标。结果目录缺省为 `tests/build/reports/upstream-<时间>`，`-report` 可指定新目录；已冻结目录不能覆盖。

## 执行与覆盖

```mermaid
flowchart TB
    Input["部署原版 ELF / libs / aux<br/>至 App 私有测试 rootfs"] --> Fixture["单次 instrumentation 阶段<br/>执行 PTY / UDS / FIFO 与隔离目标"]
    Fixture --> Reclaim["回收全部测试夹具与容器并重开主界面"]
    Reclaim --> CLI["宿主机 devtools runsc 阶段<br/>其余 252 个目标按 Jobs2 执行"]
    CLI --> Results["写出 freeze.json · summary.json<br/>保存逐子项日志与原始 OCI 输入"]
```

每次运行先把测试 rootfs 打成一个 tar 推到设备，以 App 身份整体替换 `files/upstream-rootfs-<架构>`，再逐个核对 ELF 指纹。原ELF在guest内枚举完整GTest索引。所有分片数量和one_sandbox均来自固定release；禁用body保留索引，按上游索引选取后才排除不执行项。同一分片的枚举、创建、全部子项和回收共用上游时限，排队的分片尚不计时。每个one_sandbox=False子项使用新Kernel，同分片顺序执行，最多两个分片并发。distribution保持单Kernel完整16项及原工作量，结果单列为补充诊断。

测试 APK 中的外部夹具处于真实 App UID/SELinux 域，PTY 副端经既有 stdin FD 导入。instrumentation 起止会让 AMS 终止包进程，因此外部阶段结束后才运行 CLI。宿主 ioctl/hardlink 拒绝保留原失败；原版 skip 保留；过滤零匹配、缺少子项、夹具失败和超时均不能记 PASS。

夹具阶段结束后，运行器先打开已安装 App 的主界面，再接入 CLI。部分真机 ROM 在 instrumentation 结束后拒绝 shell 从后台启动前台服务；打开界面恢复正常启动条件，不修改后台策略、APK 或 guest 工作量。准备发生在 CLI 目标计时开始前。

原 arm64 ELF 明确没有链接测试项时仍运行原入口，以 `empty_compiled_target` 单列原退出结果，不宣称 x86 能力。原程序在最后一个测试 body 主动成功退出的路径以启动记录和原退出码核对；其他子项必须有结束记录，断言失败不能覆盖为成功。stdout/stderr 分开保存。

`freeze.json` 绑定实际安装 APK/测试 APK、`cli`（宿主 CLI 的 SHA-256）、ELF 指纹及设备环境；`bundles/` 保存实际 OCI，`logs/<target>/` 保存枚举、逐次执行和覆盖集合，`results/` 保留逐目标 PASS/FAIL。成绩只属于这份安装产物，不用预期失败清单抵消失败。完整目标集与历史 231、240、250 及上一冻结 252 通过集合逐项比较，至少 229 项通过且零回退。

隔离、夹具和验收细节见[测试接入](../../docs/testing/upstream-tests.md)、[内核装配](../../docs/subsystems/kernel/capabilities.md)和[统一验收](../../docs/testing/validation.md)。产品使用 [decorfs 只读资源目录](../../docs/subsystems/kernel/assets-and-rootfs.md)，原 Linux 测试件由测试 rootfs 提供。部署卸载重装，不迁移旧 DB。

独占指令、x18、向量访存、字面量和缓存维护的独立探针保留原入口，以 `-probe` 运行；它们不是 GTest，也不计入 baseline 成绩。上游模式没有枚举失败后的通过兜底。

```sh
bazel run //tools/device -- probes
bazel run //tools/device -- upstream -serial <设备> -probe -bin tests/build/probes/arm64/bin exclusive_linear_test exclusive_branch_test x18_guest_test x18_memory_guest_test ld2_post_guest_test cache_maintenance_guest_test literal_guest_test
```

隔离目标通过测试APK的公开AIDL执行器运行，每子项独立Kernel；两个执行入口共用由上游解析的分片清单与独立时限。普通目标继续走Mac CLI。CLI 超时先 SIGTERM 有界收尾，再必要时强杀，结果仍记超时。详见[隔离目标的执行](../../docs/testing/upstream-tests.md#隔离目标的执行)。
