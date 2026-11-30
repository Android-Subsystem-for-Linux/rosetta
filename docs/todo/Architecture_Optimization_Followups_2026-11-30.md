# 架构审查后的优化待办

**结论：保留现有 Supervisor、独立 EngineRole、Sentry 和 executor 拓扑。优先修复 executor 空闲回收与既定策略不一致的问题，纠正测试和文档漂移，再用同一安装产物完成验收。减少 fork 走通用修复上游化与适配边界收敛，不以迁移 dockerd/containerd、删除 EngineRole 作为本轮方案。**

本文记录 2026-11-30 架构复核后仍需执行的工作，供后续代理实施和验收。源码基线固定为 [14394366614964a17c02cc10a2ad60e50bea42f9][baseline]；各第三方依赖以该提交的 gitlink 和模块锁定版本为准。本文新增待办，不改变运行时，也不把历史测试记录写成本次设备实测。实施前先比较基线之后的相关改动，已经完成的项直接核销。

## 1. 核心目标与保留的设计

项目目标及职责以[架构总览][architecture]、[仓库约定][agents]为准：

| 核心目标 | 本次判断与实施约束 |
|---|---|
| 普通 Android 应用运行 ARM64 / x64 Linux 程序 | 继续使用普通 App UID、AMS 创建的 Worker Service、gVisor Sentry 与 DBT；不依赖 root、KVM 或修改宿主内核 |
| 实用的 Docker、Compose、构建、镜像、卷与网络 | 当前已工作的产品行为是回归基准；减少 fork 的方案必须覆盖这些行为的实际实现路径 |
| 性能和移动设备资源占用 | 兼顾完整程序速度、启动、fork/exec、PSS、空闲释放；局部基准用于归因 |
| Android 生命周期可管理 | 保留原实例身份、Binder 死亡确认、Supervisor 更替认养、Sentry 与 executor 所有权；回收空闲实例不得影响活跃 guest |
| 通用框架可维护 | core / 执行端不依赖 App 业务；复用现有契约、标准插件和工具入口，避免建立第二套管理链 |

Docker task 的 Sentry 是 Engine 的子 Worker；直接 runsc 的 Sentry 通过 Supervisor 接入。默认每容器独立 Sentry，使用 `--network container:<id>` 或 Compose `network_mode: service:<svc>` 的容器组共享同一 Sentry。executor 池的归属边界始终是 Sentry。[Engine 任务与共享网络模型][engine-overview]

以下是本轮明确保留的主线：

| 设计 | 已确认的处理 |
|---|---|
| 独立 EngineRole，进程内 dockerd 与原版 containerd | 保留。containerd 的 runtime、snapshotter、differ 插件已在主仓；containerd 本身没有项目 fork。[实现与适配][engine-fork] |
| x64 普通访存对齐 Box64 STRONGMEM=0 | 保留，这是明确选择的性能策略。LOCK、XCHG、fence 继续按已有契约实现；不把普通访存缺少强序屏障归类为待修 bug，不增加全局严格 TSO。[内存序][x64-memory] |
| APK 资源使用 ProxyFd | 保留主线；仅在 AppFuse 不可用或策略拒绝只读共享映射，且错误属于现有能力 / 权限回退集合时，沿既有复制、打开、unlink 路径回退。资源所有者的生命周期边界单列在第 9 节，不由此改成默认复制。[资源实现][asset-files] |
| 同一 Sentry 内复用 executor | 保留原 WorkerId、Binder 与所属 Sentry，不跨 Sentry 复用。保留峰值一半向上取整、下限 1、上限 4，以及既有清理与退役顺序。[池策略][pool-doc] |
| 普通 UID、共享内存与直接执行路径 | 保留已选安全与性能边界；不恢复 isolated、probe 或已删除的降级架构。[约定][agents] |

