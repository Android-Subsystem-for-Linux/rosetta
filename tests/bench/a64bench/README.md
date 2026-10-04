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

沙箱侧:把同一二进制放进客体 rootfs(tests/upstream 的 arm64 rootfs  staging 同款路径),经 runsc 在容器内执行,比对同名指标。建议沙箱侧加 120s 超时;fork_loop 可能撞上已知非确定性挂起,届时 fork/页填充数字取自 asm 版交叉验证轮。

## 2026-09-29 基线数字(重构前)

整数 ≈1.0-1.6x;NEON ≈8.5x;小足迹 RMW 5-12x;16MB 足迹 RMW ≈900x(病理);getpid ≈1600x(206µs);fork ≈3100x(770ms);页填充 ≈16x。重构后复跑对账,fork 地板(AMS 进程创建主导)与翻译税分开陈述。

## DBT 固定指令核

`a64bench dbt [迭代数] [冷块数]` 覆盖 cpu_int、rmw_run、rmw_adds、rmw_regoffset、simd_regoffset、sp_dense、ibranch_mono、ibranch_poly4 和 callret。默认计算/分支迭代数为 1000 万；流式核最多 400 万次，RMW 足迹约 32 MiB、SIMD 约 64 MiB，实际迭代数写入结果。

CPU、流式 RMW/SIMD、表驱动间接跳转及跨调用 NZCV/LR 载荷按参考仓库的指令形状重新编码；编码由本仓 Rust 的标准 A64 汇编器产生。SP 核使用独立的 64 字节栈密集形状，不能把它的数值直接当成历史 sp_dense 的同口径结果。原生与容器必须运行同一 ELF、相同参数，并冻结 ELF 的 SHA-256。

每个核跑四轮，逐轮输出 JSONL。第一轮单列，第二至四轮取中位数；流式核在计时范围外检查全部结果，间接分支检查各目标计数，callret 检查 callee 读到的 LR 和跨调用标志。`cold_blocks` 创建默认 4096 个不同入口，报告首次取用与后三轮缓存命中。首轮可能命中磁盘缓存，只有同时留存执行端缓存目录状态，才能区分冷编译和持久缓存加载。大块准备、缓存维护、清零、全量 backing 校验和输出均在计时范围外；一次核调用的固定入口、返回及 callret 的最终 LR 检查包含在时间内。

保存两侧 JSONL 后执行 `python3 tests/bench/a64bench/compare_dbt.py native.jsonl guest.jsonl`。脚本要求十个核的四轮齐全，拒绝重复记录、迭代数差异和校验值差异，输出每次操作的时延与倍数。getpid 往返、fork 和页填充继续使用现有默认基准及 `forkonly`，分别报告系统调度和 AMS 出生开销。

`spinidle` 是生命周期集成输入：作为 OCI init 运行零 syscall 循环，外部在同一 sentry 中执行第二个程序，再 Pause/Resume/Stop，用于检查 Host Exec 的 task 启动和整个 Kernel 的退出闸。它只经过编译，不能把编译成功算成生命周期验收。

`dbt-cold [块数] [热轮重复数]` 单独定位多入口调用，默认 64 个入口、热轮重复 1000 次。首轮每入口只调用一次；后三轮重复并报告实际调用总数及累计校验值。该子命令的四轮迭代数不同，应逐轮对照相同 ELF 的 native/guest 记录，不能交给要求完整十核且所有轮次等迭代数的 compare_dbt.py。

2026-10-02：已按用户允许的针对性范围运行 100000 次/64 块的 debug 产品诊断，十核四轮及全部 backing 校验通过。product Rust 为未优化 dev，ELF 为 release；另延长多入口热轮定位成本。证据在 perf-probe-001，尚未形成正式性能验收。历史 Apple Silicon 地板与 Android 实测环境不同，不能仅凭核名宣布达到计划中的历史数值；完整 baseline 当前仍禁止运行。
