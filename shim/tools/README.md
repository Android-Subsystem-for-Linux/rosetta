# shim 测试与诊断工具

设计见 [shim 概览](../../docs/shim/overview.md)。设备工具都不安装 APK；设备规则（串行、不在容器或 baseline 运行时实验）见[测试](../../docs/development/testing.md)。

| 命令 | 内容 |
|---|---|
| `./gradlew :shim:check --warning-mode fail` | 宿主 `cargo test` 与 ABI 一致性检查；根 `qualityCheck` 另含 Android Clippy |
| `bash shim/tools/device-tests.sh SERIAL REPORT MASK [--release \| --binary PATH] [--no-emission] [--env NAME=VALUE] [TEST_ARGS...]` | 构建库测试或复用指定的冻结二进制，在真机执行并取回发射物，用 `inspect-emission.py` 检查全部实际发射字节，完全相同的机器码复用解码结果，原始发射文件全部保留；测试参数原样传给测试二进制。报告保留原始发射物 `emission.tar.gz` 与检查结论 `emission-inspection.json`，反汇编在临时目录展开、检查后删除。`--no-emission` 只跳过文件捕获与反汇编，仍执行全部测试及产物结构断言，用于完整 correctness 回归 |
| `bash shim/tools/hosted-tests.sh SERIAL REPORT ROOTFS [MASK] [--remote-dir PATH] [--timeout DURATION] [--env NAME=VALUE ...] -- PROG ARGS` | Go Sentry/appfs 与 shim Executor 运行调用方提供的普通 rootfs 程序，见 [hosted-tests](hosted-tests/README.md)。`--remote-dir` 复用指定的 `/data/local/tmp/rosetta-shim-hosted.*` 目录并保留其中 dataDir，供跨进程暖缓存验证；调用方负责最终回收 |
| `bash shim/tools/queue-tests.sh`、`syscall-tests.sh`、`control-tests.sh` | 与未修改的 Go contextQueue、syscall 线程、控制驱动真实互通，见 [queue-tests](queue-tests/README.md)、[syscall-tests](syscall-tests/README.md) |
| `python3 shim/tools/abi/generate.py [--check]` | 从 Go systrap 声明重新生成 `runtime::abi` 共享布局 |

Hosted 需要逐产物分析热点时，用 `cargo build --release --example hosted_peer --features emission` 构建诊断 peer，并在执行环境设置 `SHIM_EMIT_DIR`；默认构建和 `hosted-tests.sh` 不启用该 feature。捕获实现位于测试目录，不进入生产编译指纹，也不会把整棵测试树或第三方测试依赖带入诊断二进制。性能结论必须绑定同轮 maps、发射物和输入 SHA，不能把诊断构建的时间直接当作默认 release 成绩。

库测试中显式忽略（`#[ignore]`）的项需在支持的设备上单独执行：