仅将原版 dockerd/containerd 放入独立 Sentry、经 OCI runtime 连接 Supervisor，这组改动不覆盖当前拓扑的全部行为：Docker top 涉及运行进程的可见性，live cp 涉及活跃 Sentry 的真实 VFS、tmpfs 与 overlay 状态，BuildKit 还涉及挂载、文件操作、内容校验与网络适配。OCI 执行命令本身不覆盖这些职责。后续若重新提出该拓扑，先提交逐项等价实现与端到端验证；本清单不包含该迁移。[现有 Engine 适配][engine-fork]

## 2. 待办总表

P1 是本次确认的行为修正；P2 是与当前产品验收、维护和性能直接相关的工作；P3 是可单独排期的维护优化。各项完成条件见后文。

| 状态 | 编号 / 优先级 | 工作 | 完成标志 |
|---|---|---|---|
| 待做 | T1 / P1 | 修复存在活跃地址空间时，其他 idle executor 的 TTL 回收；同步压力测试与池契约 | 常驻容器中空闲实例按年龄退役，活跃原实例存活，复用和组件压力用例通过 |
| 待做 | T2 / P2 | 更新 DBT 持久缓存的旧 Room / SQLite 文档与验收条目 | 现行页面统一引用 Rust 缓存实现，Room 只描述其仍负责的数据 |
| 待做 | T3 / P2 | 把修正后的完整验收绑定到同一源码、安装产物与测试输入 | ARM64 零回退、Box64 官方产品链与相关 Docker / 生命周期验收记录可对应同一冻结轮 |
| 待做 | T4 / P2 | 按当前产物继续性能归因和定点优化 | 扣除已完成改动后，只实施有同层证据的候选，并给出完整程序及资源结果 |
| 持续项 | T5 / P3 | 通用修复上游化，逐项减少 fork 补丁 | 上游接纳且升级基线验证通过后，删除对应本地补丁；必要适配继续保留 |
| 可后排 | T6 / P3 | 修正 KSP 生成物的 Gradle 输出追踪 | 缺输出和失败重试仍能恢复，同时第二次无改动构建不再无条件重跑 |

## 3. T1：修复 executor 空闲 TTL

### 3.1 已确定的原因

[stubhost_arm64.go][stubhost] 的当前行为是：

1. `acquireLocked()` 借出一个实例时取消整个池的 sweep 定时器，即使 available 中还有其他 idle 实例。
2. `put()` 按保留目标裁掉超额实例，并为留下的实例记录 idleAt、安排 sweep。
3. `sweepIdle()` 遇到 active > 0 时只衰减 peak、重挂定时器并返回；按实例空龄回收的代码只在 active == 0 时执行。
4. active 计数的是借出的 platform AddressSpace，关联 guest MemoryManager；它不表示此刻正在占用 CPU 的线程数。常驻 PID 1 或睡眠中的 init 持有地址空间，就足以保持 active > 0。

因此，**常驻容器可以让已经归池的 idle executor 长期绕过年龄回收；再次借出还可能使剩余 idle 实例失去 sweep，直到之后另一次有效归还。** 数量上限仍然有效，这不是无限增长的泄漏。问题是空闲实例的 PSS 和 Worker 组件保留时间超出既定策略。

判断依据包括原 [45 / 90 秒回收提交][idle-ttl-commit] 的常驻负载场景，以及后续 [peak=3 向上取整保留 2 个的提交][idle-ceil-commit]。前者针对常驻 tini + node 的峰值残留，后者解决串行 fork+exec 的重复 AMS 出生；两者目的不同，应同时保留。

同文件中的 `TrimHostedIdle()` 已允许在存在 active 实例时退役 available，说明“所有 guest 地址空间归还后才能回收其他 idle”并非生命周期要求。AddressSpace 归还还要经过 `releaseHosted()` 的 unmap 和最后一个 Context 引用释放；这些前置条件继续保留。

### 3.2 修改范围

