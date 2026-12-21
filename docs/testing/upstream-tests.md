# 上游 syscall 测试接入

[文档目录](../README.md) · [内核装配](../subsystems/kernel/capabilities.md) · [验收](validation.md) · [术语表](../guide/glossary.md)

**原版 arm64 ELF、完整活动子项、按上游目标/分片时限执行、最多两个活跃测试 Kernel。缺少夹具必须补齐；真实宿主拒绝与未定位异常保留原始失败。**

本文的 gVisor 测试用于 **ARM64 验收**。x64 的验收集合见[Box64 测试](x64-validation.md)。

## 超时口径

验收使用同一固定 release 的 `test/syscalls/BUILD` 和 `test/runner/defs.bzl`：显式 `timeout` 优先；未指定时由 `size` 决定，未指定 `size` 时上游 syscall 宏默认 medium。[Bazel 的默认映射](https://bazel.build/reference/test-encyclopedia)如下，实际运行若有官方配置覆盖也须冻结并说明来源。

| timeout | 默认秒数 | 对应 size 的默认值 |
|---|---:|---|
| short | 60 | small |
| moderate | 300 | medium |
| long | 900 | large |
| eternal | 3600 | enormous |

时限约束一次上游测试执行。启用分片时每个 shard 分别计时，排队等待尚未运行的 shard 不消耗其运行预算；同 shard 内的全部子项共用该次执行的时限，不能逐子项重置。Kernel 隔离、分片数量和索引算法同样按原声明，不把同一 ELF 的全部 shard 合并成统一 600 秒预算。输入冻结须记录每个目标解析后的 size、timeout、秒数、shard_count、one_sandbox 与来源提交。

原版 ELF 不一定已登记为上游基线目标。找不到对应 `syscall_test` 声明时，报告缺失来源并停止该目标的正式验收，不能擅自套用 medium 或 600 秒；保留原测试与覆盖，独立运行的结果明确标为补充诊断。

本 release 的 266 个 ELF 中，261 个有声明；`memfd_test`、`sigaltstack_test`、`socket_bind_to_device_test`、`socket_bind_to_device_sequence_test`、`socket_bind_to_device_distribution_test` 没有独立声明。这 5 项仍完整运行，必须显式设置 `--supplemental-timeout` 作为补充诊断的操作预算，报告中不记作上游时限验收；不得为它们编造上游默认值。

固定提交的未修改上游源码树通过 `MODULE.bazel` 的 `@gvisor_upstream_tests`（`bazel/overlays/gvisor_upstream.bzl`）惰性拉取，由根仓库 Bazel 直接求值原始 `test/syscalls/BUILD` 宏声明并产出 `//tests/upstream:policy_json`，同时经 `//tests/upstream:bundle_{arm64,x86_64}` 在本地或 RBE 上交叉编译全部原版测试件、辅助程序（含 `rseq` 与 `test_app`）与 Debian 运行库（不修改上游测试源码，不依赖 Docker）。当前声明目标包含 60、300、900、3600 秒预算，显式 eternal 声明优先于 medium 大小。全部 42 个多分片目标恢复原 4/8 分片，未分片目标为一次执行。

运行前的发现阶段冻结完整原始 GTest 索引；禁用子项仍占据索引位置，选取上游分片后才排除不执行的 body。每次正式分片从获得执行许可开始计时，并在该预算内重新枚举、核对清单、创建与执行容器、收集输出及回收。隔离目标的同一分片内按原 Go 运行器顺序执行子项；最多两个分片并发，排队不消耗预算。

`freeze.json` 冻结源码指纹、宿主 CLI 指纹（`cli`，SHA-256）和每目标策略，`logs/<target>/plan.json` 冻结原枚举及各分片清单，每个分片结果保留实际开始时间、截止时间、预算和覆盖。`upstream-compare` 核对两轮证据、完整原 ELF 清单、安装身份（APK 与 `cli`）及历史通过集合，缺少有效 CLI 指纹的旧格式报告不会被当成同一产物，要求两轮原 ELF 与 rootfs 输入指纹一致，并通过强制的 `--reference-run` 逐 target、shard、GTest body 检查零回退；body 通过集合为 `completed-failed`，参考中已通过但本轮未计划执行的覆盖也判失败。

设备全量并发时未通过的目标，可以在同一设备、同一安装产物上单跑整个目标。单跑完成原定的全部分片和子项，并在各自原时限内通过，即计入该轮的验收通过集合。将单跑报告存到全量结果的 `single-runs/<目标名>/`。比较器核对目标 ELF、rootfs 输入、参与执行的 APK、`cli` 和分片清单，分别输出原始通过数与验收通过数。参考轮也读取它自己的单跑记录。

它拒绝旧统一 600 秒结果、缺失目标或分片、重置预算或被覆盖的上游配置；运行器不提供覆盖上游时限的参数。历史成绩保留原始计时口径，不能仅改报告字段冒充新验收。

## x64 诊断

保留现有 `--arch x86_64` 路径，供主动诊断 gVisor 原版 x64 测试；不纳入默认验收或自动队列，也不以其通过率判定 Box64。程序、库与 aux 是普通测试输入，Box64 运行资源仍只从 APK assets API 读取。

| 项目 | 接入要求 |
|---|---|
| 输入 | `//tests/upstream:bundle_x86_64`（由 `upstream --arch x86_64` 自动经 Bazel 构建）使用与 ARM64 相同的 `release-20261214.0` 源码与固定策略；构建与推送全程冻结 ELF/rootfs SHA-256 指纹 |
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
    Fixtures --> SDK["真实 App UID / SELinux 域<br/>公开 Binder RPC；隔离目标每子项新 Kernel"]
    SDK --> Done["全部容器 / FD / helper 回收"]
    Done --> CLI["其他目标经 devtools runsc / DevToolsProvider<br/>原产品执行链"]
    CLI --> Report["逐子项日志 / 退出码 / 覆盖集合<br/>目标汇总与同产物 baseline"]
```

宿主 UDS、connector、FIFO 和 PTY 使用 App 内 Android SDK/JNA 夹具。普通 `run-as` helper 的 UID 相同不等于 SELinux 域相同，不能代替实际 App 夹具。

UDS 树包含上游要求的 `stream/echo-group`，权限为 0660，组保持普通 App 的实际宿主组；附加组连接子项沿用上游对非 root 宿主的跳过条件。

宿主夹具和隔离目标共用一次 instrumentation，结束并确认回收后再开始 CLI 阶段。隔离目标通过公开 Binder RPC 运行，最多两个活动 Kernel；每子项仍创建并删除独立容器，计时包含枚举、创建、执行和收尾。执行结构见[隔离目标的执行](#隔离目标的执行)。禁止在正在运行的 CLI 目标之间反复启动 instrumentation，因为 AMS 会在 instrumentation 起止时终止目标包进程。夹具只存在于 Android 测试 APK，不进入产品工种、Service 或协议。

两阶段之间先打开已安装 App 的主界面：部分真机 ROM 在 instrumentation 结束后拒绝 shell 从后台启动前台服务，打开界面恢复正常启动条件（见[测试](overview.md#设备规则)）。此步骤不安装 APK、不更改系统后台策略，也不改变 guest 输入或目标计时预算。

## 隔离目标的执行

```mermaid
flowchart TB
    R["宿主机上游运行器<br/>固定 ELF / OCI / 子项清单"] --> A["一次 Android instrumentation"]
    A --> T["隔离测试运行器<br/>公开 Binder RPC / 最多两个活动 Kernel"]
    T --> S["Boss"]
    S --> K["每子项新容器、新 Kernel<br/>同上游 shard 的子项共用时限"]
    K --> O["原始 stdout / stderr / 退出码<br/>完整覆盖与冻结结果"]
    R --> C["普通目标：宿主机 CLI 原执行链"]
    V["独立 CLI 验证"] --> P["content / gRPC / DevToolsProvider / Binder RPC<br/>冷暖启动、并发、stdio、取消与故障"]
```

| 验证对象 | 入口与约束 |
|---|---|
| 上游声明隔离的目标 | 由 `policy.json` 中 `one_sandbox=False` 驱动（`release-20261214.0` 共 5 项非夹具隔离目标：`arch_prctl_test`、`cgroup_test`、`proc_isolated_test`、`ptrace_test`、`socket_inet_loopback_isolated_test`，另加 3 项外部宿主夹具目标）；按原声明每子项新 Kernel，Jobs2 |
| 外部宿主夹具 | 原 PTY/UDS/FIFO 测试继续在 App 域运行，复用同一份通用 guest 执行逻辑 |
| 其余上游目标 | 继续由宿主机 CLI 执行；全部分片数来自固定 release 配置 |
| 宿主机 CLI | API 29 / API 36 原产品集成测试；增加连续命令验证，单独报告启动成本 |

验收按[上游超时口径](#超时口径)为每次目标/分片执行设置时限；同 shard 内包含每个 Kernel 的创建、运行、输出和删除，不为单个子项重新计时。预算由宿主机运行器解析上游后随测试输入传入，Android 不另设默认时限。每个分片获得许可时开始计时，同分片内顺序创建和运行隔离子项。

### 实现边界

测试 APK 严格反序列化 `files/upstream-inputs/<target>.json`。它写到 `upstream-fixtures/<target>/result.json` 的空数组和可选字段在宿主机汇总时保留原格式。夹具分片的单调时钟以纳秒记录，CLI 分片以秒记录，比较器按各自的单位核对实际预算。

补充诊断的冻结策略将缺失的上游标签、声明位置、大小和时限类别记为 `null`。独立探针只记录预算来源、秒数、分片数和隔离方式。

| 文件范围 | 职责 |
|---|---|
| App 的 Android 测试代码 | `UpstreamTarget` 管理分片许可、截止时间与覆盖；`UpstreamGuest` 统一执行和回收，宿主夹具与隔离运行器复用公开 Binder RPC、退出监听与输出管道 |
| `tools/device` 的 upstream 命令 | 统一选择测试入口、传递既有 OCI、冻结输入、汇总原始结果；保持固定隔离与分片规则 |

运行器使用协程和两个分片许可；每个分片单独启动上游预算，包含清单复核、创建、执行和收尾，取消会关闭本次 FD、删除本次容器并等待收尾。沿用既有 OCI 输入与公开 Binder RPC。容器与上游 runner 的 `--network=none` 一样设置 `dev.gvisor.flag.network=none`，初始网络命名空间只有 lo 与按目标预置的虚拟网卡，没有[网关的 eth0](../subsystems/kernel/network.md)。运行器仅存在于测试 APK，生产的 Go/Rust 绑定、RPC、FGS、Employee 和构建机制保持原设计。

CLI 超时先发 SIGTERM，给现有清理路径一个有界收尾机会，再在确实不退出时 SIGKILL；结果仍记超时，收尾时间不能改为测试通过。SIGKILL 不能执行 CLI 的 finally，不能保证自动移除 adbd 中的 reverse；回收仅作用于本次拥有的映射，不使用 remove-all。

外部夹具和隔离阶段先完成，再启动 CLI 阶段；运行中的容器之间不插入 instrumentation。原始 ELF、参数、子项、跳过规则和参考输出保持上游。

测试绑定 Boss 前，按 App 正常入口显式启动既定前台服务，再以普通绑定取得公开 Binder RPC。服务的 started 生命周期覆盖不同测试类之间的解绑与重绑，避免仅靠自动绑定创建的服务在前一类结束时销毁。测试结束释放自己的绑定，前台服务仍沿用产品生命周期；不改变 Employee 启动方式或系统后台策略。

## 子项隔离与分片

运行前用原 ELF 枚举活动 GTest 子项，保存完整列表；套用固定[上游测试声明](https://github.com/google/gvisor/blob/f1cf95c55505de6f1f4b4d6601f49f00c580a153/test/syscalls/BUILD)与[runner 的分片选择](https://github.com/google/gvisor/blob/f1cf95c55505de6f1f4b4d6601f49f00c580a153/test/runner/main.go)。测试失败后继续其余子项，不能因第一个 assert 中止整目标覆盖。

| 目标 | Kernel / 夹具生命周期 |
|---|---|
| `arch_prctl`、`cgroup`、`proc_isolated`、`ptrace`、`connect_external`、`bind_external`、`pipe_external`、`socket_inet_loopback_isolated` | `one_sandbox=False`：每个活动子项使用新容器、新 Kernel；外部夹具按子项重建 |
| socket_stress | 上游 most_shards=8；按原索引算法分成 8 组，每组新 Kernel，组内保持上游同 sandbox 行为 |
| host_pty、mount、socket_bind_to_device、socket_bind_to_device_sequence、sigstop、socket_bind_to_device_distribution | 保持原 ELF 的整目标运行；不拆 distribution 的 16 项来代替吞吐优化 |

外部夹具与隔离目标先在一次 instrumentation 中运行，各目标最多两个分片并发；同分片内不并发隔离子项。其余目标由 CLI 的统一 Jobs2 队列调度全部上游分片。验收按[超时口径](#超时口径)对每次上游测试执行计时，同 shard 的子项不能逐个重置预算。超时记录正在运行与尚未执行的子项；枚举失败、过滤零匹配或不完整覆盖均不能记 PASS。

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
| mount_test / MountMax | 正式 decorfs 根通过原 VFS 连接计数；对齐 proc mounts 与 mount-max，保持原整目标与现有上游 skip |
| socket_inet_loopback_isolated_test | 按 one_sandbox=False 完整运行 166 项；隔离固定端口/连接状态后再判断双栈错误 |
| socket_stress_test | 按上游 8 shard 完整覆盖 33 项，再定位残留端口释放/复用/TIME_WAIT 异常；不修改原 ELF 或端口测试逻辑 |
| sigstop_test | 完整 5 项；第四项单独与整目标对照，观察 100 线程 × 10 次 fork 的进度、等待、进程/内存与信号状态；区分竞态、等待逻辑和吞吐 |
| socket_bind_to_device_distribution_test | 原 16 项、每项原 10000 次工作量、单 Kernel，保持 TCP/UDP 分布与内容检查；该 ELF 无独立 `syscall_test` 声明，结果仅作补充诊断，不套用 600 秒作为上游验收要求 |

UDS connect 由 Sentry 内 decorfs 直接连接固定宿主 socket，真实调用使用 App 身份；guest UID/GID 仍用于 VFS 授权，不作为宿主切换凭据。接入细节见[内核装配](../subsystems/kernel/capabilities.md#宿主-uds-的身份)。Native helper 失败与 guest 失败分开记录，均不得当作通过。

## 定位与性能

```mermaid
flowchart TB
    Preconditions["先对齐运行前提"] --> Single["原子项 / 原整目标对照"]
    Single --> Observe["耗时与进度<br/>CPU / PSS / FD / Employee / 等待栈"]
    Observe --> Cause["区分接入、宿主拒绝<br/>产品 bug、未定位异常"]
    Cause --> Fix["最小修正 / 定点复验"]
    Fix --> Full["全子项覆盖 / 同预算验收"]
```

吞吐先区分 DBT 执行、syscall 交接、netstack 与调度等待，再修改相应位置；诊断产物与最终产物分开。采样不向最终产品增加热路径日志、逐调用统计或诊断协议。不能通过擅自放宽上游时限、减小循环次数、修改 ELF、减少子项、关闭已承诺检查或改变 guest CPU 数掩盖失败。

## 相关文件

| 文件 | 内容 |
|---|---|
| `tools/device/src/asl_device/upstream/` | 消费 Bazel 产出的 `policy.json` 与测试件，布置 rootfs、枚举子项、隔离与分片、时限与结果冻结、结果汇总与比较 |
| `bazel/overlays/gvisor_upstream.bzl`、`tests/upstream/BUILD.bazel` | 声明式拉取固定版本 gVisor 源码树、交叉编译 ARM64/x86_64 原版测试件并导出 `policy.json` |
| `app/base/src/androidTest/.../{UpstreamHostFixtureTest,UpstreamKernelIsolationTest}.kt` | App 域里的外部夹具（PTY、UDS、connector、FIFO）与 `one_sandbox=False` 隔离子项运行器 |
| [内核装配](../subsystems/kernel/capabilities.md) | root mount、虚拟 cgroup/NIC 与 connect 的扩展接缝 |

48 TiB `MAP_FIXED` 不支持、实验 io_uring/nftables 关闭、TTY 不降级，这些目标保留真实失败。