| 测试 | 内容 |
|---|---|
| `runtime::tests::interrupt::every_reachable_runtime_transition_pc_preserves_supported_state` | 入退场每个 PC 的真实 pipe 通知 |
| `runtime::tests::native::control::every_reachable_native_dispatch_and_target_prefix_pc_handles_a_real_pipe_notice` | 分派器与衔接前缀每个 PC |
| `runtime::tests::dit` | 需要 HWCAP 提供 DIT |
| `runtime::tests::atomic`、`runtime::tests::rmw` 中标注的项 | 需要真实 LSE |
| `runtime::tests::hosted::algorithms::actual_engine_algorithm_probe` | DBT 层算法测量，方法见 [a64bench](../../tests/bench/a64bench/README.md#纯-dbt产品-engine-与原生算法) |

x64 控制流、入口标志与操作数提交的真实通知：

```bash
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_control::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_flags::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_operands::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_memory_binary::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_regions::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_simd::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_simd::faults::lse --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_simd::lanes::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_simd::shifts::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_simd::multiply::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_sequence::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_conditions::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_conditions::cmov::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_string_segments::notification --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_jump::notification --ignored
```

x64 多核内存序（策略见 [docs/shim/codegen.md](../../docs/shim/codegen.md#x64-内存序)）：

```bash
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_ordering:: --include-ignored
```

默认用例检查 fence 与 LOCK 序列禁止的 MP、LB、SB 结果。两个诊断只报告计数：普通 x64 序列中 TSO 所禁止的结果出现的次数，以及原生 A64 紧循环中 LB 的四种观察结果。微架构未暴露弱序时计数可以为零，不能据此证明 x64 或宿主提供 TSO。

`--release` 或 `--binary PATH` 放在测试过滤参数前。这些命令必须串行；硬件执行断点只定位原代码PC，再送达真实pipe通知，不修改通用寄存器或指令。无法到达的词单独记录，不计为通过。`--binary` 用于让多核与不同测试集复用同一个已保存产物，报告仍记录实际二进制SHA。

默认测试中的逐词 BRK 恢复把不可达注入点单独计数，不算通过。

x64 原子操作的完整设备诊断：

```bash
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_atomic --include-ignored
```

包括各指令族的真实通知、`x64_atomic_interop` 的原生 CASPAL 对齐检查，以及硬件断点控制的普通 MOV 竞争：在实际提交词前暂停原子线程，让另一个执行线程完成字段内或邻接字节的普通写入，再检查两种合法串行顺序与完整 Frame。同一原生原子范围内，普通写者先完成；跨范围时，确认普通写者已经等待运行时发布的排他状态，再恢复原子线程，普通写者随后完成。等待超时不能当作原子语义通过。跨 16 字节的已知限制见[原子访存](../../docs/shim/codegen.md#x64-原子访存)。

条件查询的成本与布局诊断：

```bash
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_flags::cost::incoming_condition_cost --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK x64_flags::cost::incoming_layout_cost --ignored
```

成本探针分列编译、发布、每种记录首次进场、稳态墙钟和线程 CPU 时间。每次进场执行64个条件查询，输入复位与入退场包含在执行计时内；空入退场单列，不相减。编译/发布对每个条件只测一次，各记录行中的相同值不能当作重复样本。布局探针只改变恒真分支跳过的 MOV 数量，实际执行的查询与寄存器结果相同。两者都是独立原生测试进程内的机制诊断，没有原生 x64 或 Box64 对照，不代表普通程序性能；`--release` 和 CPU 掩码必须单独记录。

原生C ABI与执行端入退场的独立成本诊断（单核、非整程序）：

```bash
bash shim/tools/device-tests.sh SERIAL REPORT 80 --release --env SHIM_BENCH_CPU=7 boundary_cost::boundary_cost_probe --ignored
```

CPU编号必须对应显式掩码；`--env`可重复，变量只传给本次设备测试进程。该探针分别测A64/x64的空片段与1、64、4096轮加减分支，记录原生与执行端的墙钟成本，包含输入复位与入退场，没有从结果扣除空交接。x64经可达扫描生成区域，参照是同输入的A64算法，未包含原版Box64；不能替代完整DBT协议、系统调用或整程序测量。

SIMD掩码与点积内核的同地址输入对照：

```bash
bash shim/tools/device-tests.sh SERIAL REPORT MASK --release --env SHIM_BENCH_CPU=CPU x64_simd::lanes::cost --ignored
bash shim/tools/device-tests.sh SERIAL REPORT MASK --release --env SHIM_BENCH_CPU=CPU x64_simd::multiply::dot::cost --ignored
```

掩码内核逐轮提取掩码、累计校验并翻转向量，结果绑定真实迭代数。原生A64与shim x64共用输入的实际地址，24批预热后交替采16批；编译、发布、分配、校验和导出在计时外，输入复位与调用边界仍计时。

点积内核读取两组实际数组，执行PMADDWD/PADDD并写回结果。8批预热后轮换采集16批原生A64、插入DMB的原生对照模型和shim x64，三路输入地址与数据相同；输出反值初始化和校验在计时外。模型每轮插入4条DMB，输出另有2条，只用于检查围栏成本，不能直接相减作为shim各段的精确归因。两项诊断都没有Box64或整程序对照，不能据此宣布项目整体接近原生。

## x64rt 静态与动态启动纵切片

先构建 Box64 兼容层加 shim gate 的动态 A64 glibc `rosetta` 与原始 x64 测试输入，再用普通 Hosted rootfs/execve 路径运行。A64 运行库只放在 `/sys/kernel/x64rt/lib/`，不复制 x64 运行库：

```bash
python3 shim/x64rt/tools/build-test-input.py tests/build/x64rt
bash shim/tools/hosted-tests.sh SERIAL REPORT_D tests/build/x64rt/rootfs MASK -- /rosetta /dynamic
bash shim/tools/hosted-tests.sh SERIAL REPORT_A tests/build/x64rt/rootfs MASK -- /rosetta /guest
bash shim/tools/hosted-tests.sh SERIAL REPORT_B tests/build/x64rt/rootfs MASK -- /rosetta /bss
bash shim/tools/hosted-tests.sh SERIAL REPORT_BRK tests/build/x64rt/rootfs MASK -- /rosetta /brk
bash shim/tools/hosted-tests.sh SERIAL REPORT_CLONE tests/build/x64rt/rootfs MASK -- /rosetta /clone-stack
bash shim/tools/hosted-tests.sh SERIAL REPORT_YMM tests/build/x64rt/rootfs MASK -- /rosetta /signal-ymm
```

`/dynamic` 是 Box64 原版动态 `test01`，预期退出 0 并输出 `Hello x86_64 World!`；`/guest` 预期退出 37 并输出 `x64rt static write: ok`；`/bss` 预期退出 38 并输出 `x64rt bss write: ok`；`/brk` 用于诊断 Box64 原生 program break 与旧 x64rt ELF 尾页规则的差异，当前不能记为通过；`/clone-stack` 的普通 clone 自定义栈已通过；clone3 当前由 Box64 返回 ENOSYS，不能记为通过。`/signal-ymm` 在新 gate 与原版 Box64 解释器对照中均失败，保留为诊断输入，不记为信号验收。

x64rt 使用 Box64 的装载、A64 库 wrapping 和 Linux ABI 兼容层，shim 负责全部 x64/A64 指令执行。产品 binfmt 的 `x64rt` 规则把 x86_64 ELF 交给它执行（`core/pkg/sentry/boot/system_formats_arm64.go`），资源随 APK 发布在 `core/assets/files/x64rt/`。原版 CTest 34/34 已验证；完整普通软件、信号、回调、线程和生命周期仍未验收。

完整原版 CTest 的清单由现有 `tests/box64/runner.py` 冻结，suite 工具按同一清单和参考输出串行执行：

```bash
python3 tests/box64/runner.py --list --result-dir tests/build/box64-gate-manifest
python3 shim/x64rt/tools/build-test-input.py tests/build/x64rt-suite \
  --manifest tests/build/box64-gate-manifest/manifest.json
python3 shim/x64rt/tools/run-box64-suite.py --device SERIAL \
  --manifest tests/build/box64-gate-manifest/manifest.json \
  --rootfs tests/build/x64rt-suite/rootfs \
  --output tests/build/reports/box64-official
```

suite 按清单里每项测试的 `ENVIRONMENT` 属性把上游 CTest 环境变量（如 `BOX64_DYNAREC_FASTNAN=0`）传给 guest 和执行端进程；清单中的 `BOX64_LD_LIBRARY_PATH` 是宿主路径，运行器改用 guest 内的 `/box64/x64lib`。

当前 34 项全部 exit 0 且参考输出逐字节一致。suite 的 `summary.json` 保存每项退出码、参考比较、命令和 rootfs SHA-256；测试使用的 `box64/x64lib` 是 Box64 上游自带的未 wrapped 模拟库，不是 x64 glibc 主路径。

`hosted-tests.sh --emission` 额外启用 Artifact 捕获并在报告中保存 `emission.tar.gz`；每份 `.address` 记录入口、实际执行地址和代码长度，用于把 simpleperf 的匿名生成码热点映射回 `.code/.source/.points`。该模式改变冷编译与 I/O 成本，只用于归属分析，不用于性能计时。