- available 中实例的年龄判断独立于 active 是否为零；active 仍可参与 peak 的衰减与保留数量计算。
- 借出之后若 available 非空，按剩余实例已有 idleAt 保持或重新安排检查；连续借出不得刷新其他实例的空龄，也不得使其回收时间无限后移。
- 沿用 pool.mu、sweepGen、available、idleAt 和串行退役队列；保留原 Binder 死亡确认后才释放共享分配的顺序。
- 保留 ceil(peak / 2)、min=1、max=4，及普通实例 45 秒、最近归还实例 90 秒的年龄阈值。处理“idle 已清空但 active 仍存在”时，不把 peak 错误清成低于当前 active。
- age 达标后进入既有退役流程；45 / 90 秒是资格阈值，实际死亡还经过 timer 调度与退役队列，不承诺精确墙钟时刻。
- 不增加 Supervisor 周期扫描、全局池、预启动服务或跨 Sentry 复用。

### 3.3 测试与验收

优先修改 [ExecutorPressureTest.kt][executor-test] 的既有测试，不复制一套压力脚手架。当前 `idlePoolRetainsPeakAndReusesEveryOriginalWorker` 和 `reservationPressureRetiresOnlyIdleAndKeepsPoolUsable` 仍包含保留 6 个 idle 的断言，与当前 max=4 冲突。不能仅把数字 6 改成 4：应验证实际保留的子集、超额实例死亡和活跃实例存活。

| 场景 | 必须观察到的结果 |
|---|---|
| 常驻 active + 多个归池 idle | 保持同一个活跃 WorkerId / Binder，guest 持续可用；其余实例分别按空龄进入退役，最终确认原 Binder 死亡 |
| 借出一个 idle、仍有其他 idle | 借出的地址空间保持活跃；剩余实例仍被调度检查并退役，不依赖新一轮 put 才启动计时 |
| 保留数量与连续复用 | peak=3 的串行 fork+exec 可保留 2 个，较高峰值不突破 4；保留子集复用原身份，超额实例实际死亡 |
| timer 与池生命周期交错 | 过期 generation 不作用于新周期；fetch / put / close 与回收交错时，不重复退役、不误杀已借出的实例 |
| 组件压力与关闭 | 压力回收只选 idle，之后池仍可使用；Sentry 关闭后完成所属 Worker 与共享资源的原有清理，共享网络组仍有成员时沿既有生命周期保留 Sentry |

只有既有测试抓不到的新行为才补最小复现，不按表中每个条件排列组合增加测试。

性能验收同时记录常驻负载的总 PSS、idle 数与实际退役时间，并对比“阈值内复用”和“过期后再次 fork/exec”的成本。过期回收会使之后的请求重新承担 AMS / ART 出生，这是释放内存的既有代价。保留当前目标值是否合适，以这组同产物测量决定；本次不预报收益百分比。

## 4. T1 / T2：同步契约与缓存文档

以下漂移已经由现行源码确认。T1 的池文档随代码和测试同一提交更新；T2 可独立提交。

| 文件 | 需要修正的内容 | 维护后的事实来源 |
|---|---|---|
| [core/AGENTS.md][core-agents] | “无额外空闲数量上限”与现有 cap=4 冲突 | 引用池策略，避免再维护另一份保留规则 |
| [测试概览][test-overview] | 六 idle、所有峰值原实例保留等旧预期 | 与修改后的 ExecutorPressureTest 观察目标一致 |
| [验收标准][validation] | 不设 idle 上限的旧要求；Room 缓存 load / replace / rollback 的旧验收 | 池行为和 Rust 持久缓存分别链接到各自契约与测试 |
| [executor 池][pool-doc] | 45 / 90 秒年龄策略与当前 active 分支不一致；“任何借出都取消 timer”也需随 T1 修正 | 写清常驻 active 与其他 idle 的独立回收关系、计时阈值与死亡确认 |
| [shim 概览][shim-overview] | DBT 缓存仍描述 SQLite / Room | 链接 Rust 缓存格式与生命周期 |
| [运行时内存][memory-doc] | Kotlin Room BLOB 等旧描述 | 链接共享 L2 与执行端 L1 的现行职责 |

