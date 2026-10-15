# AArch64 控制流候选实验

比较目标解析的汇编序列和空间成本，**不代表 APK 或完整 DBT 的速度**。不安装应用、不修改内核或产品配置。

| 程序 | 测量范围 | 不包含什么 |
|---|---|---|
| `lookup` | 同一驱动循环、两枚临时寄存器、上下文基址加载、目标体、完整目标 checksum 与 NZCV | guest→canonical 的寄存器别名归还、源码核对、故障回译、首次翻译 |
| `returns` | 原生 BL/RET，与检查逻辑 LR、SP、深度的返回栈模型 | 区域内联、128 项溢出路径、信号、现场别名和产品调度 |
| `space` | guest 窗口与索引表的同时预留、实际驻留页、页表成本 | App 全部映射、Android 内存压力与产品回收 |

`lookup hash` 精确复刻当前 1024 项缓存的命中序列，但未命中使用紧凑指针表，**没有复刻产品两级 radix 慢路径**；它是索引模型，不是产品引擎基准。`dense_proven` 不检查目标范围/对齐，`sparse_proven` 还省去 acquire；仅用于测量前提成立时的下界，不能直接用于产品。

`gateway` 使用四字节 B 入口，`gateway_bti` 使用 BTI+B；只有后者包含 BTI 指令成本。本实验没有启用 `PROT_BTI`，不验证硬件强制执行。`affine` 的固定槽只装入三条已知指令，不证明任意 guest 指令可放入固定槽。PIC 的命中使用直接 B；预测 PC 从上下文读取，与产品中即时常量和内联布局的成本不同。

## 运行

需要已有 Android arm64 真机、4 KiB 页、Python 3、ADB 与 NDK。显式选择设备上的大核/小核编号；双线程使用 `--cpu` 和相邻的前一个 CPU。无需 root。构建是 **NDK `-O3 -g0` 独立可执行文件**，不存在 debug/release APK。

```sh
python3 tests/bench/a64dispatch/run.py \
  --device SERIAL \
  --clang "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android26-clang" \
  --out /tmp/a64dispatch \
  --cpu 7 --small-cpu 0 --full
```

`--suite lookup|returns|space` 只运行指定部分。`--pmu` 额外调用设备的 simpleperf；权限或事件不可用会报错，不能把没有硬件计数的结果解释为已证明缓存层级。每次只测一个硬件事件，避免计数器复用漏计。

所有操作按顺序执行。不要同时运行 baseline 或其他 CPU 压力程序。未锁频，保留原始样本，不按单次最小值宣布收益。

## 输入与结果

目标来自内存，涵盖单目标、四目标循环、随机分布、90% 单目标、512/1024/8192 个密集目标、跨页目标、较大的代码足迹和双线程。随机种子固定，65536 项序列循环复用。各目标累加不同值，逐轮核对 checksum；解析序列和驱动不修改 NZCV，退出时核对标志。

分配、表初始化、代码生成、I-cache 同步和线程建立均在 lookup 计时外。每组四轮，第一轮保留，后三轮取中位数；两次执行顺序相反。第一轮是查找/硬件缓存的初始状态，**不是 guest 冷翻译时间**。冷翻译与真实 guest 性能使用现有 [a64bench](../a64bench/README.md) 和产品 Engine 探针验证。

输出目录包含可执行文件、源码/输入身份、原始 JSONL 和可选 PMU 日志。PMU 覆盖整个进程，含准备与退出；长循环可降低但不能消除固定部分的占比。`space` 用 mincore 数驻留页，VmPTE 统计页表；VmRSS 小幅差值可能受内核延迟记账影响。

`returns` 的深度为 1/4/16/64；同时核对逻辑 LR、SP、NZCV、计数归零和 checksum。这个刻意短的调用体用于暴露机制成本，不能把其倍数转记给普通递归程序。

方案与结论见[控制流研究](../../../docs/dbt/dispatch/design.md)和[独立测量](../../../docs/dbt/dispatch/measurements.md)。
