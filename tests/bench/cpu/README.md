# 公开 CPU 基准（`cpubench`）

用四项单线程公开基准（CoreMark、SciMark2、7-Zip 26.06 `7zzs`、SQLite `3.50.1` `speedtest1`），在同一台真机上做 `native`、`box64`、`a64:<label>` 与 `x64:<label>` 四路对照。测量方法见[性能测量方法](../../../docs/testing/performance.md)，最新实测见[普通程序成本](../../../docs/results/shim.md)。

```sh
# 可选：预先交叉编译双架构基准 ELF 与原生 Box64 对照
bazel build //tests/bench/cpu:all

# 构建 release Hosted peer 与 Go 驱动并冻结后执行（掩码须含 ≥2 个 CPU 且设备亮屏）
adb -s <真机序列号> shell svc power stayon usb
bazel run --config=rbe_run //tests/device -- cpubench \
  --serial <真机序列号> --mask c0 \
  --driver <冻结路径>/hosted-probe --peer current=<冻结路径>/hosted_peer
```

## 关键前提与参数

- **必须保持亮屏防降频**：手机息屏后大核会自动降频，导致跑分失真。命令每次开跑前都会检查 `mWakefulness=Awake`，未亮屏就直接中止；请先执行 `adb shell svc power stayon usb` 保持常亮。
- **必须给够多核，且隔离缓存**：`--mask` 至少要包含 2 个 CPU 核心——只给单核会让 `platform/asl` 永久关闭快路径，测不出正常多核表现。每次 shim 运行都从空的 `dataDir` 起步（不复用持久翻译缓存）；原生 Box64 以 `BOX64_NORCFILES=1` 运行并关闭磁盘翻译缓存，保证对照条件一致。
- **轮次安排与校验边界**：默认跑 3 轮（同一基准的四条路径紧挨着跑，偶数轮调换先后顺序，最后取中位数）。CoreMark、7-Zip `b` 和 SQLite `--verify` 均自带 CRC 或哈希自检，只要有一次非零退出或哈希不匹配就立刻中止整次测试、不跳过坏样本。注意：**SciMark2 只检查五个核都输出了成绩，程序本身不校验计算结果**。
- **常用参数**：`--peer LABEL=PATH` 可重复传入多份冻结 peer 做 A/B 对照；`--side` 和 `--bench` 可按路径或单个基准过滤；`--report <目录>` 指定输出目录（默认写入 `tests/build/reports/cpubench-<时间>/`）。
