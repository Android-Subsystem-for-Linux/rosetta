# 公开 CPU 基准（`cpubench`）

四项单线程公开基准（CoreMark、SciMark2、7-Zip 26.06 `7zzs`、SQLite `3.50.1` `speedtest1`）的 `native` / `box64` / `a64:<label>` / `x64:<label>` 同机四路对照。测量方法见[性能测量方法](../../../docs/testing/performance.md)，最新实测见[普通程序成本](../../../docs/results/shim.md)。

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

- **亮屏防降频**：息屏后大核降频，命令每次运行前校验 `mWakefulness=Awake`（否则中止）；请先执行 `adb shell svc power stayon usb` 保亮屏。
- **多核与缓存隔离**：`--mask` 至少包含 2 个 CPU（单核会触发 `platform/asl` 永久关闭快路径）；每次 shim 运行使用空 `dataDir`（不复用持久翻译缓存），原生 Box64 以 `BOX64_NORCFILES=1` 运行且关闭磁盘翻译缓存。
- **轮次与校验边界**：默认 3 轮（同基准各路径紧邻运行、偶数轮反转顺序，汇总取中位数）；CoreMark、7-Zip `b` 与 SQLite `--verify` 均自检 CRC/哈希（任一退出非零或哈希不一致整次停止、不跳过样本），**SciMark2 仅检查五个核均输出成绩，程序本身不校验计算结果**。
- `--peer LABEL=PATH`：可重复传入多份冻结 peer 做 A/B 对照；`--side` / `--bench` 可按路径或单基准过滤；`--report <目录>` 指定输出目录（默认 `tests/build/reports/cpubench-<时间>/`）。
