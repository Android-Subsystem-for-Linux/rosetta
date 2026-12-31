# 外部上游一致性与兼容测试套件

[文档目录](../README.md) · [测试索引](overview.md) · [验收契约](validation.md) · [验收结果](../results/acceptance.md) · [术语表](../guide/glossary.md)

**本页说明外部上游测试集与三层 x86/x64/Wine 验收套件的接入方式与判定规则：gVisor ARM64/x64 系统调用基线、FEX-Emu 汇编语义套件、Box64/Box32 与 Wine 11 兼容套件（含真机实装与多核 TSO Litmus），以及 Linux 原版 `ntsync` 设备测试。** 这些测试共用一条底线：源码与测试程序由 Bazel 按固定提交声明式构建，开跑前冻结全部输入校验和；运行期间原样保留上游测试件、参数与判定标准，绝不放宽时限、删减子项或改写上游输出规则。

```mermaid
flowchart TB
    Pin["Bazel 固定上游提交与清单 · @gvisor_upstream_tests · @fex_src · @box64_src · @linux_ntsync_selftests"] --> Freeze["冻结 APK · CLI · 测试件 SHA-256（freeze.json / manifest.json）"]
    Freeze --> Gvisor["gVisor ARM64 基线（Jobs2 · 上游分片与时限）"]
    Freeze --> Fex["Layer 1：FEX-Emu ASM 8 分片 + InstCount 静态守卫"]
    Freeze --> Box["Layer 2/3：Box64 35 项 + Box32 24 项 · Wine 11 · nodejs-x64 · tso-litmus"]
    Freeze --> Ntsync["Linux ntsync selftests + 补充契约与性能探针"]
    Gvisor & Fex & Box & Ntsync --> Verdict["逐子项覆盖核对 · 零回退比较 · 原始日志归档至 tests/build/reports/"]
```

---

## gVisor 上游系统调用测试

这是 **ARM64 验收的核心基线**：运行全部原版 arm64 ELF 和完整活动用例，严格沿用上游目标与分片的超时预算，同时最多并行 2 个测试 Kernel（Jobs2）。缺少外部夹具时必须按原意补齐；遇到 Android 宿主的真实拒绝或尚未定位的异常时，必须保留原始失败。

### 超时口径