**缓存实现本身保留。** [Rust 持久缓存替换提交][rust-cache-commit] 已经完成按需 pread、追加发布、文件索引与 writer 协调；[L1 回收提交][l1-commit] 已有紧凑 Executable、L1 限额与整窗释放后的代码页和堆页归还。后续的[热入口重入优化][reentry-commit]、[序列化与冷恢复优化][serialize-commit]也已经落地，不能重新列为尚未实现的优化。

唯一格式事实来源是 [shim/src/runtime/cache.rs][cache-code] 与 [DBT 缓存说明][cache-doc]；[数据库说明][database-doc]继续说明 Room 所负责的 Supervisor 数据。修改验收条目时核对当前 Rust 测试，不能只把 “Room” 字面替换成 “Rust”。

## 5. T3：冻结同一产物的验收

项目已有完整验收记录和后续定点真机验证。本项解决的是**改动后的版本、输入、安装产物与结果对应关系**。[ARM64 记录][acceptance]、[x64 验收入口][x64-validation]、[性能结果][shim-results]中的历史记录继续按原版本保留；不将旧数据挪作新提交的性能成绩。

### 5.1 冻结内容

每一轮记录：主仓 SHA、子模块 gitlink、构建命令与 debug / release、产品 APK 和测试 APK 的 SHA-256、实际使用的 runsc SHA-256、测试 ELF / rootfs 与镜像输入、工具版本、设备型号 / Android API / 页大小 / CPU 配置、原始报告目录与比较用参考轮。测试期间保持源码、安装产物和输入一致。

设备实验串行执行；正在运行 baseline 或容器时不安装 APK。Gradle 的 device 入口会准备生成代码和 runsc，但不自动安装产品 APK；“同一分支”不足以标识实际安装产物。[设备工具][device-main]、[测试总则][agents]

### 5.2 必须保留的验证层次

| 层次 | 验收内容 |
|---|---|
| T1 定点 | 修改后的 ExecutorPressureTest；常驻 active + idle TTL；组件压力；重复 fork/exec；容器关闭 |
| ARM64 产品 baseline | 固定上游版本、目标 / shard / 时限、Jobs2；逐项比较冻结通过集合，按仓库要求零回退；失败目标的同设备、同产物完整单跑记录按原规则保留 |
| x64 产品验收 | 当前固定 Box64 官方测试清单、原参数与输出判定，走已安装 APK / runsc / binfmt / Sentry / executor |
| Docker 与生命周期 | 保留 run / exec / top / stats、网络、卷、restart policy、live cp 及 BuildKit RUN / COPY / ADD / 缓存 / 挂载等现有代表性场景；重点复验常驻容器、共享网络容器组、Supervisor 更替与 Engine / Sentry 级联 |
| 真实性能 | 真机 release APK 的完整程序、fork/exec、启动、稳态与 PSS；分开记录首次启动、已有容器冷进程启动、预热、磁盘 L2 / 内存 L1 条件；syscall 与整程序给出多核配置 |

x64 gVisor syscall baseline 和 `box64-suite` hosted 结果是诊断，不代替 Box64 产品链验收。Go 资源 FD 测试使用 go:embed backend，不代替 APK ProxyFd 的生命周期测试。现有 `detach_survives_supervisor_death` 验证常驻 guest 与认养后的操作，不覆盖旧 ProxyFd 未触页 / 重新 fault，也不覆盖死亡瞬间仍在出生的 executor。[runsc 生命周期用例][runsc-lifecycle]、[Go / runsc 驱动][gotest]

### 5.3 已核对的入口

以下从仓库根目录执行，SERIAL、ANDROID_ROOTFS 和报告路径替换为实际值；完整前提以[测试概览][test-overview]、[上游测试说明][upstream-doc]和[x64 验收][x64-validation]为准。instrumentation 需要已安装同签名产品与测试 APK，并准备 App 私有 files/upstream-rootfs-arm64/bin/busybox。

