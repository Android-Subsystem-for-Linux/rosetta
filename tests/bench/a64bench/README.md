# a64bench:rosetta a64 性能对账基准

容器集成与端到端基准，musl 静态自包含，同一份二进制可在 adb shell 原生运行或作为 guest 运行。两侧相除得到该执行条件下的总体损失；纯 DBT 优化使用[分层性能规范](../../../docs/development/performance.md)定义的产品 Engine 对照。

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

容器侧:把同一二进制放进客体 rootfs(tests/upstream 的 arm64 rootfs staging 同款路径),经 Mac runsc 和 Android Provider 在容器内执行,比对同名指标。OCI bundle 保留本机,文件系统输入仍位于设备。性能数据必须绑定同一 ELF、环境和运行参数，失败不能用另一轮结果替代。

## 固定指令核的容器集成测量

`a64bench dbt [迭代数] [冷块数]` 覆盖 cpu_int、rmw_run、rmw_adds、rmw_regoffset、simd_regoffset、sp_dense、ibranch_mono、ibranch_poly4、callret、call_tree、call_chain 和 cold_blocks。默认计算/分支迭代数为 1000 万；流式核最多 400 万次，RMW 足迹约 32 MiB、SIMD 约 64 MiB，实际迭代数写入结果。

CPU、流式 RMW/SIMD、表驱动间接跳转及跨调用 NZCV/LR 载荷按参考仓库的指令形状重新编码；编码由本仓 Rust 的标准 A64 汇编器产生。SP 核使用独立的 64 字节栈密集形状，不能把它的数值直接当成历史 sp_dense 的同口径结果。原生与容器必须运行同一 ELF、相同参数，并冻结 ELF 的 SHA-256。

每个核跑四轮，逐轮输出 JSONL。第一轮单列，第二至四轮取中位数；流式核在计时范围外检查全部结果，间接分支检查各目标计数，callret 检查 callee 读到的 LR 和跨调用标志。`cold_blocks` 创建默认 4096 个不同入口；当前两条指令的块低于持久缓存的 16 条门槛，首轮本地翻译，后三轮复用已发布的代码与查找结构。其他核首轮可能命中磁盘缓存，须同时留存执行端缓存目录状态。大块准备、缓存维护、清零和输出均在计时范围外；一次核调用的固定入口、返回及 callret 的最终 LR 检查包含在时间内。

保存两侧 JSONL 后执行 `python3 tests/bench/a64bench/compare_dbt.py native.jsonl guest.jsonl`。脚本要求十二个核的四轮齐全，拒绝重复记录、迭代数差异和校验值差异，输出每次操作的时延与倍数。getpid 往返、fork 和页填充继续使用现有默认基准及 `forkonly`，分别报告系统调度和 AMS 出生开销。

`run_device.py --apk APK --device SERIAL --out OUTPUT` 在已有安装时先经 `run-as` 以 debug 应用自身 UID 执行 `pm clear`，再用 `adb install -r` 覆盖安装，不卸载包；无安装时直接安装。每次显式指定 APK 都从空数据开始，避免 A/B 复用上一产物的持久缓存。清数据和安装前必须确认没有运行中的容器或 baseline。release 包不可 `run-as`：先用同一 ELF 经 debug 包布置 rootfs，再以同签名 release 包 `install -r` 覆盖，然后加 `--staged` 运行；`identity.json` 记录 `debuggable` 与 `rootfs_staged_earlier`。

安装后先打开主界面并核实 Supervisor 可连接。厂商 ROM 拒绝从后台启动前台服务或历史 bad-process 状态属于接入失败，guest 未执行时不记为耗时；确认没有活动负载后可 force-stop 并重新打开。保留失败记录，恢复后另开结果目录，不修改产品启动策略来换成绩。

`spinidle` 是生命周期集成输入：作为 OCI init 运行零 syscall 循环，外部在同一 sentry 中执行第二个程序，再 Pause/Resume/Stop，用于检查 Host Exec 的 task 启动和整个 Kernel 的退出闸。它用于实际 run/exec、Pause/Resume、Supervisor 更替、停止删除与同名重建验收；运行证据须绑定 APK、设备和容器记录。

`dbt-cold [块数] [热轮重复数]` 单独定位多入口调用，默认 64 个入口、热轮重复 1000 次。首轮每入口只调用一次；后三轮重复并报告实际调用总数及累计校验值。该子命令的四轮迭代数不同，应逐轮对照相同 ELF 的 native/guest 记录，不能交给要求完整十二核且所有轮次等迭代数的 compare_dbt.py。

fork 指标分别报告首次 Worker/executor 出生与同 sentry 空闲 stub 命中；复用前清理、最终回收和 PSS 成本单列，不能把 Android 进程池命中称为原生 fork 性能。

## 完整算法与执行条件

`syscall-null [调用次数] [轮次]` 是独立的 getpid 往返 stress，缺省每轮200000次、五轮；计算体只有原始 syscall 和结果累加。分配、校验与输出在计时外，首轮单列，报告绝对耗时、每调用成本和样本范围。这测量整条系统调用链路，不把它拆成未经计量的 Sentry/桥接占比；不能与独立 Engine 的空任务成本相减。

`dbt-normal [轮次]` 补充四种由优化编译器生成的普通算法形状：131072 个整数排序、32768 个键的 BTreeMap 插入/查询/删除与释放合计、131072 个节点的递归树遍历和数字/字符串文本解析。输入由固定种子产生，默认五轮，轮次必须为正数；每轮输出 kernel、pass、ns 和 checksum。构造输入、复制排序输入和结果校验位于计时外，Map 业务自身的分配/释放保留在合计内。不是完整应用基准，也不替换十二个固定指令核或原上游测试。

