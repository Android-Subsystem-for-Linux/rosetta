# 公开 CPU 基准

用四个公开的单线程基准比较普通程序的执行成本。CoreMark、SciMark2 与 SQLite speedtest1 由同一份源码分别编成 A64 与 x86_64 glibc ELF，7-Zip 直接使用官方 26.06 预编译的双架构静态 ELF（`7zzs`），在同一台真机、同一组 CPU 上运行四条路径：

| 路径 | 运行方式 |
|---|---|
| `native` | A64 ELF 直接运行（动态 ELF 由 Debian glibc 的 loader 启动，静态 ELF 如 7-Zip `7zzs` 直接执行） |
| `box64` | x86_64 ELF 由原版 Box64 运行，使用默认配置（`BOX64_NORCFILES=1`），关闭磁盘翻译缓存 |
| `a64:LABEL` | A64 ELF 经 Go Sentry/decorfs 与指定的 shim Hosted peer 运行 |
| `x64:LABEL` | x86_64 ELF 经 Go Sentry/decorfs、xta64 与指定的 shim Hosted peer 运行 |

原版 Box64 对照直接由 Bazel 从与产品 `xta64` 同提交的 `@box64_src//:box64_native` 构建，运行库复用 `@guest_glibc`。Hosted 路径是独立驱动与执行器，不是 APK，见 [hosted-tests](../../shim-device/hosted-tests/README.md)。

## 基准

| 名称 | 源码 | 参数 | 成绩 | 正确性 |
|---|---|---|---|---|
| CoreMark | eembc/coremark `96a71e4` | `0x0 0x0 0x66 0 7 1 2000`：官方性能运行，迭代数自动定标 | iterations/s，越大越好 | 程序自检 list、matrix、state 的 CRC；运行不足 10 秒判为无效；种子 CRC 各路径一致 |
| SciMark2 | NIST 的 ANSI C 版 `scimark2_1c.zip` | 默认，每个核至少 2 秒 | Composite MFlops，越大越好 | 只检查五个核都输出成绩，程序本身不校验计算结果 |
| 7-Zip | 7-Zip 26.06 官方预编译静态二进制 `7zzs`（`7z2606-linux-{arm64,x64}.tar.xz`） | `b 1 -mmt1 -md22`：单线程、4 MiB 字典的 LZMA 压缩与解压 | 总 MIPS，越大越好 | 程序核对解压数据的 CRC，出错时报告 `ERROR` |
| SQLite speedtest1 | SQLite 3.55.0 合并源码与同版本 `test/speedtest1.c` | `--memdb --size 100 --verify` | TOTAL 秒，越小越好 | `--verify` 对全部查询结果求哈希，各路径、各轮必须一致 |

四个程序都由根 [MODULE.bazel](../../../MODULE.bazel)（`remote_deps` 锁定 SHA-256 至 `MODULE.bazel.lock`）与 [tests/bench/cpu/BUILD.bazel](BUILD.bazel) 声明式拉取：CoreMark、SciMark2 与 SQLite speedtest1 经 Bazel `@ndk_tools` Clang/LLD（`-O2`）配合 `@linux_arm64_gnu_sysroot` 与 `@linux_x86_64_gnu_sysroot` 交叉编译为 `aarch64-unknown-linux-gnu` 与 `x86_64-unknown-linux-gnu` ELF，7-Zip 直接提取官方 26.06 预编译双架构静态二进制 `7zzs`（零源码编译、零 `libstdc++.so.6` 运行库依赖；整套基准零 `make`/外部脚本，支持 RBE 并发构建）。成绩都是程序自己计时的计算区间，不含进程启动和 Hosted 装配。

## 构建与运行

只需 `adb` 与连接设备（全部双架构基准 ELF、`@box64_src//:box64_native` 与 `@guest_glibc` 均由 `cpubench` 命令自动经 Bazel 构建与推送）：

```sh
# 可选：仅预先交叉编译全部双架构 ELF 与原生 Box64 对照
bazel build --config=rbe //tests/bench/cpu:all
```

shim 路径需要 release 的 Hosted peer 与 Go 驱动，构建方式与 `bazel run --config=local //tools/device -- hosted ...` 相同（见 [tools/device](../../../tools/device/src/asl_device/runtime/hosted.py)）：peer 由 `//runtime/core/shim:hosted_peer`（`android_release`）产出，驱动由 `//tests/shim-device/hosted-tests:hosted_probe` 按 `android/arm64`、CGO 构建，不带 `asl_mobile_assets` 标签。A/B 对照时把各版本的 peer 复制到 `tests/build/reports/` 下冻结，分别传入。

```sh
bazel run --config=rbe_run //tools/device -- cpubench --serial <真机序列号> --mask c0 \
  --driver <目录>/hosted-probe --peer current=<冻结的 hosted_peer>
```

`--peer LABEL=PATH` 可以重复，默认路径是 `native`、`box64` 加每个 peer 的 `a64:LABEL` 与 `x64:LABEL`；`--side` 与 `--bench` 可以重复，用于只测其中一部分。默认 3 轮。结果目录缺省为 `tests/build/reports/cpubench-<时间>`，`--report` 可指定新目录。

- 每轮在每个基准内让各路径紧邻运行，偶数轮反转先后，降频和温度对各路径的影响对称。
- 每次 shim 运行都用空的 dataDir，不复用上一次的持久翻译缓存；Box64 同样不用磁盘缓存。
- 所有路径用同一个 `taskset` 掩码。掩码至少包含两个 CPU，否则 `platform/asl` 按单核配置关闭快速路径。
- 设备必须亮屏：息屏后大核会降频。测量命令每次运行前检查 `mWakefulness=Awake`，否则停止；可以用 `adb shell svc power stayon usb` 保持亮屏。
- 任一路径退出非零、成绩缺失或校验值与其他样本不同，整次测量停止，不跳过样本。

报告目录保存 `identity.json`（设备、内核、掩码、参数、peer 与驱动 SHA、输入指纹）、每次运行的 stdout/stderr 与 `result.json`，以及 `records.json` 和 `summary.json`。汇总取各轮中位数，原始样本并列保留；`speed_vs_native` 与 `speed_vs_box64` 是速度比，大于 1 表示更快，计时类成绩按时间的倒数折算。设备上的临时目录在结束时删除。当前结果见[普通程序成本](../../../docs/results/shim.md)。
