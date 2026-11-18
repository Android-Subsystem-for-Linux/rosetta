# Box64 分层性能输入

同一份 C 源码构建普通 ARM64/musl 静态 ELF 和 x64/glibc ELF，比较原生 ARM64、同真机原版 Box64、ARM64 容器和 x64 容器四条路径。原版 Box64 对照使用 `prepare.py` 固定的 Debian 包（0.4.3-3），产品使用 `third_party/box64`（v0.4.4）源码构建的 xta64 loader；两者执行引擎不同。原生对照直接使用产品 assets 里的 glibc/libgcc，由显式 Linux loader 装载。

报告分三层：①原版Box64相对原生ARM64的成本；②独立syscall stress；③完整程序与启动。各层使用各自的原生基准；独立实验的百分比不相加，不以倍数乘积替代完整程序实测。

## 制备与运行

需要 Zig、Python 3.9 及以上、ar、adb，以及已安装的 debug 产品和 `./gradlew :core:buildRunsc` 构建的 `core/build/bin/runsc`。先运行 `./gradlew :core:buildXta64Payload` 生成产品运行库，再下载 Debian 的 [box64_0.4.3-3+dfsg-1_arm64.deb](https://deb.debian.org/debian/pool/main/b/box64/box64_0.4.3-3%2Bdfsg-1_arm64.deb)，脚本按其中固定的 SHA-256 校验。脚本不会修改或安装 APK。

```sh
python3 tests/bench/box64bench/prepare.py --zig /path/to/zig \
  --box64-deb /path/to/box64_0.4.3-3+dfsg-1_arm64.deb

python3 tests/bench/box64bench/run.py --device <真机序列号> --unbound \
  --passes 6 --repetitions 2 \
  --mode compute --mode syscall --mode business --mode startup \
  --out tests/build/box64bench/runs/<新目录>

# 完整业务程序的启动到退出计时：立即释放门控，不插入诊断等待
python3 tests/bench/box64bench/run.py --device <真机序列号> --unbound \
  --passes 6 --repetitions 2 --mode business --skip-thread-inspection \
  --out tests/build/box64bench/runs/<另一个新目录>
```

第一层使用相同ELF和运行库、固定核，仅执行原生两条路径：

```sh
python3 tests/bench/box64bench/run.py --device <真机序列号> --native-only \
  --cpu 7 --cpu 0 --passes 9 --repetitions 2 --mode compute \
  --out tests/build/box64bench/runs/<原生对照新目录>
```

`--native-only`只运行原生ARM64与原版Box64，nice=0，与独立Engine实验的优先级相同；不访问APK、App私有rootfs或runsc，结束后删除设备临时输入。每个CPU和路径正反顺序各一次，24批预热；首次函数调用及稳态第0批单列，其余各16个样本用于汇总。两侧的实际执行TID、单CPU亲和性和nice前后核验；原生`CLOCK_THREAD_CPUTIME_ID`是宿主执行线程时间。跨ISA的编译结果及musl/glibc差异保留为比较边界。

`--unbound` 明确选择共同的八核允许集合0xff，不宣称固定 CPU。包含APK的四路径模式中，原生与产品执行线程均核对 nice=1；产品沿用上游 Sentry 初始化线程 nice+1 的规则，参考进程按同值启动。`--cpu <编号>` 是另一种显式模式，只有实际执行 TID 的设置和前后核验全部成功才接受；Android 拒绝跨进程亲和性操作时会失败，不自动转成未固定模式。测量期间不修改工具或 ELF，不运行其他测试与容器，不安装 APK。

程序在 READY/DONE 两个 stdin 门控点停下，供脚本核对实际 `a64-exec-*` TID、CPU 允许集合、nice和线程身份；计算与 syscall 区间不包含这些诊断调用。脚本交替正反四条路径，保留每条原始记录，核对所有 checksum、完整轮次、APK与容器回收。

`--skip-thread-inspection`只允许未固定CPU的business模式，立即响应门控；它用于完整程序外部墙钟，不提供这次执行的TID快照。带线程诊断的运行总时长包含门控等待，不能冒充端到端成绩；独立计时段的数据仍保持原边界。

## 层次与计时

| 模式 | 输入 | 计时与边界 |
|---|---|---|
| compute | 200万整数迭代；2MiB×16遍读改写；131072项堆排序；131072节点×16遍递归；512KiB文本×8遍解析 | 输入构造、重置、排序完整校验和输出在外；计算体无 syscall；首次调用单列，24轮预热后采样 |
| syscall | 每轮20万次原始getpid、20万次值不匹配的futex WAIT、1万次8字节pipe往返 | futex立即返回EAGAIN，不代表竞争唤醒；pipe每次含write/read两次调用及固定校验；不把总成本全归给Sentry |
| business | 32768个独立malloc节点，随机二叉搜索树插入、遍历与free | 保留分配/释放与校验成本；原生ARM64是musl，x64的Box64路径使用glibc，不能把分配器差异全部归因于翻译 |
| startup | 启动、打印STARTED、退出 | 外部墙钟记录首输出与总退出；容器含Mac runsc/Provider/AMS/装载与回收，原生含adb启动；不称为纯ELF装载成本 |

进程外计时从宿主启动命令前开始，首行读取后立即记录首输出，进程退出后立即停止总计时；创建日志文件和退出后的结果序列化在计时外。`startup`不经过`READY`检查等待，首行就是`STARTED`；完整业务另用`--skip-thread-inspection`，不把前后线程检查的等待混入总耗时。

每次报告的首轮单列，汇总使用pass≥1的样本，不删除异常值；原始范围一并保存。首次调用可能命中既有共享磁盘缓存，因此不是强制清缓存的冷翻译成绩。

这组计算结果是APK集成环境中的无syscall热区间，不替代独立产品Engine的固定核、同源机器码与代码版本稳定性验证。相同x64 ELF在原生Box64与产品上的比较能控制第一阶段编译输入；墙钟倍数不能拆成互斥的Box64、执行端、Sentry占比。程序的`cpu_ns`来自该路径的CLOCK_THREAD_CPUTIME_ID，guest值由虚拟内核维护，不当作宿主执行TID的逐函数CPU时间。

原生Box64对照直接运行在同一Android内核上，使用独立原包的Linux glibc，不是完整Linux发行版；shell与App的UID/SELinux环境不同。这控制了设备、执行优先级、原Box64和库字节，仍不是每项宿主条件均相同的独立Engine实验。

`identity.json` 冻结源码、ELF、APK、runsc、原始包、库与构建参数。各子目录保留 OCI、stdout/stderr、首输出/总退出、实际线程前后快照；`records.json` 与 `summary.json` 保留完整样本与中位数/范围。当前正式结果见[普通程序成本](../../../docs/results/shim.md)；该页注明具体输入，不把本工具的历史微基准当作当前成绩。
