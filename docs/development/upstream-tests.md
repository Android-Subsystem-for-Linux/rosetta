# 上游 syscall 测试接入

[文档目录](../README.md) · [内核装配](../runtime/kernel-capabilities.md) · [验收](validation.md)

**原版 arm64 ELF、完整活动子项、按上游目标/分片时限执行、最多两个活跃测试 Kernel。缺少夹具必须补齐；真实宿主拒绝与未定位异常保留原始失败。**

本文的 gVisor 测试用于 **ARM64 验收**。x64 的验收集合见[Box64 测试](x64-validation.md)。

## 超时口径

验收使用同一固定 release 的 `test/syscalls/BUILD` 和 `test/runner/defs.bzl`：显式 `timeout` 优先；未指定时由 `size` 决定，未指定 `size` 时上游 syscall 宏默认 medium。Bazel 的默认映射如下，实际运行若有官方配置覆盖也须冻结并说明来源。

| timeout | 默认秒数 | 对应 size 的默认值 |
|---|---:|---|
| short | 60 | small |
| moderate | 300 | medium |
| long | 900 | large |
| eternal | 3600 | enormous |

时限约束一次上游测试执行。启用分片时每个 shard 分别计时，排队等待尚未运行的 shard 不消耗其运行预算；同 shard 内的全部子项共用该次执行的时限，不能逐子项重置。Kernel 隔离、分片数量和索引算法同样按原声明，不把同一 ELF 的全部 shard 合并成统一 600 秒预算。输入冻结须记录每个目标解析后的 size、timeout、秒数、shard_count、one_sandbox 与来源提交。

原版 ELF 不一定已登记为上游基线目标。找不到对应 `syscall_test` 声明时，报告缺失来源并停止该目标的正式验收，不能擅自套用 medium 或600秒；保留原测试与覆盖，独立运行的结果明确标为补充诊断。例如本 release 的 `socket_bind_to_device_distribution_test` 有原始 `cc_binary`，但没有独立的 `syscall_test` 声明。

当前 Python 与 Android 测试执行器仍固定整目标 600 秒，且只对部分目标恢复上游分片；这种运行保留为旧口径诊断，不满足本节的新验收要求。历史成绩保留原始计时口径，不能仅改报告中的预算字段冒充上游口径。

## x86_64 诊断

保留现有 `TEST_ARCH=x86_64` 路径，供主动诊断 gVisor 原版 x64 测试；不纳入默认验收或自动队列，也不以其 256 项通过率判定 Box64。程序、库与 aux 是普通测试输入，Box64 运行资源仍只从 APK assets API 读取。

| 项目 | 接入要求 |
|---|---|
| 输入 | 既有 `fetch_build.sh x86_64` 构建与 ARM64 相同的 `release-20261005.0`；构建前核实现存 ELF 来源，不用目录名或目标数量推定版本 |
| 完整性 | 冻结该架构的全部原 ELF、Linux 库与 aux；枚举真实活动子项，核对该 release 的架构条件、夹具、隔离和分片声明 |
| 夹具 | 核对既有 App 域 PTY/UDS/FIFO 与 x64 参数、环境变量和 FD 导入；缺口不能作为无需处理的环境限制 |
| 调度 | Jobs2，按同一上游目标/分片时限；不因 Box64 慢而擅自放宽时限或减少工作量 |
| 架构能力 | x64 的 INT3 与 vsyscall 由官方 Box64 提供，标记为可测试并执行原子项；不继承 ARM64 的关闭标记。BOX32 未接入，32 位与 alignment-check 仍如实标为不支持 |
| 报告 | x64 独立 freeze、结果与通过集合；缺失、超时、ABI/指令异常和宿主拒绝分别保存原始证据，不借 ARM64 的空目标或成绩记 PASS |

