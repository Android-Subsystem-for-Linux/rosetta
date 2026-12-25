# 上游 syscall 测试接入

[文档目录](../README.md) · [内核装配](../subsystems/kernel/capabilities.md) · [验收](validation.md) · [术语表](../guide/glossary.md)

**原版 arm64 ELF、完整活动子项、按上游目标/分片时限执行、最多两个活跃测试 Kernel。缺少夹具必须补齐；真实宿主拒绝与未定位异常保留原始失败。**

本文的 gVisor 测试用于 **ARM64 验收**；x86/x64 验收见 [Box64 与 Wine 验证](x64-validation.md)。

## 超时口径

验收按固定 release 的 `test/syscalls/BUILD` 与 `test/runner/defs.bzl` 求值：显式 `timeout` 优先；未指定时按 `size` 取 [Bazel 默认映射](https://bazel.build/reference/test-encyclopedia)，未指定 `size` 时上游宏默认 `medium`：

| timeout | 默认秒数 | 对应 size 默认值 |
|---|---:|---|
| short | 60 | small |
| moderate | 300 | medium |
| long | 900 | large |
| eternal | 3600 | enormous |

- **分片与单预算契约**：每个上游 shard 从获得执行许可开始独立计时（排队不扣预算），并在该预算内完成重新枚举、清单核对、创建/执行容器、收集输出与回收；同 shard 内全部子项共用该预算，不能逐子项重置，也不得把多 shard 合并为单一 600 秒预算。运行器不提供覆盖上游时限的参数。
- **未登记 ELF 的补充诊断**：固定 release（`release-20261214.0`）的 266 个 ELF 中，261 个有 `syscall_test` 声明（含 42 个 4/8 分片目标）；其余 5 项（`memfd_test`、`sigaltstack_test`、`socket_bind_to_device_test`、`socket_bind_to_device_sequence_test`、`socket_bind_to_device_distribution_test`）无独立声明，须显式传 `--supplemental-timeout` 作为补充诊断预算，报告中其 `label`/`declaration`/`size`/`timeout` 记为 `null`，不编造上游默认值。
- **声明式构建与冻结**：未修改上游源码树经 `MODULE.bazel` 的 `@gvisor_upstream_tests`（`bazel/overlays/gvisor_upstream.bzl`）惰性拉取，由 Bazel 求值产出 `//tests/upstream:policy_json` 并交叉编译 `//tests/upstream:bundle_{arm64,x86_64}`（含 `rseq`、`test_app` 与 Debian 运行库，零 Docker 依赖）。运行前发现阶段冻结完整原始 GTest 索引（`DISABLED_*` 保留索引位，选片后再排除）。
- **指纹冻结与对比门禁**：`freeze.json` 冻结源码、APK、`devtools` CLI（`cli` SHA-256）及每目标解析后的 `size`/`timeout`/秒数/`shard_count`/`one_sandbox`；`logs/<target>/plan.json` 冻结原始枚举与分片清单。`upstream-compare --reference-run ...` 核对两轮 ELF/rootfs/APK/`cli` 指纹一致，逐 target、shard、GTest body（`completed-failed`）检查零回退，并拒绝任何覆盖上游配置或缺失分片的报告。
- **同产物整目标单跑复验**：全量并发未通过的目标，可在同一设备、同一安装产物上整目标单跑并存入 `single-runs/<目标名>/`；完成原全部分片与子项并在各自时限内通过即计入验收通过集合，比较器分别输出原始通过数与验收通过数。

## x64 诊断

保留 `--arch x86_64` 供主动诊断 gVisor 原版 x64 测试；不纳入默认验收队列，也不以其通过率判定 Box64。程序、库与 aux 为普通测试输入，Box64 运行资源仍只经 APK assets API 读取。

| 项目 | 接入要求 |
|---|---|
| 输入与完整性 | `//tests/upstream:bundle_x86_64` 与 ARM64 共用同一 `release-20261214.0` 源码与策略，全程冻结全部 ELF/rootfs/aux 的 SHA-256 与活动子项清单。 |
| 夹具与调度 | 核对既有 App 域 PTY/UDS/FIFO 与 x64 参数/环境/FD 导入；Jobs2 按同一上游目标/分片时限执行，不放宽预算或减工作量。 |
| 架构能力 | `GVISOR_PLATFORM_SUPPORT` 启用 `INT3:TRUE,VSYSCALL:TRUE`（由官方 Box64 提供）。Box32 已面向 32 位 x86 Linux 程序启用（见 [Box64 测试](x64-validation.md)），但 gVisor 不支持 64 位进程内混合 32 位 compat syscall，因此本诊断入口仍如实保持 `32BIT:FALSE,ALIGNMENT_CHECK:FALSE`。 |
| 报告隔离 | 独立 freeze、结果与通过集合；缺失、超时、ABI/指令异常与宿主拒绝保留原始证据，不借 ARM64 空目标记 PASS。 |

## 运行路径与隔离执行

```mermaid
flowchart TB
    Input["固定 release / ELF 指纹<br/>policy.json 与原始 GTest 枚举"] --> Inst["阶段 1：单次 Android instrumentation<br/>外部宿主夹具 + one_sandbox=False 隔离目标"]
    Inst --> SDK["真实 App UID / SELinux 域 · 公开 Binder RPC<br/>Jobs2（最多 2 活跃 Kernel；隔离子项每项新 Kernel）"]
    SDK --> Reopen["确认全部容器 / FD / helper 回收<br/>打开已安装 App 主界面保持前台"]
    Reopen --> CLI["阶段 2：宿主机 devtools runsc CLI<br/>Jobs2 队列执行其余目标与全部分片"]
    CLI --> Report["逐子项日志 / 原始 rc / 覆盖核对<br/>冻结结果与 upstream-compare 零回退比较"]
```

- **单次 instrumentation + 阶段切换**：外部宿主夹具（PTY/UDS/FIFO）与 `one_sandbox=False` 隔离目标在阶段 1 共用**唯一一次** Android instrumentation（夹具仅存于测试 APK，不进入产品角色或协议），回收全部资源后才进入阶段 2 的 CLI 队列，绝不在运行中的 CLI 目标之间反复拉起 instrumentation（AMS 起止会终止目标包进程）。两阶段之间打开已安装 App 主界面并保持前台（原因见[设备规则](overview.md#设备规则)）。
- **App 域夹具与 Supervisor 启动契约**：UDS/connector/FIFO/PTY 必须由测试 APK 在真实 App UID 与 SELinux 域创建（`run-as` 不能替代 SELinux 域）；`stream/echo-group` 权限 `0660`，属组为 App 实际宿主组。测试绑定 Supervisor 前先按正常入口启动前台服务再普通绑定，使 started 生命周期跨测试类保持存活。
- **网络与超时收尾**：测试容器设 `dev.gvisor.flag.network=none`，仅含 `lo` 与目标预置虚拟网卡（不含[网关 eth0](../subsystems/kernel/network.md)）。CLI 超时先发 `SIGTERM` 给有界清理机会，未退出再 `SIGKILL`，结果仍记超时；仅回收本次拥有的 `adbd` reverse 映射。
- **枚举或运行期两条 runsc 连接同时中断排查**：Jobs2 的两条连接共用同一个 Supervisor，验收期间须保持 Rosetta 在前台、不从最近任务划掉、不改动设备“调试应用”设置（如 Redmi AMS 在更改调试应用或划掉任务时会以 `set debug app`/`SwipeUpClean` 强停 App 与 Supervisor）。建议启动前录制 `adb -s <序列号> logcat -v threadtime -b system -b events`，将两个 `discovery/stderr.log` 时间戳与 `am_kill`/`am_proc_died`/`am_proc_start` 中的 Supervisor PID 对齐；若主机中止运行器，两条连接可同时退出而设备端 Supervisor 保持原 PID。

### 实现边界

| 模块 | 职责与数据格式 |
|---|---|
| `app/base/src/androidTest/.../{UpstreamHostFixtureTest,UpstreamKernelIsolationTest}.kt` | 严格反序列化 `files/upstream-inputs/<target>.json`，由 `UpstreamTarget`/`UpstreamGuest` 管理 2 槽分片许可、纳秒单调时钟截止时间、公开 Binder RPC 执行与回收，写回 `upstream-fixtures/<target>/result.json`。 |
| `tests/device/src/asl_device/upstream/` | 消费 `//tests/upstream:policy_json` 与测试件，布置 rootfs、枚举冻结、分两阶段编排、按秒核对 CLI 分片预算并执行 `upstream-compare`。 |
| `bazel/overlays/gvisor_upstream.bzl`、`tests/upstream/BUILD.bazel` | 声明式拉取固定版本 gVisor 源码树，交叉编译 ARM64/x86_64 原版测试件并导出 `policy.json`。 |

## 子项隔离、分片与判定规则

运行前枚举活动 GTest 子项，套用固定[上游测试声明](https://github.com/google/gvisor/blob/f1cf95c55505de6f1f4b4d6601f49f00c580a153/test/syscalls/BUILD)与[分片索引算法](https://github.com/google/gvisor/blob/f1cf95c55505de6f1f4b4d6601f49f00c580a153/test/runner/main.go)。测试失败后继续其余子项，不因首个 assert 中止覆盖。

| 目标类别 | Kernel / 夹具生命周期 |
|---|---|
| `one_sandbox=False` 隔离目标（5 项非夹具：`arch_prctl`、`cgroup`、`proc_isolated`、`ptrace`、`socket_inet_loopback_isolated`；3 项外部夹具：`connect_external`、`bind_external`、`pipe_external`） | 同分片内顺序执行，每个活动子项创建独立容器与独立 Kernel；外部夹具逐子项重建。 |
| `socket_stress`（`most_shards=8`） | 按原索引算法分 8 组，每组新 Kernel，组内保持同 sandbox 行为。 |
| `host_pty`、`mount`、`sigstop`、`socket_bind_to_device*` | 保持原 ELF 整目标运行，不拆项规避吞吐问题。 |

- `stdout`/`stderr` 分开保存，避免混流打断 GTest 标记；超时须记录在途与未执行子项，枚举失败、零匹配或不完整覆盖均判失败。
- 未链接测试项的固定 arm64 ELF 仍执行原入口并单列 `empty_compiled_target`（`rc=0` 不代表对应 x86 能力可用）。
- 同时核对原始退出码 `rc` 与 GTest 结束标记：即使 `rc=0`，只要存在 `FAILED` 标记目标即判失败；最后一个 body 主动退出时核对启动标记与进程退出结果。

## 需要额外前提的目标

| 目标 | 必须完成的前提与覆盖 |
|---|---|
| `host_pty_test` | 创建真实 PTY，副端经 stdin FD 导入（`TEST_HOST_PTY_FD=0`），完整运行 3 项，真实 ioctl 拒绝单列。 |
| `connect_external_test` | stream/seqpacket echo、bound-but-not-listening socket、dgram null receiver；目录与单 socket 挂载（`TEST_UDS_TREE` / `TEST_UDS_ATTACH_TREE`），覆盖全部 10 项。 |
| `bind_external_test` | host connector 等待 guest 建普通/epoll socket 并保持 echo 客户端（`TEST_CONNECTOR_TREE`、`host-uds=create`）；完整运行两组 4 项及 hardlink 用例。 |
| `pipe_external_test` | 原字节序列 host FIFO writer/reader；目录与单 FIFO 挂载（`TEST_FIFO_TREE` / `TEST_FIFO_ATTACH_TREE`、`host-fifo=open`），覆盖双向 4 项。 |
| `socket_bind_to_device_test` / `*_sequence_test` | 初始 netstack 预置虚拟 `eth1` / `eth0..eth4`，不操纵 Android 网卡，分别覆盖 16 项 / 42 项。 |
| `cgroup_test` | 登记 7 个 v1 controller、容器挂载与初始成员，逐子项新 Kernel 完整运行 56 项。 |
| `mount_test` / `MountMax` | 正式 decorfs 根通过原 VFS 连接计数对齐 `proc/mounts` 与 `mount-max`，保留原 skip。 |
| `socket_inet_loopback_isolated_test` / `socket_stress_test` | 分别按 `one_sandbox=False` 覆盖 166 项、8 shard 覆盖 33 项，隔离端口状态后定位残留异常。 |
| `sigstop_test` | 完整 5 项，重点对照第 4 项（100 线程 × 10 次 fork）区分竞态、等待与吞吐。 |
| `socket_bind_to_device_distribution_test` | 原 16 项 × 10000 次单 Kernel 运行，作为补充诊断保留原始结果。 |

UDS connect 由 Sentry 内 decorfs 直接以 App 身份连接固定宿主 socket（guest UID/GID 仅作 VFS 授权），见[内核装配](../subsystems/kernel/capabilities.md#宿主-uds-的身份)。Native helper 失败与 guest 失败分开记录，均不计通过。

## 定位与已知产品边界

```mermaid
flowchart TB
    Preconditions["先对齐运行前提"] --> Single["原子项 / 原整目标对照"]
    Single --> Observe["耗时与进度<br/>CPU / PSS / FD / Employee / 等待栈"]
    Observe --> Cause["区分接入、宿主拒绝、产品 bug、未定位异常"]
    Cause --> Fix["最小修正 / 定点复验"]
    Fix --> Full["全子项覆盖 / 同预算验收"]
```

吞吐定位须先区分 DBT 执行、syscall 交接、netstack 与调度等待，诊断采样不进入生产热路径。不得通过放宽时限、缩减循环、改 ELF、删子项或改 guest CPU 数掩盖失败。48 TiB `MAP_FIXED`、实验性 `io_uring`/nftables 关闭与 TTY 不降级均保留真实失败。
