# gVisor 测试的同机原生与产品路径对照

[ARM64 分层性能](../dbt/performance.md) · [验收规则](validation.md) · [复现附录](measurements.json)

**在已完成的256目标独立诊断中，优先关注停止/恢复进程、重复建连、线程创建和文件传输。** 这些差额包含gVisor、通信、Worker、DBT与宿主内核，不能直接解释为翻译器的额外耗时。诊断绑定优化前冻结的debug APK；最新源码的完整验收和性能结果须另行绑定，不能沿用本表。

## 方法与覆盖

设备为Redmi 22101317C / SM4375、API34、4KiB页。原生路径在同App UID下通过原glibc loader运行原ARM64 Linux测试件；产品路径经现有rootfs、ELF装载和容器执行。两路保持原件、参数、活动子项和分片预算，逐项审计夹具与平台分支差异；旧FIFO夹具分块不同的记录不进入严格比较。手机串行独占，不修改频率、电源策略或输入。

共256个目标、14,044个活动子项、27,596条带run归属的子项观测（含重复）。251个上游声明目标共457片，另有5个补充目标。显式timeout优先，否则由同一固定release的size解析Bazel默认时限；本轮原声明分布为227个300秒、22个900秒、1个60秒和1个3600秒目标。每片共用原预算，子项不重置计时；补充目标使用独立声明的900秒预算。没有统一600秒。实际解析配置与原件身份见复现附录。

这是Jobs1串行性能研究；正式baseline要求的Jobs2、历史通过集合零回退和完整口径核验仍单独执行。表中时间来自GTest的单项整数毫秒，包含该项初始化与清理，不含完整CLI启动和回收。共同OK且无重复有8,839项，其中150项经源码与有效工作量审查进入严格比较；其余共同OK不自动获得可比资格。[完整逐目标表](../../tests/build/reports/gvisor-native-dbt-20261019/final-256-review/targets.csv)保留全部256项和每片预算，[逐子项表](../../tests/build/reports/gvisor-native-dbt-20261019/final-256-review/cases.csv)保留全部状态与排除理由。

## 需要优先解释的差额

每项当前只有一对原始观测，单位毫秒；倍率用于排序，不是统计稳态。

| 测试与固定业务量 | 原生 | 产品 | 多用时间 | 倍数 |
|---|---:|---:|---:|---:|
| SIGCONTAbortsSIGSTOP：100线程、10轮fork/STOP/CONT/TERM/wait | 3,335 | 76,204 | 72,869 | 22.85× |
| TCP：10,000连接，IPv6 loopback | 4,947 | 25,204 | 20,257 | 5.09× |
| TCP：10,000连接，IPv6 any→loopback | 5,056 | 24,124 | 19,068 | 4.77× |
| TCP：10,000连接，IPv4 any→loopback | 4,879 | 23,476 | 18,597 | 4.81× |
| TCP：10,000连接，IPv6 any→IPv4 | 5,220 | 23,267 | 18,047 | 4.46× |
| TCP：10,000连接，IPv4→mapped loopback | 5,074 | 22,184 | 17,110 | 4.37× |
| SendFileToSelf：向自身追加10MiB | 7,683 | 18,277 | 10,594 | 2.38× |
| ThousandsOfThreads：1000线程，各1000次close(-1) | 357 | 7,251 | 6,894 | 20.31× |
| DoubleEpollOneShot：16,384轮双向交换 | 882 | 4,965 | 4,083 | 5.63× |
| Readv.TruncatedAtMax：包含约2GiB vector初始化 | 1,344 | 5,330 | 3,986 | 3.97× |

TCP测试使用3个监听线程和1个连接线程，每连接发送4B、接收2B并关闭触发RST；同参数有效业务量相同，重传、重试和实际底层调用次数没有单独记录。另5个UDP参数的10,000次4B请求/回包多用约4.77～5.16秒。不能由这些结果判断纯网络吞吐或单条syscall成本。

