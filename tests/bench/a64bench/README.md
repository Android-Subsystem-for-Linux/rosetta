# a64bench:rosetta a64 性能对账基准

分解式微基准,musl 静态自包含,同一份二进制既能直接在 adb shell 原生跑,也能作为客体在 rosetta 沙箱里跑,两边数字直接相除得到各维度损失。

维度:整数 ALU(cpu_int ×2 遍)、NEON(cpu_simd ×2)、顺序访存(mem_seq 1MB×4;rmw_64k/256k/1m)、系统调用握手(syscall_null=getpid ×20000)、fork 生命周期(fork_loop ×5)、页填充(page_touch 256MB×3)。

## 构建(macOS 宿主,aarch64 musl 静态)

```sh
rustup target add aarch64-unknown-linux-musl   # 一次性
cd tests/bench/a64bench
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=$(rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin/rust-lld \
  cargo build --release --target aarch64-unknown-linux-musl
# 产物:target/aarch64-unknown-linux-musl/release/a64bench
```

(macOS 默认 cc 不能当 musl 链接器,必须用 rust-lld;LLD 报 GNU-ld 专属选项错误即此问题。)

## 运行

原生侧:

```sh
adb push target/aarch64-unknown-linux-musl/release/a64bench /data/local/tmp/
adb shell /data/local/tmp/a64bench
```

沙箱侧:把同一二进制放进客体 rootfs(tests/upstream 的 arm64 rootfs  staging 同款路径),经 runsc 在容器内执行,比对同名指标。性能数据必须绑定同一 ELF、环境和运行参数，失败不能用另一轮结果替代。

## DBT 固定指令核

`a64bench dbt [迭代数] [冷块数]` 覆盖 cpu_int、rmw_run、rmw_adds、rmw_regoffset、simd_regoffset、sp_dense、ibranch_mono、ibranch_poly4、callret、call_tree、call_chain 和 cold_blocks。默认计算/分支迭代数为 1000 万；流式核最多 400 万次，RMW 足迹约 32 MiB、SIMD 约 64 MiB，实际迭代数写入结果。

CPU、流式 RMW/SIMD、表驱动间接跳转及跨调用 NZCV/LR 载荷按参考仓库的指令形状重新编码；编码由本仓 Rust 的标准 A64 汇编器产生。SP 核使用独立的 64 字节栈密集形状，不能把它的数值直接当成历史 sp_dense 的同口径结果。原生与容器必须运行同一 ELF、相同参数，并冻结 ELF 的 SHA-256。

每个核跑四轮，逐轮输出 JSONL。第一轮单列，第二至四轮取中位数；流式核在计时范围外检查全部结果，间接分支检查各目标计数，callret 检查 callee 读到的 LR 和跨调用标志。`cold_blocks` 创建默认 4096 个不同入口；当前两条指令的块低于持久缓存的 16 条门槛，首轮本地翻译，后三轮复用已发布的代码与查找结构。其他核首轮可能命中磁盘缓存，须同时留存执行端缓存目录状态。大块准备、缓存维护、清零和输出均在计时范围外；一次核调用的固定入口、返回及 callret 的最终 LR 检查包含在时间内。

保存两侧 JSONL 后执行 `python3 tests/bench/a64bench/compare_dbt.py native.jsonl guest.jsonl`。脚本要求十二个核的四轮齐全，拒绝重复记录、迭代数差异和校验值差异，输出每次操作的时延与倍数。getpid 往返、fork 和页填充继续使用现有默认基准及 `forkonly`，分别报告系统调度和 AMS 出生开销。

`run_device.py --apk APK --device SERIAL --out OUTPUT` 在已有安装时先经 `run-as` 以 debug 应用自身 UID 执行 `pm clear`，再用 `adb install -r` 覆盖安装，不卸载包；无安装时直接安装。每次显式指定 APK 都从空数据开始，避免 A/B 复用上一产物的持久缓存。清数据和安装前必须确认没有运行中的容器或 baseline。

`spinidle` 是生命周期集成输入：作为 OCI init 运行零 syscall 循环，外部在同一 sentry 中执行第二个程序，再 Pause/Resume/Stop，用于检查 Host Exec 的 task 启动和整个 Kernel 的退出闸。它用于实际 run/exec、Pause/Resume、Supervisor 更替、停止删除与同名重建验收；运行证据须绑定 APK、设备和容器记录。

`dbt-cold [块数] [热轮重复数]` 单独定位多入口调用，默认 64 个入口、热轮重复 1000 次。首轮每入口只调用一次；后三轮重复并报告实际调用总数及累计校验值。该子命令的四轮迭代数不同，应逐轮对照相同 ELF 的 native/guest 记录，不能交给要求完整十二核且所有轮次等迭代数的 compare_dbt.py。

当前数字与剩余差距见 [DBT 性能](../../../docs/dbt/performance.md)。fork指标分别报告首次Worker/executor出生与同sentry空闲stub命中；复用前清理、最终回收和PSS成本单列，不能把Android进程池命中称为原生fork性能。

`dbt-normal [轮次]` 补充四种由优化编译器生成的普通算法形状：131072 个整数排序、32768 个键的 BTreeMap 插入/查询/删除与释放合计、131072 个节点的递归树遍历和数字/字符串文本解析。输入由固定种子产生，默认五轮，轮次必须为正数；每轮输出 kernel、pass、ns 和 checksum。构造输入、复制排序输入和结果校验位于计时外，Map 业务自身的分配/释放保留在合计内。不是完整应用基准，也不替换十二个固定指令核或原上游测试。

用同一静态 ELF、相同参数交替测原生和容器，确认四项×指定轮次全部齐全、校验值一致；首轮单列，其余轮次分别保留。可以经 `run_device.py --raw dbt-normal` 启动容器侧；`--raw 'dbt-normal 30'` 用于观察有限采样结束前后的持续执行。该输出不交给要求完整十二核的 `compare_dbt.py`，较长诊断也不能替代原五轮成绩。分配密集项须同时报告合计与独立归因，不能只保留查询阶段来隐藏总耗时。

独立 Go/Rust 控制探针的 `performance` 模式另外测缓存 off/on：`indirect` 的目标来自 ADR 常量，`indirect_dynamic` 每轮从 guest 内存读取目标。动态出口优化以后一类和本基准的 `ibranch_mono`/`ibranch_poly4` 为依据；常量目标不能替代动态目标。两个探针都核对完整现场与校验值。

独立 Rust 设备探针 `dbt_probe branches [迭代数]` 通过产品 Engine 执行八种动态目标分布：1/4/64/512/1024 个密集目标、64/256 个跨页目标与 64 个跨 MiB 目标。目标来自 guest 内存，各目标累加不同值；预热后每种分布输出五轮，逐轮核对所有 GPR、NZCV、TLS 与最终 PC。映射和预热不在计时内，第一轮单列。它用于间接目标缓存的局部 A/B，不能替代同 APK 的十二核、普通算法或完整 baseline，也不能把合成分布的均值当作应用收益。
