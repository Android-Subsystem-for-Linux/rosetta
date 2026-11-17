# 公开 CPU 基准

用四个公开的单线程基准比较普通程序的执行成本。同一份源码分别编成 A64 与 x86_64 glibc ELF，在同一台真机、同一组 CPU 上运行四条路径：

| 路径 | 运行方式 |
|---|---|
| `native` | A64 ELF 由 Debian glibc 的 loader 直接运行 |
| `box64` | x86_64 ELF 由原版 Box64 运行，使用默认配置（`BOX64_NORCFILES=1`），关闭磁盘翻译缓存 |
| `a64:LABEL` | A64 ELF 经 Go Sentry/decorfs 与指定的 shim Hosted peer 运行 |
| `x64:LABEL` | x86_64 ELF 经 Go Sentry/decorfs、xta64 与指定的 shim Hosted peer 运行 |

Box64 和原生对照使用 [box64bench](../box64bench/README.md) 制备的同一份 Box64 与 glibc；shim A64 的 rootfs 带同一份 glibc。Hosted 路径是独立驱动与执行器，不是 APK，见 [hosted-tests](../../../shim/tools/hosted-tests/README.md)。

## 基准

| 名称 | 源码 | 参数 | 成绩 | 正确性 |
|---|---|---|---|---|
| CoreMark | eembc/coremark `1f483d5` | `0x0 0x0 0x66 0 7 1 2000`：官方性能运行，迭代数自动定标 | iterations/s，越大越好 | 程序自检 list、matrix、state 的 CRC；运行不足 10 秒判为无效；种子 CRC 各路径一致 |
| SciMark2 | NIST 的 ANSI C 版 `scimark2_1c.zip` | 默认，每个核至少 2 秒 | Composite MFlops，越大越好 | 只检查五个核都输出成绩，程序本身不校验计算结果 |
| 7-Zip | 7-Zip 26.00 的 `7zz` | `b 1 -mmt1 -md22`：单线程、4 MiB 字典的 LZMA 压缩与解压 | 总 MIPS，越大越好 | 程序核对解压数据的 CRC，出错时报告 `ERROR` |
| SQLite speedtest1 | SQLite 3.54.1 合并源码与同版本 `test/speedtest1.c` | `--memdb --size 100 --verify` | TOTAL 秒，越小越好 | `--verify` 对全部查询结果求哈希，各路径、各轮必须一致 |

四个程序都由 `zig cc -mcpu=baseline -O2` 编译，目标为 `aarch64-linux-gnu.2.17` 与 `x86_64-linux-gnu.2.17`；7-Zip 用自带的 `cmpl_gcc.mak`。源码地址与 SHA-256 固定在 `prepare.py`，校验不符时停止。成绩都是程序自己计时的计算区间，不含进程启动和 Hosted 装配。

## 制备

需要 Zig、Python 3.9 及以上、make 与 adb。先按 box64bench 制备原版 Box64 对照，再构建基准：

```sh
python3 tests/bench/box64bench/prepare.py --zig /path/to/zig \
  --box64-deb /path/to/box64.deb --glibc-deb /path/to/libc6.deb \
  --libgcc-deb /path/to/libgcc-s1.deb
python3 tests/bench/cpubench/prepare.py --zig /path/to/zig
```

源码下载到 `tests/build/cpubench/downloads/`；离线时可以预先放入同名文件，SHA-256 仍须一致。产物、两个 rootfs 与 `identity.json`（源码 SHA、Zig 版本、全部编译命令、二进制 SHA）都在 `tests/build/cpubench/`。

shim 路径需要 release 的 Hosted peer 与 Go 驱动，构建方式与 `./gradlew device --args='hosted ...'` 相同（见 [tools/device](../../../tools/device/build.go)）：peer 是 shim 的 `hosted_peer` example（`--release`，aarch64-linux-android），驱动是 `shim/tools/hosted-tests/cmd` 在 core 模块内按 android/arm64、CGO 构建的程序，不带 `rosetta_mobile_assets` 标签。A/B 对照时把各版本的 peer 复制到 `tests/build/reports/` 下冻结，分别传入。

## 运行

```sh
python3 tests/bench/cpubench/run.py --device <真机序列号> --cpu-mask c0 \
  --driver <目录>/hosted-probe --peer current=<冻结的 hosted_peer> \
  --out tests/build/reports/<新目录>
```

`--peer LABEL=PATH` 可以重复，默认路径是 `native`、`box64` 加每个 peer 的 `a64:LABEL` 与 `x64:LABEL`；`--side` 与 `--bench` 可以重复，用于只测其中一部分。默认 3 轮。

- 每轮在每个基准内让各路径紧邻运行，偶数轮反转先后，降频和温度对各路径的影响对称。
- 每次 shim 运行都用空的 dataDir，不复用上一次的持久翻译缓存；Box64 同样不用磁盘缓存。
- 所有路径用同一个 `taskset` 掩码。掩码至少包含两个 CPU，否则 systrap 按单核配置关闭快速路径。
- 设备必须亮屏：息屏后大核会降频。脚本每次运行前检查 `mWakefulness=Awake`，否则停止；可以用 `adb shell svc power stayon usb` 保持亮屏。
- 任一路径退出非零、成绩缺失或校验值与其他样本不同，整次测量停止，不跳过样本。

报告目录保存 `identity.json`（设备、内核、掩码、参数、peer 与驱动 SHA、输入指纹）、每次运行的 stdout/stderr 与 `result.json`，以及 `records.json` 和 `summary.json`。汇总取各轮中位数，原始样本并列保留；`speed_vs_native` 与 `speed_vs_box64` 是速度比，大于 1 表示更快，计时类成绩按时间的倒数折算。设备上的临时目录在结束时删除。当前结果见[普通程序成本](../../../docs/results/shim.md)。
