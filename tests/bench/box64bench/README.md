# Box64 分层性能输入

同一份 C 源码构建普通 ARM64/musl 静态 ELF 和 x64/glibc ELF，比较原生 ARM64、同真机原版 Box64、ARM64 容器和 x64 容器四条路径。原版 Box64 对照使用 `box64bench-build` 固定的 Debian 包（0.4.3-3），产品使用 `3rdparty/box64`（v0.4.4）源码构建的 xta64 loader；两者执行引擎不同。原生对照直接使用产品 assets 里的 glibc/libgcc，由显式 Linux loader 装载。

报告分三层：① 原版 Box64 相对原生 ARM64 的成本；② 独立 syscall stress；③ 完整程序与启动。各层使用各自的原生基准；独立实验的百分比不相加，不以倍数乘积替代完整程序实测。

## 制备与运行

需要 `ar`、`adb`，以及已安装的 debug 产品（A64/x64 基准二进制与 `@guest_glibc` 运行库均由 Bazel 自动提供）。先下载 Debian 的 [box64_0.4.3-3+dfsg-1_arm64.deb](https://deb.debian.org/debian/pool/main/b/box64/box64_0.4.3-3%2Bdfsg-1_arm64.deb)，构建命令按其中固定的 SHA-256 校验。两个命令都不会修改或安装 APK。

```sh
bazel run --config=local //tools/device -- box64bench-build -box64-deb /path/to/box64_0.4.3-3+dfsg-1_arm64.deb

bazel run --config=local //tools/device -- box64bench -serial <真机序列号> -unbound -passes 6 -repetitions 2 \
  -mode compute -mode syscall -mode business -mode startup

# 完整业务程序的启动到退出计时：立即释放门控，不插入诊断等待
bazel run --config=local //tools/device -- box64bench -serial <真机序列号> -unbound -passes 6 -repetitions 2 \
  -mode business -skip-thread-inspection
```

第一层使用相同 ELF 和运行库、固定核，仅执行原生两条路径：

```sh
bazel run --config=local //tools/device -- box64bench -serial <真机序列号> -native-only -cpu 7 -cpu 0 -passes 9 \
  -repetitions 2 -mode compute
```

结果目录缺省为 `tests/build/reports/box64bench-<时间>`，`-report` 可指定新目录。

### 模式参数与核验规则

- **`-native-only`**：只运行原生 ARM64 与原版 Box64（`nice=0`，与独立 Engine 实验优先级一致），不访问 APK、App 私有 rootfs 或 `runsc`，结束后清理设备临时输入。每个 CPU 与路径正反顺序各一次、24 批预热；首次函数调用及稳态第 0 批单列，其余各 16 个样本用于汇总。前后核验实际执行 TID、单 CPU 亲和性与 `nice`；跨 ISA 编译结果及 musl/glibc 差异保留为比较边界。
- **`-unbound` 与 `-cpu <编号>`**：`-unbound` 显式选择八核允许集合 `0xff`，不宣称固定 CPU；`-cpu <编号>` 仅在实际执行 TID 的亲和性设置与前后核验全部成功时才接受（Android 拒绝跨进程亲和性操作时直接失败，不回退未固定模式）。含 APK 的四路径模式中，原生与产品执行线程均核对 `nice=1`（沿用上游 Sentry 初始化线程 `nice+1` 规则）。测量期间不修改工具或 ELF，不运行其他测试与容器，不安装 APK。
- **门控与 `-skip-thread-inspection`**：程序在 `READY` / `DONE` 两个 stdin 门控点停下，供测量命令核对 `a64-exec-*` TID、CPU 集合、nice 与线程身份（不计入计算与 syscall 区间），并交替正反四条路径核对 checksum、完整轮次与容器回收。`-skip-thread-inspection` 仅用于未固定 CPU 的 `business` 模式，立即释放门控以测完整程序外部墙钟（不提供 TID 快照）；带线程诊断的运行总时长包含门控等待，不能冒充端到端成绩。

## 层次与计时

| 模式 | 输入 | 计时与边界 |
|---|---|---|
| `compute` | 200 万整数迭代；2 MiB × 16 遍读改写；131,072 项堆排序；131,072 节点 × 16 遍递归；512 KiB 文本 × 8 遍解析 | 输入构造、重置、排序校验与输出在外；计算体无 syscall；首次调用单列，24 轮预热后采样 |
| `syscall` | 每轮 20 万次原始 `getpid`、20 万次值不匹配的 `futex WAIT`、1 万次 8 字节 `pipe` 往返 | `futex` 立即返回 `EAGAIN`，不代表竞争唤醒；`pipe` 每次含 `write`/`read` 两次调用及固定校验；不把总成本全归给 Sentry |
| `business` | 32,768 个独立 `malloc` 节点，随机二叉搜索树插入、遍历与 `free` | 保留分配/释放与校验成本；原生 ARM64 使用 musl，x64 的 Box64 路径使用 glibc，不能把分配器差异全部归因于翻译 |
| `startup` | 启动、打印 `STARTED`、退出 | 外部墙钟记录首输出与总退出；容器含 Mac `runsc`/Provider/AMS/装载与回收，原生含 `adb` 启动；不称为纯 ELF 装载成本 |

进程外计时从宿主启动命令前开始，首行读取后立即记录首输出，进程退出后停止总计时；日志文件创建与结果序列化不计入。`startup` 不经过 `READY` 等待，首行即 `STARTED`；完整业务使用 `-skip-thread-inspection` 避免门控等待混入总耗时。每次报告的首轮单列，汇总使用 `pass >= 1` 的样本且不删除异常值；首次调用可能命中共享磁盘缓存，不代表强制冷翻译成绩。

### 解释边界与产物

- 本组计算结果是 APK 集成环境中的无 syscall 热区间，不替代独立产品 Engine 的固定核、同源机器码与代码版本稳定性验证；墙钟倍数不能拆成互斥的 Box64、执行端、Sentry 占比。程序的 `cpu_ns` 来自各自路径的 `CLOCK_THREAD_CPUTIME_ID`，guest 值由虚拟内核维护，不当作宿主执行 TID 的逐函数 CPU 时间。
- 原生 Box64 对照直接运行在同一 Android 内核上，使用独立原包的 Linux glibc（非完整 Linux 发行版），且 shell 与 App 的 UID/SELinux 环境不同。
- `identity.json` 冻结源码、ELF、APK、`runsc`、原始包、库与构建参数；各子目录保留 OCI、stdout/stderr、首输出/总退出与线程前后快照；`records.json` 与 `summary.json` 保留完整样本与中位数/范围。当前正式结果见[普通程序成本](../../../docs/results/shim.md)，不把本工具的历史微基准当作当前成绩。