```sh
# 修改后的 executor 压力 / 生命周期测试
./gradlew device --args='instrument -serial SERIAL com.github.rosetta.app.ExecutorPressureTest'

# runsc 的 Android 集成测试；rootfs 为设备上的绝对路径
./gradlew device --args='runsc -serial SERIAL -rootfs ANDROID_ROOTFS'

# ARM64：已冻结 ELF 可复用；900 秒只针对无上游声明的补充目标
./gradlew device --args='upstream -serial SERIAL -supplemental-timeout 900'
./gradlew device --args='upstream-compare -reference-run REFERENCE/summary.json CURRENT/summary.json'

# 官方 Box64 清单与已安装产品链验收
./gradlew device --args='box64 -list'
./gradlew device --args='box64 -serial SERIAL'
```

报告与指纹留在被忽略的 tests/build/reports；正式文档只保存结论、条件和稳定入口，不提交原始日志、APK 或测试二进制。本文列的是后续验收入口，本次文档新增没有执行设备测试。

## 6. T4：继续优化当前产物的实际成本

继续按[性能归因标准][performance-doc]执行。已有[系统调用性能报告][syscall-todo]以 d8e1ec8 为源码基线，晚于它的两项 shim 优化已改变热入口与冷恢复成本；实施前逐项对照现行源码，不直接复用旧版“每次仍取哪些锁”的描述或待办状态。

执行顺序：

1. 在当前 release APK 上重建完整 syscall 往返、fork/exec、完整应用启动与 PSS 基线；明确普通调用、映射服务、Worker 出生和缓存恢复各自的路径。
2. 对仍存在的候选做同层对照，区分执行 CPU、锁等待、调度等待、I/O 与缓存状态，保留未归因部分。
3. 仅在影响可测、语义与生命周期有明确实现方案时修改热路径；涉及跨 Go / Rust 写入和失效契约的改变，按仓库要求先评审方案。
4. 用相同输入复验完整普通程序、吞吐、CPU 与内存，同时执行受影响正确性用例。某项 syscall 或微基准变快不单独构成完成。

此前已有 release APK 真机整程序优化记录；本项不把它们否定，也不把它们与独立 hosted、不同设备或旧提交的数据拼成当前成绩。优化目标是当前剩余成本，不是预先指定必须删除某一机制。

## 7. T5：以可删除补丁为单位减少 fork

当前保留 gVisor、Moby、BuildKit、platforms 与 sys/mount 的必要适配。containerd 是原版依赖，runtime / snapshotter / differ 插件已经位于主仓；Box64、tini、gfxstream 也没有该项目 fork。Arcane UI 和 MobileGlues 的修改属于各自功能边界，不能靠更换 Engine 拓扑消除。[依赖清单][third-party]、[Engine 补丁][engine-fork]、[gVisor 补丁][gvisor-fork]

可继续推动的通用修复包括 ICMPv6 错误码处理、bridge FDB、overlay 已映射文件 copy-up 时的可读 FD、arm64 vsyscall 等已有修复主题。逐项以当前补丁和上游接口为准，区分纯修复与 Android / hosted 的专用机制。

每个候选的完成条件：

- 先核对上游是否已覆盖；已有修复直接评估升级，尚未覆盖才准备上游提交，并说明独立于 Rosetta 的问题、最小复现与相应测试。
- 上游接纳后，升级到包含修复的固定版本或提交。
- 核对主仓与所有适配调用方，执行受影响的标准 Linux 行为和 Android 产品行为验证。
- 删除已经被上游覆盖的对应修改，更新分支说明和主仓 gitlink，给出实际减少的修改范围。同一提交中的其他必要修改继续保留：例如当前 overlay 提交还包含 OCI whiteout 与 dentry 缓存，copy-up FD 修复被覆盖不等于整个提交可以删除。

上游是否接纳由相应项目决定。仅提交上游 PR、把差异挪回主仓、重新命名 fork 或压缩提交数，都不记为已减少维护成本。当前没有“可立即删除整个核心 fork 且效果不变”的待办。

