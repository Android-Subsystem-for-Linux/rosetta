# 公开 CPU 基准（`cpubench`）

四项单线程公开基准（CoreMark、SciMark2、7-Zip 26.06 `7zzs`、SQLite `3.50.1` `speedtest1`）的 `native` / `box64` / `a64:<label>` / `x64:<label>` 同机四路对照。测量方法见[性能测量方法](../../../docs/testing/performance.md)，最新实测见[普通程序成本](../../../docs/results/shim.md)。

```sh
# 可选：预先交叉编译双架构基准 ELF 与原生 Box64 对照
bazel build //tests/bench/cpu:all

# 构建 release Hosted peer 与 Go 驱动并冻结后执行（掩码须含 ≥2 个 CPU 且设备亮屏）
bazel run --config=rbe_run //tests/device -- cpubench \
  --serial <真机序列号> --mask c0 \
  --driver <冻结路径>/hosted-probe --peer current=<冻结路径>/hosted_peer
```

常用参数：

- `--peer LABEL=PATH`：可重复传入多份冻结 peer 做 A/B 对照。
- `--side` / `--bench`：按路径或单个基准过滤；默认 3 轮（偶数轮反转顺序，汇总取中位数）。
- `--report <目录>`：指定报告输出目录（默认 `tests/build/reports/cpubench-<时间>/`）。
