# Box64 分层性能输入

同一份 C 源码构建普通 ARM64/musl 静态 ELF 和 x64/glibc ELF，比较原生 ARM64、同真机原版 Box64、ARM64 容器和 x64 容器四条路径。原生 Box64 与产品使用同一 Debian 成品包和相同 glibc/libgcc 字节；原生对照用显式 Linux loader 装载原包，不是 APK 运行资源供给的一部分。

报告固定分四层：①原版Box64相对原生ARM64的成本；②a64shim重新翻译同一Box64发射码的额外成本；③独立syscall stress；④完整程序与启动。前两层分别使用各自的原生基准；独立实验的百分比不相加，不以倍数乘积替代完整程序实测。

## 制备与运行

需要 Zig、Python 3.9 及以上、ar、adb，以及已安装的 debug 产品和本机 `tests/build/runsc`。准备 `core/pkg/sentry/extensions/x64loader/fetch_assets.sh` 固定的三个原始包：Box64、libc6、libgcc-s1。脚本从该资源入口读取 SHA-256 并校验，不重新维护一套版本；不会修改或安装 APK。

```sh
python3 tests/bench/box64bench/prepare.py --zig /path/to/zig \
  --box64-deb /path/to/box64.deb --glibc-deb /path/to/libc6.deb \
  --libgcc-deb /path/to/libgcc-s1.deb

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

这组计算结果是APK集成环境中的无syscall热区间，不替代独立产品Engine的固定核、同源机器码与代码版本稳定性验证。相同x64 ELF在原生Box64与产品上的比较能控制第一阶段编译输入；墙钟倍数不能拆成互斥的Box64、a64shim、Sentry占比。程序的`cpu_ns`来自该路径的CLOCK_THREAD_CPUTIME_ID，guest值由虚拟内核维护，不当作宿主执行TID的逐函数CPU时间。

原生Box64对照直接运行在同一Android内核上，使用独立原包的Linux glibc，不是完整Linux发行版；shell与App的UID/SELinux环境不同。这控制了设备、执行优先级、原Box64和库字节，仍不是每项宿主条件均相同的独立Engine实验。

`identity.json`冻结源码、ELF、APK、runsc、原始包、库与构建参数。各子目录保留OCI、stdout/stderr、首输出/总退出、实际线程前后快照；`records.json`与`summary.json`保留完整样本与中位数/范围。第一层结果见[Box64 原生成本](../../../docs/results/box64-native.md)。

## 独立DBT：真实Box64发射码

`extract.py`读取原版Box64的原始ARM64指令转储，保留每条指令字，仅重定位字面量池的跳转表指针；递归仍使用原版的x64栈与多级跳转表。生成的双段ELF包含代码、确定性数据和独立C ABI驱动，驱动保存完整寄存器/向量并为Box64约定的寄存器提供输入。所有输入都有独立Python算法校验值，且与原始x64程序输出一致。

先按上文制备原版运行库及bench-x64，再在真机上的新临时目录捕获发射物。当前ELF的五组函数位于下述范围；输入改变时必须重新核对符号及范围，提取器遇到缺失块或未知跳转/常量会失败。

```sh
adb -s <设备> shell mkdir -p /data/local/tmp/box64-emission
adb -s <设备> push tests/build/box64bench/native-reference /data/local/tmp/box64-emission/ref
adb -s <设备> push tests/build/box64bench/bin/bench-x64 /data/local/tmp/box64-emission/
# 每次捕获使用一个新的DYNACACHE_FOLDER，确保发射转储完整
adb -s <设备> shell -T 'printf GG | env \
 LD_LIBRARY_PATH=/data/local/tmp/box64-emission/ref/lib \
 BOX64_NOBANNER=1 BOX64_LOG=0 \
 BOX64_RCFILE=/data/local/tmp/box64-emission/ref/box64rc \
 BOX64_DYNACACHE=1 BOX64_DYNACACHE_FOLDER=/data/local/tmp/box64-emission/capture1 \
 BOX64_DYNAREC_DUMP=1 BOX64_DYNAREC_DUMP_RANGE=0x10028e0-0x1002d00 \
 /data/local/tmp/box64-emission/ref/lib/ld-linux-aarch64.so.1 \
 --library-path /data/local/tmp/box64-emission/ref/lib \
 /data/local/tmp/box64-emission/ref/box64 \
 /data/local/tmp/box64-emission/bench-x64 compute 2' \
 > tests/build/box64bench/dump.stdout 2> tests/build/box64bench/dump.stderr