## 8. T6：KSP 输出追踪

[core/build.gradle.kts][core-build] 将生成 manifest 的路径作为 manifest.out 传给 KSP；[RosettaProcessProcessor][ksp-processor] 直接向该外部路径写文件。目前对 kspDebugKotlin / kspReleaseKotlin 设置 `outputs.upToDateWhen { false }`，原因是失败构建后的增量状态可能认为最新而实际缺输出。这是有具体故障依据的保护，不能只为减少重跑直接删除。

本项范围是让 KSP / Gradle 正确追踪 manifest 和相关生成物的输入、输出及消费依赖，再判断能否移除强制重跑。沿现有生成、manifest 合并与任务体系完成；不恢复已删除的 stageRoleServices 或另一套手工生成流程。[恢复现有生成方式的提交][ksp-commit]

验收覆盖首次干净构建、第二次无改动构建、删除生成 manifest 后重建，以及失败构建后重试。debug / release 的最终 merged manifest 继续包含既有 512 个普通 Worker Service，并核对三个角色工厂的生成 / 注册与原有启动行为。收益按构建耗时和实际执行任务记录；这是低优先级构建维护，不影响前述运行时拓扑判断。

## 9. 不并入本轮优化的能力边界

以下边界应在产品与对应功能文档中准确表达；只有新增需求要求改变它们时，才另行评审和排期。列在这里不代表用户已批准相应重构。

| 边界 | 本轮处理 |
|---|---|
| 普通 App UID 权限共享 | 不承诺 isolated 级别或 native 被攻破后的 App / 租户隔离；保留当前选择 |
| ProxyFd 原所有者进程死亡 | 旧 FD 的未完成读取 / 冷页 fault 依赖原回调服务；SwapHost 影响后续打开，不能替换既存 FD / mmap。关闭 UI 与 Supervisor 进程死亡分开描述；保留 ProxyFd 主线 |
| 跨 Sentry 文件锁和 O_APPEND | guest VFS 文件锁与追加协调受 inode 实例边界限制；decorfs 的共享元数据桶锁是另一层。需要更强共享写语义的具体工作负载时再单独设计。[存储边界][decorfs-overview]、[追加实现][decorfs-implementation] |
| x64 兼容性 | 普通访存保持 STRONGMEM=0；跨进程、跨原子范围的 LOCK 保证也按现有内存序文档表达，不扩大为完整 x86 TSO 承诺 |
| 资源配额与设备条件 | CPU / memory 的视图和报告不等同宿主强制硬配额；pids.max 单独按已实现行为处理。当前 4 KiB 页与地址空间窗口要求继续保留。[内核能力][kernel-capabilities] |
| Engine 生命周期与网络范围 | Engine 死亡会停止所属 Sentry，不承诺 live-restore；Docker host 模式是既有虚拟网络语义。Android DNS relay 的记录类型范围保持现行说明。[Engine][engine-overview]、[网络][network-doc] |
| 图形能力 | winsys 的独立 Linux / PRoot / Mali 验证不等于已接入 APK 的完整 Rosetta 桌面图形链；继续沿[图形调研][graphics-todo]单独规划 |

依据：[生命周期与池][pool-doc]、[资源实现][asset-files]、[x64 内存与原子][x64-memory]、[架构总览][architecture]及各子系统文档。上述边界不作为 T1～T6 的完成前置，也不以新增默认复制、独立资源服务、全局锁服务或虚拟机作为本轮解决方案。

## 10. 实施顺序与完成记录

- [ ] T1：修正 idle TTL、相关旧断言与池文档，同一提交完成；保留行为和资源证据。
- [ ] T2：更新缓存文档和验收描述，清除旧 Room DBT 缓存叙述，链接唯一事实来源。
- [ ] T3：冻结修正后的源码、产物与输入，完成 ARM64、Box64、Docker 和生命周期验收，记录零回退比较。
- [ ] T4：在当前产物上定位剩余成本，按实际收益推进优化；每个实现单独记录验收，不等待无关优化积累。
- [ ] T5：逐项登记通用修复的上游状态；达到上游覆盖与回归条件后删除补丁。
- [ ] T6：按构建维护排期修复输出追踪，验收通过后再移除强制重跑。