诊断时保留真实失败、覆盖和产物身份，不把未定位异常归为 Box64 已知缺口。该入口不替代[Box64 官方测试集验收](validation.md#x64-验收)，也不改变产品构建链、协议或资源供给。

## 运行路径

```mermaid
flowchart TB
    Input["固定 release / ELF 指纹<br/>OCI 输入与子项清单"] --> Fixtures["先运行宿主夹具与隔离目标<br/>一次 Android instrumentation"]
    Fixtures --> SDK["真实 App UID / SELinux 域<br/>公开 AIDL；隔离目标每子项新 Kernel"]
    SDK --> Done["全部容器 / FD / helper 回收"]
    Done --> CLI["其他目标经 Mac runsc / Provider / AIDL<br/>原产品执行链"]
    CLI --> Report["逐子项日志 / 退出码 / 覆盖集合<br/>目标汇总与同产物 baseline"]
```

宿主 UDS、connector、FIFO 和 PTY 使用 App 内 Android SDK/JNA 夹具。普通 `run-as` helper 的 UID 相同不等于 SELinux 域相同，不能代替实际 App 夹具。

宿主夹具和隔离目标共用一次 instrumentation，结束并确认回收后再开始 CLI 阶段。隔离目标通过公开 AIDL 运行，最多两个活动 Kernel；每子项仍创建并删除独立容器，计时包含枚举、创建、执行和收尾。实现边界见[隔离测试执行边界](isolated-tests.md)。禁止在正在运行的 CLI 目标之间反复启动 instrumentation，因为 AMS 会在 instrumentation 起止时终止目标包进程。夹具只存在于 Android 测试 APK，不进入产品角色、Service 或协议。

两阶段之间先打开已安装 App 的主界面，恢复部分真机 ROM 对后台前台服务门铃的启动条件。此步骤不安装 APK、不更改系统后台策略，也不改变 guest 输入或目标计时预算。

## 子项隔离与分片

运行前用原 ELF 枚举活动 GTest 子项，保存完整列表；套用固定[上游测试声明](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/test/syscalls/BUILD)与[runner 的分片选择](https://github.com/google/gvisor/blob/97e8e896904cb364319cd9758241d3f0bd27a6f4/test/runner/main.go#L1140)。测试失败后继续其余子项，不能因第一个 assert 中止整目标覆盖。

| 目标 | Kernel / 夹具生命周期 |
|---|---|
| cgroup、connect_external、bind_external、pipe_external、socket_inet_loopback_isolated | one_sandbox=False：每个活动子项使用新容器、新 Kernel；外部夹具按子项重建 |
| socket_stress | 上游 most_shards=8；按原索引算法分成 8 组，每组新 Kernel，组内保持上游同 sandbox 行为 |
| host_pty、mount、socket_bind_to_device、socket_bind_to_device_sequence、sigstop、socket_bind_to_device_distribution | 保持原 ELF 的整目标运行；不拆 distribution 的 16 项来代替吞吐优化 |

隔离/分片目标作为一个批次运行，批内最多两个 Kernel，期间不启动其他目标；普通目标沿用 Jobs2。验收按[超时口径](#超时口径)对每次上游测试执行计时，同 shard 的子项不能逐个重置预算。超时记录正在运行与尚未执行的子项；枚举失败、过滤零匹配或不完整覆盖均不能记 PASS。

stdout/stderr 分开保存，防止混流打断 GTest 标记。固定 arm64 ELF 明确未链接测试项时，仍执行原入口并单列 `empty_compiled_target`，原 rc=0 不代表相应 x86 能力可用；不使用按目标名称设置的通过名单。原测试在最后一个 body 主动成功退出时，保存启动标记与进程退出结果；前面的子项必须有结束标记，断言失败仍判失败。

进程退出码与 GTest 结论同时核对：即使退出码为 0，只要有子项的 `FAILED` 结束标记，目标也判为失败。报告保留各次进程的原始 `rc`，并单列失败子项；完成覆盖不等于测试通过。

## 需要额外前提的目标

| 目标 | 必须完成的前提 / 验收 |
|---|---|
| host_pty_test | 创建真实 PTY，副端经原 stdin FD 路径导入 guest；TEST_HOST_PTY_FD=0；完整运行 3 项，验证终端属性、控制终端、窗口尺寸和 SIGWINCH；真实 ioctl 拒绝单列 |
| connect_external_test | stream/seqpacket echo 与 bound-but-not-listening socket、dgram null receiver；目录挂载和单 socket 挂载、TEST_UDS_TREE / TEST_UDS_ATTACH_TREE；覆盖全部 10 项 |
| bind_external_test | host connector 等待 guest 创建普通/epoll socket，保持 echo 客户端；TEST_CONNECTOR_TREE、host-uds=create；两组 4 项及其余 hardlink 子项全部运行；hardlink 保留真实权限/文件系统错误 |
| pipe_external_test | 原字节序列的 host FIFO writer/reader；目录与单 FIFO 挂载、TEST_FIFO_TREE / TEST_FIFO_ATTACH_TREE、host-fifo=open；完整覆盖双向 4 项 |
| socket_bind_to_device_test | 初始 netstack 预置虚拟 eth1；不操纵 Android 网卡；完整 16 项 |
| socket_bind_to_device_sequence_test | 预置 eth0…eth4，满足四个不同 device_id 对 eth1…eth4 的需求；GetDevice 不进入创建宿主 Tunnel 分支；完整 42 项 |
| cgroup_test | 上游 7 个 v1 controller 的内部登记、容器挂载与初始成员；逐子项新 Kernel，完整 56 项；验证控制文件、proc、迁移与管理语义 |
| mount_test / MountMax | 正式 Gofer 根通过原 VFS 连接计数；对齐 proc mounts 与 mount-max，保持原整目标与现有上游 skip |
| socket_inet_loopback_isolated_test | 按 one_sandbox=False 完整运行 166 项；隔离固定端口/连接状态后再判断双栈错误 |
| socket_stress_test | 按上游 8 shard 完整覆盖 33 项，再定位残留端口释放/复用/TIME_WAIT 异常；不修改原 ELF 或端口测试逻辑 |
| sigstop_test | 完整 5 项；第四项单独与整目标对照，观察 100 线程 × 10 次 fork 的进度、等待、进程/内存与信号状态；区分竞态、等待逻辑和吞吐 |
| socket_bind_to_device_distribution_test | 原16项、每项原10000次工作量、单Kernel，保持TCP/UDP分布与内容检查；该ELF无独立 `syscall_test` 声明，结果仅作补充诊断，不套用600秒作为上游验收要求 |

UDS connect 经 directfs 保留的原 LISAFS 路径交给 Gofer 的同源 FileBackend，真实调用使用 App 身份；guest UID/GID 仍用于原 VFS 授权，不作为宿主切换凭据。接入细节见[内核装配](../runtime/kernel-capabilities.md#宿主-uds-的身份)。Native helper 失败与 guest 失败分开记录，均不得当作通过。

## 定位与性能

```mermaid
flowchart TB
    Preconditions["先对齐运行前提"] --> Single["原子项 / 原整目标对照"]
    Single --> Observe["耗时与进度<br/>CPU / PSS / FD / Worker / 等待栈"]
    Observe --> Cause["区分接入、宿主拒绝<br/>产品 bug、未定位异常"]
    Cause --> Fix["最小修正 / 定点复验"]
    Fix --> Full["全子项覆盖 / 同预算验收"]
```

吞吐先区分 DBT 执行、syscall 交接、netstack 与调度等待，再修改相应位置；诊断产物与最终产物分开。采样不向最终产品增加热路径日志、逐调用统计或诊断协议。不能通过擅自放宽上游时限、减小循环次数、修改 ELF、减少子项、关闭已承诺检查或改变 guest CPU 数掩盖失败。

## 相关文件

| 文件 | 内容 |
|---|---|
| `tests/upstream/runner.sh`、`case_config.py` | 布置 rootfs、枚举子项、隔离与分片、时限与结果冻结、结果汇总与 `freeze.json` |
| `tests/upstream/fetch_build.sh` | 用 Bazel 构建固定 release 的测试件 |
| `app/src/androidTest/.../UpstreamHostFixtureTest.kt` | App 域里的外部夹具(PTY、UDS、connector、FIFO) |
| [内核装配](../runtime/kernel-capabilities.md) | root mount、虚拟 cgroup/NIC 与 connect 的扩展接缝 |

48 TiB `MAP_FIXED` 不支持、实验 io_uring/nftables 关闭、TTY 不降级,这些目标保留真实失败。