`CloseWithLingerOption`的12组相同逻辑参数，原生39～48毫秒，产品5,020～5,104毫秒；配置的SO_LINGER为5秒。等待时间与该配置一致，尚无trace定位实际阻塞点，不能称为ISA慢约百倍。该目标另一组`SetAndGetLingerOption`走平台专用断言分支，已排除。所有子集的合计均注明覆盖数，不用部分子项代表整目标。

## 无法直接计算损耗的情况

| 情况 | 已确认的限制 |
|---|---|
| ProcTask.Children约451→57,111毫秒 | reader吞掉读取错误，原生实际出现ENOENT；未记录成功扫描次数 |
| FragmentedRecv/Send看似上百倍 | 原测试允许ENOBUFS直接成功，日志没有返回值，不能确认完成相同4MiB处理 |
| BigDataTransfer | 至少31MiB主体一致，但端口范围文件的条件分支未记录 |
| inotify、部分epoll与fcntl压力项 | 按时间循环或依赖调度，OK不表示执行了相同次数 |
| 原生fcntl三片900秒超时 | loader被当成/proc/self/exe，拒绝子命令，父端仍持有握手FD；不是设备CPU耗尽预算 |
| 原生UNIX filesystem socket失败 | 宿主原生入口缺少测试要求的/tmp；abstract socket不受此目录前提影响 |
| 原生耗时为0毫秒 | 保留绝对差，不给无限倍或添加人为分母 |

原生入口已经设置`TEST_TMPDIR`。固定Linux测试件的socket helper显式调用`NewTempAbsPathInDir("/tmp")`，不读取该环境变量；只有另一ANDROID编译分支才使用通用临时目录。缺失项需要满足原Linux根文件系统前提，不能靠补设`TMPDIR`修正，也没有改原ELF绕过。

原生与Worker的SELinux域、cgroup、进程树、能力和文件系统视图不同。两侧`GVISOR_SAVE_TEST=FALSE`都触发上游的变量存在检查，不是上游native缺省unset环境；未证明真实执行save/restore。SIGCONTAbortsSIGSTOP、TCP/UDP复用、千线程和DoubleEpoll的工作循环由原`DisableSave`覆盖；SendFileToSelf和Readv没有整段保护，整项差额仍不能全部归因给DBT。

## 完整性与判定

原矩阵产品有252个目标rc0，另4个目标共279条失败：host_pty、iouring、mmap、socket_netlink_netfilter。rc0可以包含skip或空目标，不等于所有子项通过。原生失败、skip、不可用、超时和无终态均保留；chmod早期收集故障保留原19条成功body计时，缺失的宿主整片时钟不补造。

原矩阵nogotsan的空活动分片曾被采集工具错误地执行整目标，产生重复观测；主表没有选取重复计时。后续独立重采保留原8片、共享900秒和原4项，空片不执行body；原生2SKIP/2FAIL，产品2SKIP/2OK，不能形成共同OK的性能对。FIFO另以两端一致的1024B分块、原1MiB输入和原4项做3对独立补采，不覆盖原矩阵。

FIFO三对的12个子项对全部双边OK，辅助程序均完成原数据验证并回收目录。以下为每对先求差值或倍率，再取三对中位数；GTest计时不含完整CLI和辅助程序握手，不能称完整启动时延。

| 原FIFO子项 | 多用时间中位数 | 配对倍率中位数 |
|---|---:|---:|
| Read/0 | 150毫秒 | 3.34× |
| Read/1 | 113毫秒 | 3.02× |
| Write/0 | 102毫秒 | 6.50× |
| Write/1 | 101毫秒 | 6.05× |

[12对原值与辅助验证](../../tests/build/reports/gvisor-native-dbt-20261019/supplementary-aligned-review/中文补充发现.md)保留原时钟、三对顺序和共享300秒片预算。C/bionic与Kotlin/ART辅助实现及调度仍有差异，不把整项差额全部归因翻译。

[严格比较清单](../../tests/build/reports/gvisor-native-dbt-20261019/final-256-review/reviewed-main-by-absolute-delta.csv)与[一致性核对](../../tests/build/reports/gvisor-native-dbt-20261019/final-256-review/validation.json)提供逐项依据。完整原件、工具、安装产物和输入指纹统一在[复现附录](measurements.json)维护。