T5、T6 可独立进行；每一组运行时改动完成后更新其冻结验收轮。完成记录填写对应提交、产物指纹与验证结论，不能仅凭复选框或“测试全绿”替代具体证据。

[baseline]: https://github.com/Android-Subsystem-for-Linux/rosetta/commit/14394366614964a17c02cc10a2ad60e50bea42f9
[agents]: ../../AGENTS.md
[architecture]: ../architecture/overview.md
[core-agents]: ../../core/AGENTS.md
[stubhost]: ../../core/pkg/sentry/platform/systrap/stubhost_arm64.go
[pool-doc]: ../workers/executor-pool.md
[executor-test]: ../../app/src/androidTest/java/com/github/rosetta/app/ExecutorPressureTest.kt
[asset-files]: ../../core/src/main/kotlin/com/github/rosetta/core/SupervisorAssetFiles.kt
[x64-memory]: ../shim/x64/memory.md
[engine-fork]: ../engine/fork.md
[engine-overview]: ../engine/overview.md
[decorfs-overview]: ../storage/decorfs/overview.md
[decorfs-implementation]: ../storage/decorfs/implementation.md
[kernel-capabilities]: ../runtime/kernel-capabilities.md
[network-doc]: ../runtime/network.md
[gvisor-fork]: ../gvisor/fork.md
[third-party]: ../development/third-party.md
[test-overview]: ../testing/overview.md
[validation]: ../testing/validation.md
[shim-overview]: ../shim/overview.md
[memory-doc]: ../runtime/memory.md
[cache-doc]: ../shim/cache.md
[cache-code]: ../../shim/src/runtime/cache.rs
[database-doc]: ../storage/database.md
[acceptance]: ../results/acceptance.md
[shim-results]: ../results/shim.md
[x64-validation]: ../testing/x64-validation.md
[upstream-doc]: ../testing/upstream-tests.md
[device-main]: ../../tools/device/main.go
[gotest]: ../../tools/device/gotest.go
[runsc-lifecycle]: ../../core/cmd/runsc/lifecycle_integration_test.go
[performance-doc]: ../testing/performance.md
[syscall-todo]: Syscall_Performance_Analysis_2026-11-28.md
[graphics-todo]: Android_gVisor_VK_GL_Research_2026-11-21.md
[core-build]: ../../core/build.gradle.kts
[ksp-processor]: ../../ksp/src/main/kotlin/com/github/rosetta/ksp/RosettaProcessProcessor.kt
[idle-ttl-commit]: https://github.com/Android-Subsystem-for-Linux/rosetta/commit/f7bc1076a41778debae27e879eea1173a142ccbd
[idle-ceil-commit]: https://github.com/Android-Subsystem-for-Linux/rosetta/commit/ea944757d01047a9df80775c3fd195fae8cc0bcd
[rust-cache-commit]: https://github.com/Android-Subsystem-for-Linux/rosetta/commit/9a1c5ea104bf1c005a79c6c557ebaa580e0905ad
[l1-commit]: https://github.com/Android-Subsystem-for-Linux/rosetta/commit/fff3e03483a6c8ba638a2afe31cbface60c73c36
[reentry-commit]: https://github.com/Android-Subsystem-for-Linux/rosetta/commit/350e8a289ccf59d8da25883346a4f40b067de01f
[serialize-commit]: https://github.com/Android-Subsystem-for-Linux/rosetta/commit/7b51c6ff472896f18826ea621abb9bdb14b4dd16
[ksp-commit]: https://github.com/Android-Subsystem-for-Linux/rosetta/commit/111cffe563dabb0a251021af3e6db985795e08d0