`dbt-normal [轮次] [all|sort|ordered_map|recursive_tree|text_parser]` 可只执行指定算法，未知名字报错；缺省 `all`。各模式仍构造相同输入，选择判断在计时外。它用于诊断连续和混合执行条件，例如 `dbt-normal 30 recursive_tree`；单项运行仍不自动满足纯 DBT 的条件匹配。两侧使用同一个 ELF 与同一选择，重新编译后的 ELF 不能继承旧产物身份。

用同一静态 ELF、相同参数交替测原生和容器，确认四项×指定轮次全部齐全、校验值一致；首轮单列，其余轮次分别保留。可以经 `run_device.py --raw dbt-normal` 启动容器侧；`--raw 'dbt-normal 30'` 用于持续执行诊断。该输出不交给要求完整十二核的 `compare_dbt.py`，较长诊断也不能替代原五轮成绩。完整 BTreeMap 保留分配和释放总成本；预分配/只查询版本是另一项隔离输入，分别报告，不互相替代。

独立 Go/Rust 控制探针的 `performance` 模式另外测缓存 off/on：`indirect` 的目标来自 ADR 常量，`indirect_dynamic` 每轮从 guest 内存读取目标。动态出口优化以后一类和本基准的 `ibranch_mono`/`ibranch_poly4` 为依据；常量目标不能替代动态目标。两个探针都核对完整现场与校验值。

独立 Rust 设备探针 `dbt_probe branches [迭代数]` 通过产品 Engine 执行八种动态目标分布：1/4/64/512/1024 个密集目标、64/256 个跨页目标与 64 个跨 MiB 目标。目标来自 guest 内存，各目标累加不同值；预热后每种分布输出五轮，逐轮核对所有 GPR、NZCV、TLS 与最终 PC。映射和预热不在计时内，第一轮单列。它用于间接目标缓存的局部 A/B，不能替代同 APK 的十二核、普通算法或完整 baseline，也不能把合成分布的均值当作应用收益。

## 纯 DBT：产品 Engine 与原生算法

`dbt_probe algorithms <CPU> [轮次]` 不启动 Sentry，不安装 APK。原生与 Engine 在同一进程交替执行相同机器码，共享同一 memfd 数据页；两条执行线程均确认指定单核亲和性和 nice=0。使用产品 workspace 对应的 debug/release Cargo profile 与项目固定 NDK 构建，不用独立 Cargo 包的默认配置代替。

当前输入集为空任务加五种算法各三个规模，共 16 种输入。原生原字节放在固定代码地址，两路共用数据和栈的虚拟、物理地址；原生跳板以标准 BLR/RET 配对调用计算体，驱动成本保留。不能混用此前布局的原生对照。

| 输入 | 工作量 |
|---|---|
| 空任务 | 只返回，用于记录一次 Engine 入场、终止和退场的固定成本；原生过短可能记录为0，不报告无意义的原生倍数 |
| 递归树 | 原 a64bench traverse 的完整 140 字节与同源调用驱动；每批40遍 |
| 单链/四链索引追逐 | LCG 全周期的节点索引；每链每批1048576步，区分依赖延迟与并行访存 |
| 顺序扫描 / 寄存器步长扫描 | 每批4194304个值；分别用原生写回寻址和LDR加寄存器步长更新 |

原生代码逐字节映射到固定地址0x10000，与guest逻辑代码地址相同；复制前拒绝需要重定位的指令或外部分支，地址不可用直接报错。两路使用相同虚拟及物理数据和栈页，栈在计时前重置；原生跳板以标准BLR/RET配对调用计算体。原生跳板与每批一次Engine边界均保留在计时内。

非空输入分别使用8192、131072、262144个24字节节点。每批末尾仅有一个供本地探针收尾的 SVC，计算体无 SVC，也不转交 gVisor。首次执行单列；预热至少24批，并要求连续64整批的全部入口契约版本不变，最多320批，未稳定则失败。随后交替测量，结束后再次核对全部版本；元数据保留实际预热数和 `contract_scope=all`。返回后立即记录墙钟时间，再读取实际执行 TID 的 CPU 时间；结果、应保留的寄存器/向量/NZCV/TLS、源码与发射元数据均在计时外检查，全部测量结束后才输出。原生空任务可能低于墙钟或线程CPU时钟的分辨率而记录为0，保留原值，不计算倍数。

一次进程包含全部16种输入及其预热，工具以1800秒防挂起守护覆盖整套测量，并将该值写入身份记录；它不限制计时样本，也不是gVisor测试时限。未执行完的测量保留原始退出码和输出，整套重新执行到新目录，不拼接其他轮次的结果。

```sh
python3 tests/bench/a64bench/run_algorithms.py \
  --device <真机> --binary <同源码构建的dbt_probe> --profile release \
  --cpu 7 --cpu 0 --passes 12 --repetitions 2 --out <新结果目录>
```

CPU 编号必须按设备选择。脚本保留每次输出、覆盖、checksum、源码身份、首轮/稳态、墙钟/线程 CPU 时间和样本范围；任一实际条件不符则失败。空任务包含一次新任务入场与本地终止，不是每次 guest syscall 的成本，不盲目从其他算法中相减；独立 Engine 成绩不转记为 APK 或端到端成绩。