超时规则直接按固定 release（`release-20261214.0`，声明在 `bazel/overlays/remote_deps.MODULE.bazel` 的 `@gvisor_upstream_tests`）里的 `test/syscalls/BUILD` 和 `test/runner/defs.bzl` 求值：如果目标显式写了 `timeout`，优先用显式值；没写时按 `size` 套用 [Bazel 默认映射](https://bazel.build/reference/test-encyclopedia)；连 `size` 也没写时，上游宏默认取 `medium`：

| timeout | 默认秒数 | 对应 size 默认值 |
|---|---:|---|
| `short` | 60 | `small` |
| `moderate` | 300 | `medium` |
| `long` | 900 | `large` |
| `eternal` | 3600 | `enormous` |

- **分片独立计时，共用单一预算**：每个上游 shard 从拿到执行槽位开始计时（排队时间不扣预算），必须在这一份预算内完成枚举核对、容器运行、输出收集和清理。同一个 shard 里的所有用例共用这份预算，既不能按用例重置计时，也不能把多个 shard 合并成自定义超时；运行器本身不提供覆盖上游时限的开关。
- **未登记 ELF 的补充诊断**：固定 release 共有 266 个 ELF，其中 261 个有上游 `syscall_test` 声明（含 42 个 4 分片或 8 分片目标）；另外 5 个（`memfd_test`、`sigaltstack_test`、`socket_bind_to_device_test`、`socket_bind_to_device_sequence_test`、`socket_bind_to_device_distribution_test`）没有独立声明。运行这 5 个目标时必须显式传 `--supplemental-timeout` 指定补充预算，它们在报告里的 `label`、`declaration`、`size` 和 `timeout` 字段记为 `null`。
- **声明式构建与零回退对比**：`//tests/upstream:policy_json` 和 `//tests/upstream:bundle_{arm64,x86_64}` 由 Bazel 直接交叉编译，完全不依赖 Docker。开跑前会先冻结完整的原始 GTest 索引（`DISABLED_*` 保留占位以保证分片算法与上游一致，选片后再剔除），并在 `freeze.json` 和 `logs/<target>/plan.json` 记录源码、APK、`devtools` CLI 与分片策略。复验时用 `upstream-compare --reference-run ...` 核对两轮输入一致，并逐 target、shard、GTest body 检查零回退；任何篡改策略或缺少分片的报告都会被直接拒绝。
- **同产物单目标复验**：全量并发跑失败的目标，可以在同一台设备、同一份安装产物上整目标单独重跑，并归档到 `single-runs/<目标名>/`。只要它跑完原来的全部分片和子项、且在各自时限内全部通过，就可以计入验收通过集合；比较器会分别汇报“原始并发通过数”和“验收通过数”。

### 运行路径与隔离执行

```mermaid
flowchart TB
    Input["固定 release 与 policy.json · 原始 GTest 枚举"] --> Inst["阶段 1：单次 Android instrumentation（外部夹具 + one_sandbox=False 隔离目标）"]
    Inst --> Reopen["回收全部容器与 FD · 打开 App 主界面保持前台"]
    Reopen --> CLI["阶段 2：宿主机 devtools runsc（Jobs2 执行其余目标与全部分片）"]
    CLI --> Compare["逐子项日志与退出码核对 · upstream-compare 零回退比较"]
```

- **两阶段编排，避免 AMS 反复杀进程**：需要宿主外部夹具（PTY / UDS / FIFO）的目标以及 `one_sandbox=False` 隔离目标，全部合并在阶段 1 里共用**唯一一次** Android instrumentation 执行（夹具代码只在测试 APK 中，绝不进产品包），避免 Android AMS 在多次 instrumentation 启停间反复杀死目标 App。阶段 1 清理完毕后，再进入阶段 2 的宿主机 CLI 队列；两阶段切换时按[设备规则](overview.md#设备规则)重新打开 App 主界面并保持前台。
- **必须在 App SELinux 域里建夹具**：UDS、connector、FIFO 和 PTY 夹具必须由测试 APK 在真实的 App UID 与 SELinux 域下创建——`run-as` 只切 UID、切不到真实的 App SELinux 域，不能拿来替代。测试容器统一设置 `dev.gvisor.flag.network=none`，内部只有 `lo` 和目标自己预置的虚拟网卡。CLI 超时后会先发 `SIGTERM` 清理，不退出再发 `SIGKILL`，最终结果仍记为超时。
- **双连接同时断开怎么查**：Jobs2 的两条 CLI 连接共用同一个 Supervisor 进程。验收期间要让 Rosetta 留在前台，不要从最近任务里划掉，也不要改动系统“调试应用”设置。如果两条连接在同一时刻一起断掉，就把两边的 `discovery/stderr.log` 时间戳和 `logcat -b system -b events` 里的 `am_kill` / `am_proc_died` 对齐排查。

| 实现模块 | 职责 |
|---|---|
| `app/base/src/androidTest/.../{UpstreamHostFixtureTest,UpstreamKernelIsolationTest}.kt` | 反序列化 `files/upstream-inputs/<target>.json`，按 2 槽分片许可和单调时钟截止时间调用公开 Binder RPC，并写回 `result.json` |
| `tests/device/src/asl_device/upstream/` | 消费 `//tests/upstream:policy_json` 与测试包，编排两阶段执行、核对分片预算并运行 `upstream-compare` |
| `bazel/overlays/gvisor_upstream.bzl` · `tests/upstream/BUILD.bazel` | 声明式拉取固定版本 gVisor，交叉编译 ARM64 / x86_64 测试件并导出 `policy.json` |

### 分片隔离、判定与额外前提

某个用例失败后会继续跑完其余子项，不因为第一个断言失败就提前中止。`stdout` 和 `stderr` 分开保存，判定时同时检查原始退出码 `rc` 和 GTest 的 `FAILED` 标记——遇到零匹配、枚举失败或覆盖不全一律判失败；没有链接进任何测试用例的固定 arm64 ELF 则单独记为 `empty_compiled_target`。

| 目标类别 / 目标 | 必须满足的前提与生命周期 |
|---|---|
| `one_sandbox=False` 隔离目标（5 项无夹具：`arch_prctl`、`cgroup`、`proc_isolated`、`ptrace`、`socket_inet_loopback_isolated`；3 项外部夹具：`connect_external`、`bind_external`、`pipe_external`） | 同一个分片内串行执行，每个活动子项都起独立容器和独立 Kernel；带外部夹具的目标按子项逐个重建夹具 |
| `socket_stress`（`most_shards=8`） | 按上游分片索引分成 8 组，每组用独立 Kernel，组内保持与上游一致的同 sandbox 行为 |
| `host_pty_test` | 通过 `TEST_HOST_PTY_FD=0` 导入真实 PTY 副端，完整跑完 3 项用例，真实宿主 ioctl 拒绝单独列出 |
| `connect_external_test` / `bind_external_test` / `pipe_external_test` | 在真实 App UID 下创建宿主 UDS（echo / dgram / connector，`host-uds=create`）和 FIFO（`host-fifo=open`），分别完整覆盖 10 / 8 / 4 项 |
| `socket_bind_to_device_test` / `*_sequence_test` / `*_distribution_test` | 在初始 netstack 里预置虚拟 `eth1` 或 `eth0..eth4`（不碰宿主真实网卡），分别覆盖 16 / 42 / 16×10000 项 |
| `cgroup_test` / `mount_test` / `sigstop_test` | `cgroup` 登记 7 个 v1 controller 跑全 56 项；`mount` 按正式 decorfs 根连接数对齐 `mount-max`；`sigstop` 整目标跑全 5 项 |

UDS `connect` 由 Sentry 里的 decorfs 以普通 App 身份直连固定宿主 socket，详见[内核能力](../subsystems/kernel/capabilities.md#宿主-uds-的身份)。48 TiB `MAP_FIXED`、`io_uring`/nftables 默认关闭以及 TTY 不做降级这几类限制均保留真实失败。

### x64 诊断

保留 `//tests/device -- upstream --arch x86_64` 命令，用于主动诊断 gVisor 原版 x64 系统调用测试；它不进默认验收队列，也不能拿它的通过率去评判 Box64。

| 项目 | 接入要求 |
|---|---|
| 输入与隔离 | `//tests/upstream:bundle_x86_64` 与 ARM64 共用同一份 `release-20261214.0` 源码和策略，但独立冻结输入、独立出报告，绝不借 ARM64 空目标充当 PASS |
| 夹具与调度 | 复用 App 域夹具和 Jobs2 上游时限；Box64 运行所需资源仍只通过 APK assets API 读取 |
| 架构能力 | `GVISOR_PLATFORM_SUPPORT` 启用 `INT3:TRUE,VSYSCALL:TRUE`；因为 gVisor 不支持在 64 位进程里混调 32 位 compat syscall，所以保持 `32BIT:FALSE,ALIGNMENT_CHECK:FALSE` |

---

## Box64 官方测试集与 Wine 验证

**x86 / x86_64 与 Wine 兼容层按三层验收体系分层把关**：
1. **Layer 1（指令级语义与生成体积）**：FEX-Emu 上游 `unittests/ASM` + `32Bit_ASM` 位级寄存器/内存/标志比对与宿主机静态 `InstCount` 守卫（RBE `bazel test` 自动化执行）；
2. **Layer 2（兼容层官方测试集）**：Linux Box64 / Box32 官方测试集（含 `xta64_signal_ymm` 信号与 YMM 往返门禁），以及 Windows ARM64EC / WoW64 的 `pe_audit`、`wine-probe` 与参考 Wine 11 容器自检（含上游 `ntdll_test_{x64,x86}.exe`）；
3. **Layer 3（真机实装与多核并发）**：官方动态链接 `linux/amd64` Node.js 容器实装验收（`nodejs-x64`）与真机多核 TSO 内存序 Litmus 门禁（`tso-litmus`）。

原生 DBT 探针、性能跑分和 ARM64 baseline 均不能折算为官方测试集通过。

### Layer 1：FEX-Emu 汇编语义套件与 `InstCount` 守卫

`tests/fex_asm/` 通过 Bazel 声明式拉取固定版本 `@fex_src`（`FEX-2612.1`，提交 `89de358992ff7d14a789010f320d067866d9697d`）与 `@nasm_linux_x86_64`（`nasm 3.01`），将全部 2,552 条上游汇编用例（`unittests/ASM` 2,292 条 64 位 + `32Bit_ASM` 260 条 32 位）汇编为紧凑二进制语料，并在 RBE 上自动运行：

| 目标 | 机制与判定契约 |
|---|---|
| `//tests/fex_asm:fex_asm_harness` | 8 分片 `qemu_aarch64_test`（`opt` 构建），对严格 `x86-64-v3` 能力分区内的全部有效用例执行位级 GPR / XMM·YMM / 内存 / 标志校验；以 `tests/fex_asm/baseline_xfail.json` 为双向棘轮——任何新增失败或已修复但未收敛的 `xfail` 均判红；按需全量诊断见 `manual` 目标 `//tests/fex_asm:fex_asm_report` |
| `//tests/fex_asm:inst_count_test` | 纯静态宿主机单测（`#![forbid(unsafe_code)]`，零 QEMU 依赖），校验 32 条热点 x64/x86 指令序列（含 FMA3 / F16C / AVX2 Gather / BMI）的生成 A64 指令条数上限，拦截后端回归膨胀 |

```sh
bazel test --build_tests_only //tests/fex_asm:inst_count_test //tests/fex_asm:fex_asm_harness
```

### Box64 / Box32 官方测试契约与运行

`@box64_src`（与产品里的 `xta64` 锁定同一个提交）由 Bazel 解析上游 `tests/CMakeLists.txt`，产出 `@box64_src//:official_tests{,32}_manifest` 与测试数据，参数和判定标准严格对齐上游 `runTest.cmake`。

| 项目 | 契约 |
|---|---|
| 变体与集合 | 使用启用 `BOX32` 的 Linux ARM64/glibc 变体（不替换为 `_android` 测试件）：包含 64 位上游 34 项（`tests/test01`–`test35`，上游已停用 `test14`）与 1 项信号 YMM 往返门禁 **`xta64_signal_ymm`**（`//guest/xta64/linux/tests/guest:signal-ymm`，默认 `BOX64_AVX=2`、无额外环境覆盖，校验退出码 `40` 与 stdout `"xta64 signal ymm: ok\n"`），共 **35 项**；以及 32 位 **24 项**（`tests32/test01`–`test28`） |
| 覆盖范围 | syscall、整数/浮点/SIMD、32 位段/BCD/ARPL/x87、线程/TLS、fork、信号/longjmp/YMM 信号往返、多次 `dlopen`、原子锁与页边界 |
| 环境与判定 | 原样保留原 ELF、参考输出以及 `FASTROUND`/`FASTNAN`/`SYNC_ROUNDING`/`AVX`/`X87DOUBLE` 等上游参数，不继承宿主机 `BOX64_*` 环境变量；固定设置 `BOX64_LOG=0`、`BOX64_NOBANNER=1`、`BOX64_DYNACACHE=0`。只有退出码符合预期、stdout 与参考输出逐字节一致，且 `runsc list --quiet` 无残留容器时，才算通过 |
| 防挂起上限 | 单项设置 600 秒项目防挂起上限（不是上游正确性要求）；超时会回收容器并保留记录，单项失败不会中止其余用例 |

```sh
# 仅求值并查看完整清单（支持 --arch 64|32|all）
bazel run --config=local //tests/device -- box64 --arch all --list

# 每项独立容器顺序执行：64 位（默认 35 项）、32 位（24 项）或全部（59 项）
bazel run --config=local //tests/device -- box64 --arch all --serial <设备序列号>
```

结果输出到 `tests/build/reports/box64-<时间>/`（包含 `manifest.json`、`summary.json` 和 `logs/<测试名>/`）。失败归属原则见 [x86 / x86_64 兼容层](../subsystems/execution/x64-compat.md#已知上游边界与失败归属)。

### Wine ARM64EC / WoW64 仿真器验证

Wine PE 仿真 DLL 的设计与导出契约见 [Wine 兼容层](../subsystems/execution/wine-compat.md)，验证分为四层：

| 层次 | 入口 | 验证内容 |
|---|---|---|
| 1. 构建期 `pe_audit` | `bazel build //guest/xta64/wine:asl.xtajit{64,}.dll` | 审计 ARM64EC CHPE v2 的 `LoadConfig` / `RedirectionMetadata`、20/23 项 `.def` 导出表，以及只导入 `ntdll.dll` / `wow64.dll` |
| 2. 设备 `/dev/xta64` 探针 | `bazel run --config=local //tests/device -- wine-probe --serial <序列号>` | 用静态 A64 客体程序直连 `/dev/xta64`，验证 ARM64EC / WoW64 的 packed、doorbell 与 SMC 快速路径 |
| 3. 最小冒烟 PE | `bazel build //guest/xta64/wine:smoke_{x64,x86}` | 交叉编译最小的 x64 / x86 Windows PE，用于原生 ARM64 Wine 10/11 容器冒烟 |
| 4. 参考 Wine 11 容器 E2E | `docker --context asl build -t rosetta-wine:latest tests/images/compat/wine` 后运行 `//tests/device -- wine --serial <序列号>` | 在 Hangover 11.16 + Mono + Gecko + DXVK + VKD3D-Proton 容器里跑 `asl-wine-selftest`，依次核对 `asl.xtajit{64,}.dll` 加载、`/dev/ntsync`、Mono、Gecko、`winevulkan`、DXVK（D3D9/D3D11）、VKD3D-Proton（Vulkan ≥ 1.3），以及由 Bazel 声明式交叉编译（含内嵌 `testdll.dll` PE 资源）的上游 Wine 11.16 `ntdll_test_{x64,x86}.exe`（`ntdll:exception`、`ntdll:thread`、`ntdll:wow64`、`ntdll:virtual`）：受 `tests/wine/winetest_known.json` 严格逐行锚定计数门禁约束（零未知失败、零通配符豁免；`ntdll:thread` 洁净通过，`ntdll:wow64` 仅允许经实锤的上游只读缺口如 Wine ARM64 LDT `wow64.c:1333`、硬编码 DLL 名 `wow64.c:2455/2469` 与 39 位 VA 物理上限 `wow64.c:2561`），其中两项经上游源码实锤的阻塞模块仍全程实跑并强制断言 `timed_out == false` 与精确上游退出码 `expected_rc == 5`（不跳过超时或其它崩溃回归），在报告中如实标为 `known_blocked_upstream`：`ntdll:virtual`（只读 `3rdparty/gvisor/pkg/sentry/arch/signal_arm64.go` 未写 ARM64 `ESR_MAGIC` 导致 `MEM_WRITE_WATCH` `virtual.c:496` 写故障退化为读故障）与 `ntdll:exception`（x64 跑通 27 项专属用例至尾部 `exception.c:13148 test_KiUserApcDispatcher` 命中 Wine 11.16 `dlls/ntdll/unix/signal_arm64.c:797` 未实现 `QUEUE_USER_APC_CALLBACK_DATA_CONTEXT`；x86 另有 `signal_arm64.c:553,1372-1418` WoW64 远端 `usr1_handler` 未置 `WOW64_CPURESERVED_FLAG_RESET_STATE` 与同一 `797` 处 `FIXME`），详见 [tests/images/compat/wine/README.md](../../tests/images/compat/wine/README.md) |

### Layer 3：官方 `nodejs-x64` 实装与真机多核 TSO Litmus

| 套件 | 入口与默认参数 | 验证内容与硬约束 |
|---|---|---|
| 官方动态 `nodejs-x64` | `bazel run --config=local //tests/device -- nodejs-x64 --serial <序列号>`（默认 `node:20-slim` 与 `node:26-slim`，支持 `--image` / `--pull` / `--https-url` / `--env`） | 强制校验 `linux/amd64` 镜像平台与运行时 `process.arch === "x64"`，在容器内运行自包含 ESM 验证：版本检查、V8 JIT/BigInt 计算、WebAssembly、4 线程 `worker_threads` + `SharedArrayBuffer`/`Atomics`、`crypto` 以及自签证书回环 `https`（验证动态链接器、多线程、信号与 `/mnt/asl/opt/xta64/x64lib` 兜底链端到端可用） |
| 真机多核 TSO Litmus | `bazel run --config=local //tests/device -- tso-litmus --serial <序列号>`（默认 `--rounds 20000`、Release 构建） | 透传 `SHIM_ORDERING_ROUNDS` 运行 `runtime::tests::x64_ordering::`（强制多核，拒绝单核 `--mask`），在真机多核上验证 `Relaxed`/`StoreRelease`/`ScalarTso`/`Full` 4 级 TSO 内存序及 `LOCK`/屏障对 MP、LB、SB、IRIW 重排的约束 |

底层 `/dev/xta64` 和 Hosted 隔离探针（`execution`、`floating`、`box64-suite`，其中 `box64-suite` 含 `xta64_signal_ymm`，不替代 APK 验收）见 [tests/hosted](../../tests/hosted/README.md)。

---

## Linux ntsync 设备测试

**`/dev/ntsync`（契约见[NT 同步设备](../subsystems/kernel/capabilities.md#nt-同步设备)）分三层验证：Go 侧状态与竞态单测、在真实客体 ioctl 下跑 Linux 官方 selftests，以及补充契约与性能探针。** 这些专用测试不计入 gVisor syscall baseline。

### 测试件构建与运行

`//tests/ntsync:all_bins` 通过 `//bazel/platforms:linux_arm64_musl` 直接交叉编译三个静态 ARM64 musl ELF（官方 `ntsync.c` 不额外加优化参数，零 Docker 依赖）：

| 测试件 / 套件 | 覆盖范围 |
|---|---|
| `linux_ntsync_test` | 官方信号量、互斥量、事件、any/all、alert、唤醒、竞争与参数检查 |
| `ntsync_contract_test` | 等待中途关闭 FD、信号中断与重启、输出故障后提交、REALTIME、重复 FD、跨进程传递与实例身份 |
| `ntsync_bench_test` | 10000 次无阻塞 wait/release 配对与 4 线程共 8000 次互斥量获取的绝对耗时（设备本身无原生 `/dev/ntsync`，因此只汇报绝对成本） |
| Go 侧 `extensions/ntsync` 与 `boot` 单测 | pulse 不丢失、all 不部分获取、废弃状态、复制故障、并发取消以及 devtmpfs 装配 |

```sh
bazel build //tests/ntsync:all_bins
bazel run --config=local //tests/device -- ntsync --serial <设备序列号>
# 设备端 Go 单测（boot/decorfs 特殊节点用例需 userdebug 设备加 --root）
bazel run --config=local //tests/device -- go --serial <设备序列号> --run TestNtsync
```

运行器按 upstream 独立探针模式复用现有 rootfs 和 `runsc`，核对 TAP 输出是否完整覆盖原源码里的全部测试名——只要出现失败、漏跑、重复、多出未知项或非零退出码，一律判失败。官方时间命名空间用例依赖 `/proc/self/ns/time`，目前 gVisor 未提供该接口，所以保留原样 skip 并在报告里单独列出。注意：Go 单测用的是内存微型 EROFS，不能替代安装 APK 后的真实 `AssetSlices` 与客体 ioctl 验证。

### 测试输入来源

- 8 份固定提交（`0fcb05b72344f40806cbe810de8872f1698bf053`）的 Linux 原文件由 `bazel/overlays/remote_deps.MODULE.bazel` 中的 `@linux_ntsync_selftests` 声明，校验和锁在 [MODULE.bazel.lock](../../MODULE.bazel.lock)。
- 结果写入 `tests/build/reports/ntsync-<时间>/`，通过 `freeze.json`、`staged-elf.json` 和 `ntsync-results.json`（含 `linux_source` 摘要、TAP 覆盖与性能探针原值）绑定当次输入，原始日志存于 `logs/`。
