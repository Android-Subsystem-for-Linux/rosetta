# 外部上游一致性与兼容测试套件

[文档目录](../README.md) · [测试索引](overview.md) · [验收契约](validation.md) · [验收结果](../results/acceptance.md) · [术语表](../guide/glossary.md)

**本页定义三套未修改外部上游测试集的接入与判定协议：gVisor ARM64/x64 系统调用基线、Box64/Box32 与 Wine 11 兼容验证、Linux 原版 `ntsync` 设备测试。** 三者共享同一原则：源码与测试件由 Bazel 按固定提交声明式构建，运行前冻结全部输入摘要，执行期间保持原 ELF、原参数与原判定口径，不得放宽预算、删减子项或改写上游输出规则。

```mermaid
flowchart TB
    Pin["Bazel 固定上游提交与清单 · @gvisor_upstream_tests · @box64_src · @linux_ntsync_selftests"] --> Freeze["冻结 APK · CLI · 测试件 SHA-256（freeze.json / manifest.json）"]
    Freeze --> Gvisor["gVisor ARM64 基线（Jobs2 · 上游分片与时限）"]
    Freeze --> Box["Box64 34 项 + Box32 24 项 + Wine 11 端到端"]
    Freeze --> Ntsync["Linux ntsync selftests + 补充契约与性能探针"]
    Gvisor & Box & Ntsync --> Verdict["逐子项覆盖核对 · 零回退比较 · 原始日志归档至 tests/build/reports/"]
```

---

## gVisor 上游系统调用测试

用于 **ARM64 验收**：全部原版 arm64 ELF、完整活动子项、按上游目标/分片时限执行、最多两个活跃测试 Kernel。缺少夹具必须补齐；真实宿主拒绝与未定位异常保留原始失败。

### 超时口径