python3 tests/bench/box64bench/extract.py \
 --elf tests/build/box64bench/bin/bench-x64 \
 --dump tests/build/box64bench/dump.stderr \
 --nm <固定NDK>/toolchains/llvm/prebuilt/<宿主>/bin/llvm-nm \
 --clang <固定NDK>/toolchains/llvm/prebuilt/<宿主>/bin/aarch64-linux-android26-clang \
 --out tests/build/box64bench/fixtures

# 固定NDK，路径中的<宿主>按本机NDK目录替换
export ANDROID_NDK=<固定NDK>
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=$ANDROID_NDK/toolchains/llvm/prebuilt/<宿主>/bin/aarch64-linux-android26-clang
export CC_aarch64_linux_android=$CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER
export AR_aarch64_linux_android=$ANDROID_NDK/toolchains/llvm/prebuilt/<宿主>/bin/llvm-ar
cargo build --locked --manifest-path a64shim/Cargo.toml -p a64shim-probes \
 --target aarch64-linux-android --release
python3 tests/bench/box64bench/run_isolated.py --device <设备> \
 --binary a64shim/target/aarch64-linux-android/release/dbt_probe \
 --fixtures tests/build/box64bench/fixtures --cpus 7 0 --passes 8 --rounds 2 \
 --out tests/build/box64bench/isolated/<新目录>
```

debug按相同命令去掉`--release`，选择debug二进制与独立输出目录，`--passes 4`。同进程原生与Engine使用同一memfd的数据和代码字节，各自严格核对固定CPU与nice=0；设置失败直接退出。原生通过地址提示建立映射并核对精确地址，不覆盖已有宿主映射。该ELF读取和驱动只存在于既有设备探针，不参与产品ELF装载、框架API或APK资源路径。

每个输入创建新Engine且无共享磁盘缓存，首先记录首次原生/Engine批次，再预热至少24批，并要求连续64整批的全部入口契约版本不变，最多320批，达不到则失败。最后逐批交替两条路径，两轮反转CPU与输入顺序。每次计时后核对checksum并比较完整数据段，Engine另核对应保留的寄存器、向量、NZCV、SP、TLS和FP现场；稳态前后再次核对全部发射对象。实际预热数及 `contract_scope=all` 写入元数据，不能用只检查canonical入口的旧结果替代。墙钟和实际宿主执行TID的CPU时间分别记录，不使用guest虚拟时钟。仅在批末通过一次本地SVC结束，不经过Sentry。

包含空返回、整数、读改写、排序、递归和解析六项。空返回包含同一驱动和原版返回/跳转表序列，单列成本而不从算法成绩中机械扣减。`manifest.json`保留源ELF、转储、提取器、各输入ELF与原始指令哈希；runner保留二进制、全部原始stdout/stderr、记录、范围和汇总。`indexed_bytes`统计全部入口契约当前索引的发射对象，包括驱动，不代表arena/RSS/PSS。

诊断可设置 `A64SHIM_PROBE_EMISSIONS=<目录>`，在计时外导出可重定位模板、持有代码租约的实际发布指令及 `native.map`。`A64SHIM_PROBE_PROFILE_WAIT=1` 在稳态前输出真实进程/原生/Engine TID，收到标准输入的一个 `G` 后继续；可让单事件PMU先启动。采样时间与正式延迟样本分开，按实际代码区间过滤，不能把调用者重置和校验的样本算进算法。

例如对已推送的树输入运行40批，checksum取自同一份`manifest.json`：

```sh
adb -s <设备> shell -T 'env TMPDIR=<设备临时目录> \
 A64SHIM_PROBE_PROFILE_WAIT=1 A64SHIM_PROBE_EMISSIONS=<设备导出目录> \
 <探针路径> box64 <tree.elf路径> 7 40 <checksum>'
```

保留该会话，在另一终端按`PROFILE_READY`报告的两个真实TID开始采样：

```sh
adb -s <设备> shell 'simpleperf record --no-inherit --no-dump-kernel-symbols \
 --no-dump-symbols -e cpu-cycles:u -c 1000000 -t <原生TID>,<EngineTID> \
 --duration 30 -o <perf.data路径> --start_profiling_fd 3 3><启动回执路径>'
```

启动回执出现`STARTED`后，向第一个会话发送`G`。完整批次结束后停止采样，确认`Samples lost: 0`；一次只采一种事件，退休指令另以`instructions:u`重跑，不用复用计数器的未校正数值。拉取`perf.data`及导出文件，用`simpleperf dump`的IP/TID/period按`native.map`全部入口的真实地址范围聚合；原生范围由输入ELF的代码段确定。`*.native.S`是实际发布后的指令，可用固定NDK汇编和反汇编逐条核对。保留原始数据、事件、周期、批次数与二进制指纹，不把PC采样归因成单条指令的精确耗时。