验收按固定 release（`release-20261214.0`，声明于 `bazel/overlays/remote_deps.MODULE.bazel` 的 `@gvisor_upstream_tests`）的 `test/syscalls/BUILD` 与 `test/runner/defs.bzl` 求值：显式 `timeout` 优先；未指定时按 `size` 取 [Bazel 默认映射](https://bazel.build/reference/test-encyclopedia)，未指定 `size` 时上游宏默认 `medium`：

| timeout | 默认秒数 | 对应 size 默认值 |
|---|---:|---|
| `short` | 60 | `small` |
| `moderate` | 300 | `medium` |
| `long` | 900 | `large` |
| `eternal` | 3600 | `enormous` |

- **分片与单预算契约**：每个上游 shard 从获得执行许可开始独立计时（排队不扣预算），在单一预算内完成枚举核对、容器执行、输出收集与回收；同 shard 内所有子项共用该预算，禁止逐子项重置或将多 shard 合并为固定预算。运行器不提供覆盖上游时限的参数。
- **未登记 ELF 的补充诊断**：固定 release 的 266 个 ELF 中，261 个有 `syscall_test` 声明（含 42 个 4/8 分片目标）；其余 5 项（`memfd_test`、`sigaltstack_test`、`socket_bind_to_device_test`、`socket_bind_to_device_sequence_test`、`socket_bind_to_device_distribution_test`）无独立声明，须显式传 `--supplemental-timeout` 作为补充诊断预算，报告中 `label`/`declaration`/`size`/`timeout` 记为 `null`。
- **声明式构建与指纹对比**：`//tests/upstream:policy_json` 与 `//tests/upstream:bundle_{arm64,x86_64}` 由 Bazel 直接交叉编译（零 Docker 依赖）。运行前冻结完整原始 GTest 索引（`DISABLED_*` 保留索引位，选片后再排除）；`freeze.json` 与 `logs/<target>/plan.json` 记录源码、APK、`devtools` CLI 与分片策略。`upstream-compare --reference-run ...` 核对两轮输入一致，逐 target、shard、GTest body 检查零回退，并拒绝任何覆盖策略或缺失分片的报告。
- **同产物整目标单跑复验**：全量并发未通过的目标，可在同设备同安装产物上整目标单跑并归档至 `single-runs/<目标名>/`；完成原全部分片与子项并在各自时限内通过即计入验收通过集合，比较器分别输出原始通过数与验收通过数。

### 运行路径与隔离执行

```mermaid
flowchart TB
    Input["固定 release 与 policy.json · 原始 GTest 枚举"] --> Inst["阶段 1：单次 Android instrumentation（外部夹具 + one_sandbox=False 隔离目标）"]
    Inst --> Reopen["回收全部容器与 FD · 打开 App 主界面保持前台"]
    Reopen --> CLI["阶段 2：宿主机 devtools runsc（Jobs2 执行其余目标与全部分片）"]
    CLI --> Compare["逐子项日志与退出码核对 · upstream-compare 零回退比较"]
```

- **单次 instrumentation 与阶段切换**：外部宿主夹具（PTY/UDS/FIFO）与 `one_sandbox=False` 隔离目标在阶段 1 共用唯一一次 Android instrumentation（夹具仅存于测试 APK，不进产品），回收完毕后进入阶段 2 的 CLI 队列，避免 AMS 反复起止终止目标包进程。两阶段间按[设备规则](overview.md#设备规则)打开 App 主界面并保持前台。
- **App 域夹具与网络边界**：UDS/connector/FIFO/PTY 须由测试 APK 在真实 App UID 与 SELinux 域创建（`run-as` 不能替代 SELinux 域）。测试容器设 `dev.gvisor.flag.network=none`，仅含 `lo` 与目标预置虚拟网卡。CLI 超时先发 `SIGTERM` 清理，未退出再 `SIGKILL`，结果仍记超时。
- **双连接同断排查**：Jobs2 两条连接共用同一 Supervisor，验收期间保持 Rosetta 在前台、不从最近任务划掉、不改动系统“调试应用”设置；排查时对齐两个 `discovery/stderr.log` 时间戳与 `logcat -b system -b events` 中的 `am_kill`/`am_proc_died`。

| 实现模块 | 职责 |
|---|---|
| `app/base/src/androidTest/.../{UpstreamHostFixtureTest,UpstreamKernelIsolationTest}.kt` | 反序列化 `files/upstream-inputs/<target>.json`，以 2 槽分片许可与单调时钟截止时间执行公开 Binder RPC 并写回 `result.json` |
| `tests/device/src/asl_device/upstream/` | 消费 `//tests/upstream:policy_json` 与测试件，分两阶段编排、核对分片预算并执行 `upstream-compare` |
| `bazel/overlays/gvisor_upstream.bzl` · `tests/upstream/BUILD.bazel` | 声明式拉取固定版本 gVisor，交叉编译 ARM64/x86_64 测试件并导出 `policy.json` |

### 分片隔离、判定与额外前提

测试失败后继续其余子项，不因首个 assert 中止覆盖；`stdout`/`stderr` 分开保存，同时核对原始退出码 `rc` 与 GTest `FAILED` 标记（零匹配、枚举失败或不完整覆盖均判失败）；未链接测试项的固定 arm64 ELF 单列 `empty_compiled_target`。

| 目标类别 / 目标 | 必须满足的前提与生命周期 |
|---|---|
| `one_sandbox=False` 隔离目标（5 项非夹具：`arch_prctl`、`cgroup`、`proc_isolated`、`ptrace`、`socket_inet_loopback_isolated`；3 项外部夹具：`connect_external`、`bind_external`、`pipe_external`） | 同分片内顺序执行，每个活动子项创建独立容器与独立 Kernel；外部夹具逐子项重建 |
| `socket_stress`（`most_shards=8`） | 按上游分片索引分 8 组，每组独立 Kernel，组内保持同 sandbox 行为 |
| `host_pty_test` | 真实 PTY 副端经 `TEST_HOST_PTY_FD=0` 导入，完整运行 3 项，真实宿主 ioctl 拒绝单列 |
| `connect_external_test` / `bind_external_test` / `pipe_external_test` | 真实 App UID 宿主 UDS（echo/dgram/connector，`host-uds=create`）与 FIFO（`host-fifo=open`），完整覆盖 10 / 8 / 4 项 |
| `socket_bind_to_device_test` / `*_sequence_test` / `*_distribution_test` | 初始 netstack 预置虚拟 `eth1` / `eth0..eth4`（不操纵宿主网卡），分别覆盖 16 / 42 / 16×10000 项 |
| `cgroup_test` / `mount_test` / `sigstop_test` | `cgroup` 登记 7 个 v1 controller 跑全 56 项；`mount` 按正式 decorfs 根连接计数对齐 `mount-max`；`sigstop` 整目标跑全 5 项 |

UDS connect 由 Sentry 内 decorfs 以 App 身份直连固定宿主 socket，见[内核能力](../subsystems/kernel/capabilities.md#宿主-uds-的身份)。48 TiB `MAP_FIXED`、`io_uring`/nftables 关闭与 TTY 不降级均保留真实失败。

### x64 诊断

保留 `//tests/device -- upstream --arch x86_64` 供主动诊断 gVisor 原版 x64 测试；不纳入默认验收队列，也不以其通过率判定 Box64。

| 项目 | 接入要求 |
|---|---|
| 输入与隔离 | `//tests/upstream:bundle_x86_64` 与 ARM64 共用同一 `release-20261214.0` 源码与策略，独立冻结与报告，不借 ARM64 空目标记 PASS |
| 夹具与调度 | 复用 App 域夹具与 Jobs2 上游时限，Box64 运行资源仍只经 APK assets API 读取 |
| 架构能力 | `GVISOR_PLATFORM_SUPPORT` 启用 `INT3:TRUE,VSYSCALL:TRUE`；因 gVisor 不支持 64 位进程内混合 32 位 compat syscall，保持 `32BIT:FALSE,ALIGNMENT_CHECK:FALSE` |

---

## Box64 官方测试集与 Wine 验证

**Linux x86 / x86_64 统一用 Box64 / Box32 官方测试集验收；Windows ARM64EC / WoW64 仿真 DLL 用 `pe_audit`、`wine-probe` 与参考 Wine 11 容器自检验证。** 原生 DBT 探针、性能跑分与 ARM64 baseline 均不折算为官方测试集通过。

### Box64 / Box32 官方测试契约与运行

`@box64_src`（与产品 `xta64` 同一固定提交）由 Bazel 解析上游 `tests/CMakeLists.txt` 产出 `@box64_src//:official_tests{,32}_manifest` 与测试数据，参数与判定遵循上游 `runTest.cmake`。

| 项目 | 契约 |
|---|---|
| 变体与集合 | 启用 `BOX32` 的 Linux ARM64/glibc 变体（不换 `_android` 测试件）：64 位 34 项（`tests/test01`–`test35`，上游停用 `test14`）与 32 位 24 项（`tests32/test01`–`test28`） |
| 覆盖范围 | syscall、整数/浮点/SIMD、32 位段/BCD/ARPL/x87、线程/TLS、fork、信号/longjmp、多次 `dlopen`、锁与页边界 |
| 环境与判定 | 保持原 ELF、参考文本及 `FASTROUND`/`FASTNAN`/`SYNC_ROUNDING`/`AVX`/`X87DOUBLE` 等上游参数，不继承宿主机 `BOX64_*`；`BOX64_LOG=0`、`BOX64_NOBANNER=1`、`BOX64_DYNACACHE=0`；退出码 0、stdout 逐字节匹配参考输出且 `runsc list --quiet` 无残留容器方算通过 |
| 防挂起上限 | 单项 600 秒项目防挂起上限（非上游正确性要求），超时回收容器并保留记录；单项失败不中止其余项 |

```sh
# 仅求值并查看完整上游清单（支持 --arch 64|32|all）
bazel run --config=local //tests/device -- box64 --arch all --list

# 每项独立容器顺序执行：64 位（默认 34 项）、32 位（24 项）或全部（58 项）
bazel run --config=local //tests/device -- box64 --arch all --serial <设备序列号>
```

结果写入 `tests/build/reports/box64-<时间>/`（含 `manifest.json`、`summary.json` 与 `logs/<测试名>/`）。失败归属见 [x86 / x86_64 兼容层](../subsystems/execution/x64-compat.md#已知上游边界与失败归属)。

### Wine ARM64EC / WoW64 仿真器验证

Wine PE 仿真 DLL 的设计与导出契约见 [Wine 兼容层](../subsystems/execution/wine-compat.md)，验证分为四层：

| 层次 | 入口 | 验证内容 |
|---|---|---|
| 1. 构建期 `pe_audit` | `bazel build //guest/xta64/wine:asl.xtajit{64,}.dll` | 审计 ARM64EC CHPE v2 `LoadConfig`/`RedirectionMetadata`、20/23 项 `.def` 导出与仅 `ntdll.dll`/`wow64.dll` 导入 |
| 2. 设备 `/dev/xta64` 探针 | `bazel run --config=local //tests/device -- wine-probe --serial <序列号>` | 静态 A64 guest 直连 `/dev/xta64` 验证 ARM64EC/WoW64 packed/doorbell/SMC 快速路径 |
| 3. 最小冒烟 PE | `bazel build //guest/xta64/wine:smoke_{x64,x86}` | 交叉编译最小 x64/x86 Windows PE，用于原生 ARM64 Wine 10/11 容器冒烟 |
| 4. 参考 Wine 11 容器 E2E | `docker --context asl build -t rosetta-wine:latest tests/wine` 后运行 `//tests/device -- wine --serial <序列号>` | 在 Hangover 11.16 + Mono + Gecko + DXVK + VKD3D-Proton 容器内运行 `asl-wine-selftest`，核对 `asl.xtajit{64,}.dll` 加载、`/dev/ntsync`、Mono、Gecko、`winevulkan`、DXVK（D3D9/D3D11）与 VKD3D-Proton（Vulkan ≥ 1.3），详见 [tests/wine/README.md](../../tests/wine/README.md) |

底层 `/dev/xta64` 与 Hosted 隔离探针（`execution`、`floating`、`box64-suite`，不替代 APK 验收）见 [tests/hosted](../../tests/hosted/README.md)。

---

## Linux ntsync 设备测试

**`/dev/ntsync`（契约见[NT 同步设备](../subsystems/kernel/capabilities.md#nt-同步设备)）采用三层验证：Go 状态与竞态单测、真实 guest ioctl 下的 Linux 官方 selftests，以及补充契约与性能探针。** 专用测试不计入 gVisor syscall baseline。

### 测试件构建与运行

`//tests/ntsync:all_bins` 通过 `//bazel/platforms:linux_arm64_musl` 直接交叉编译三个静态 ARM64 musl ELF（官方 `ntsync.c` 不额外加优化参数，零 Docker 依赖）：

| 测试件 / 套件 | 覆盖范围 |
|---|---|
| `linux_ntsync_test` | 官方信号量、互斥量、事件、any/all、alert、唤醒、竞争与参数检查 |
| `ntsync_contract_test` | 在途等待关闭 FD、信号中断与重启、输出故障后提交、REALTIME、重复 FD、跨进程传递与实例身份 |
| `ntsync_bench_test` | 10000 次无阻塞 wait/release 对与 4 线程共 8000 次互斥量获取的绝对耗时（无原生 `/dev/ntsync` 设备只报绝对成本） |
| Go `extensions/ntsync` 与 `boot` 单测 | pulse 不丢失、all 不部分获取、废弃状态、复制故障、并发取消及 devtmpfs 装配 |

```sh
bazel build //tests/ntsync:all_bins
bazel run --config=local //tests/device -- ntsync --serial <设备序列号>
# 设备端 Go 单测（boot/decorfs 特殊节点用例需 userdebug 设备加 --root）
bazel run --config=local //tests/device -- go --serial <设备序列号> --run TestNtsync
```

运行器按 upstream 独立探针模式复用现有 rootfs 与 `runsc`，核对 TAP 输出完整覆盖原源码中的全部测试名（失败、缺失、重复、额外项与非零退出均判失败）。官方时间命名空间用例依赖 `/proc/self/ns/time`，当前 gVisor 未提供该接口，保留原 skip 并在报告中单列。Go 单测使用内存微型 EROFS，不能替代安装 APK 后的真实 `AssetSlices` 与 guest ioctl 验证。

### 测试输入来源

- 8 份固定提交（`0fcb05b72344f40806cbe810de8872f1698bf053`）的 Linux 原文件由 `bazel/overlays/remote_deps.MODULE.bazel` 的 `@linux_ntsync_selftests` 声明，校验和锁在 [MODULE.bazel.lock](../../MODULE.bazel.lock)。
- 结果写至 `tests/build/reports/ntsync-<时间>/`，`freeze.json`、`staged-elf.json` 与 `ntsync-results.json`（含 `linux_source` 摘要、TAP 覆盖与性能探针原值）绑定当次输入，原始日志存于 `logs/`。
