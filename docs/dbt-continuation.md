# DBT 重构接续记录

接续日期：2026-10-02。原会话：`01a0d6a4-ac78-7150-a56b-9f55e4f9ee60`。

**2026-10-05 已本地合入并回 main（本段优先于下文旧状态）**：baseline-008 全量 231/255 PASS、24 个历史 FAIL，三组对照零回退，已按用户授权快进合入并切回 `main`。systrap/boot 宿主接入单独提交 `56a5207`，Rust DBT 与 isolated Worker 重构提交 `c9d1e23`；另以 `846983b` 仅删除 SystemService 文件末尾多余空行，已逐字核对其正文与测试快照一致。原工作分支仍保留，原有 `.zcodeignore` 本地配置保持未跟踪；没有推送分支。gVisor 仍为 `83dac9df178d5c0a4f710d184fe064b0433cc3b5` 且干净。最终 main 状态、提交和证据哈希见 baseline-008 的 `main-integration.json`/`collected-sha256.json`。正式性能、全 ISA、权限/缓存治理、API 26 和 72 小时待办没有因本次回 main 被删除或宣告完成。

**2026-10-05 baseline-008 完整验收结果（本段优先于下文旧状态）**：全部 255 项重新执行并收齐，**231 PASS、24 FAIL，≥229/255 且逐项零回退**。历史 229 清单、baseline-001 和 baseline-007 已通过目标的三组对照均零回退；26 个原回退在本轮全量运行中全部通过，历史失败项额外转通过为 setns/proc。剩余 24 个失败均为历史失败项。arm64/4 KiB、两并发、600 秒、无过滤、没有复用子集结果。结束后再次核对冻结 APK/runsc、255 个输入 ELF、实现源码和全部 255 个 OCI 配置；测试 worker 全部回收，仅 Supervisor 存活。gVisor 工作树保持干净。完整结果、逐项表、哈希及校验见 `.tools/handoffs/01a0d6a4-history/baseline-008-full-20261005/`。用户已授权 baseline 没问题后回 main，现按此结果保存已验证改动并在本地集成；不发布或推送分支。正式性能、全 ISA、权限/缓存治理、API 26 和 72 小时待办继续保留，baseline 门槛通过不代表整体 DBT 目标完成。

**2026-10-05 完整 baseline 重跑及回 main 授权（本段优先于旧运行状态）**：用户要求“重跑 baseline，如果没问题了就回 main”。baseline-008 已从当前修复 APK `f2f57e938abfc8b90fbb89947d2c7032f9aa08a98e037b7be9f8a9c9e9e4d477` 重新执行全部 255 个原始目标，不复用 baseline-007 结果；arm64/4 KiB、默认两并发、每项 600 秒、无过滤。冻结源码、APK/runsc、原始 ELF 哈希、工作树及 index 补丁已保存。验收核对历史 229 清单和 baseline-001/007 通过项，要求 ≥229/255 且逐项零回退；通过后保存已验证改动并在本地合入/切回 main。当前 main 是工作分支祖先，未发布或推送任何分支。原始性能/全 ISA/权限/缓存治理/72 小时待办不由 baseline 结果自动关闭。

**2026-10-05 baseline-007 最终失败项复验（本段优先于下文历史状态）**：原 51 个失败目标全部收齐，**27 PASS、24 FAIL，26 项历史回退全部恢复**；原 24 个超时及 itimer/prctl 两个功能失败均完整通过，没有增加限时或筛选子用例。proc 是本轮额外转通过的原历史失败目标，剩余 24 个失败均属于原历史失败项，socket_stress/wait 按原限时以 rc=124 结束。两并发、600 秒、arm64/4 KiB；两个完整 socket 目标先运行，其日志、结果及来源一并收录，其余 49 项随后运行。当前 APK 为 `f2f57e938abfc8b90fbb89947d2c7032f9aa08a98e037b7be9f8a9c9e9e4d477`，结束后再次核对设备安装文件、冻结 APK/runsc 和 255 个输入 ELF；实现源码无变化，只有接续文档更新。gVisor 保持 `83dac9df178d5c0a4f710d184fe064b0433cc3b5` 且工作树干净。测试结束后仅 Supervisor 进程存活。结果、完整逐项对照与校验在 `.tools/handoffs/01a0d6a4-history/baseline-007-failed-20261005/{report.md,comparison.json,collection-status.json,collected-sha256.json}`。本段仅完成这轮 26 项修复和全部失败项复验；**修复版完整 255 项、正式性能、原始全 ISA/权限/缓存治理和 72 小时门槛仍未完成**，不能把旧版通过项拼成当前版本的完整验收成绩。

**2026-10-05 回退修复阶段结果（本段优先于旧运行状态）**：baseline-007 的 26 个历史回退目标已全部以 PASS 结束：原 24 个 rc=124 目标及 itimer/prctl 两个 rc=1 目标均恢复。全部失败项复验目前是 49/51 已完成、27 PASS/22 FAIL；socket_stress/wait 两个原历史失败目标仍等待原 600 秒期限内的结果。阶段结果不能替代 51 项最终收集，也不能冒充修复版完整 255 项验收。

**2026-10-05 用户补充更正**：“用 source-equal 版复验全部失败项”同样作废，不构成用户指定技术方案；按代发消息之前的原计划继续。下文 source-equal 是执行端优化实验及当前冻结复验产物的名称，由助手根据证据选择，不是新增用户要求。有效任务仍是修复 26 项回退并重跑全部失败项，原始要求继续有效。

**2026-10-05 source-equal 复验（本段优先于下文历史状态）**：用户更正两条代发消息全部作废，按原计划继续修复 26 项回退并复验全部失败项；source-equal 是助手选用的实验产物，不是用户指定方案；期间停止和重连只是连接问题。baseline-006 已中止并保存 aborted/清理记录，不能再称为正在运行或完整复验。当前设备安装的 source-equal APK SHA-256 为 `f2f57e938abfc8b90fbb89947d2c7032f9aa08a98e037b7be9f8a9c9e9e4d477`，六轮原生 A/B × 信号次序和宿主 Rust 51 项已通过。源码检查直接比较当前映射的已使用范围与不可变快照，保留全部 syscall/交接/ISB 校验和同步故障处理；没有复用源码字节、放宽阈值或增加内核/systrap 协调。单个 TCP 10000 次连接子用例约 20.8 秒，只是定点证据。两个无过滤完整 socket 目标已经通过：inet 529 PASS/6 上游跳过，dgram 624 PASS/24 上游跳过，均在 600 秒内以 0 退出。baseline-007 已冻结同一 APK/源码/runsc，并核对 255 个原始 ELF；收录这两个目标的完整日志和来源后，继续其余 49 个失败目标。默认两并发、600 秒、无过滤不变，最终结果未完成前不宣告 26 项全部恢复。原始要求和最终完整 255 项/性能/72 小时门槛继续保留。

**2026-10-04 baseline-006 失败项复验（本段优先于下文历史记录）**：用户要求的 26 项历史回退继续修复，原 51 个失败目标正在完整复验。baseline-002/003/004/005 是已保留日志、标记 aborted 并清理运行中容器的探索版本，不能算完整复验。当前 baseline-006 使用 APK `e92948f275c55458d39a351d0727a3a71b0cd895068c8f7793c2eeec0beb215c`，安装路径 hash 已核对，255 个输入 ELF 再次逐项匹配历史清单。并发改回 runner 默认 2，单项仍 600 秒、无过滤、全部 51 目标；四并发的未达标记录继续保留为性能证据，不将两并发结果冒充四并发性能。完整 pipe 已以 0 退出，160 个子用例中 156 PASS、4 个上游条件跳过，约 288 秒；其余目标仍在收集，以 `baseline-006-failed-20261004/comparison.{json,md}` 为准。

缓存格式 7 按整页源码指纹和入口配置聚合发射物，一次只读 FD 装入多个块；每个内层块仍核对完整编译输入键，跨页变化不能因首页相同而命中旧区域。本地页记录按 LRU 限制 64 MiB/4096 页，单页最多 1024 入口；上传仍沿用同样两个类型化 CacheKey 的 FD 方法、完整 EOF/SHA-256/长度验证、8 并发、5 秒期限和 Supervisor inode 预算，没有新增提交或协调方法。旧格式不迁移。

源码检查仍在 syscall/交接/ISB 比较全部已发布代码。只复用按发布修订号及映射变化失效的页面清单、地址投影和保护状态，不复用源码字节。原生叶复制只允许三个源 load 的同步 SIGSEGV/SIGBUS 重定位到失败返回，不跨 Rust 析构/锁帧 longjmp；失败回到 `process_vm_readv`/文件读取。新增真实探针验证不连续源页、空地址故障、截断 memfd 的 SIGBUS 和失败后 buffer 重用。现有 Android syscall 只读本进程，不读取其他 PID，不修改内核、systrap 消息或通知机制。原生复制、元数据复用和缓存格式 7 的每个主要版本均通过六轮 A/B × 信号安装次序的 113 差分及跨进程/新增独占调用检查；宿主 Rust 51、Supervisor 16 及纯缓存 codec Miri 通过。诊断版本确认原生扫描无文件回退、平均约 98 微秒，单个 FD 循环约 31 秒；它是单并发定点证据，不能替代整体性能验收。

原始 DBT、isolated、完整 ISA/独占、权限、缓存治理、性能全表、最终修复版完整 255 项和 72 小时门槛均继续保留。当前子集尚未收齐，26 项回退未宣告全部恢复。

**2026-10-04 baseline 回退修复（本段优先于下文历史记录）**：baseline-001 已收齐 255 项，204 PASS、51 FAIL；与原始 229 清单逐项核对为 26 个历史通过项回退（24 个 rc=124、itimer/prctl 两个 rc=1），原失败项转通过 1 个。原始结果保持不动。用户明确要求修复这 26 项并重跑全部失败项；已冻结修复版 APK `2e68f6d99277e68c141c668f11d59d0eead72eadc8f9039f34624d7ef7bc4d97`，从设备安装路径重新核对 hash，正在 `baseline-002-failed-20261004/` 复验全部 51 项，4 并发、600 秒、无 GTEST_FILTER，255 个原测试二进制 hash 再次匹配历史清单。这一子集复验不冒充修复版完整 255 项验收。

吞吐修复在执行端：发布时合并各入口契约使用的源码页和实际字节范围，syscall/交接/ISB 仍逐字比较全部已发布代码；一次读取同一 EXEC 映射内连续数据，周期观察轮转预算为 128 页。页内未译过的数据不参与比较；矛盾契约、短读取和缺失页仍触发撤销，撤销时清除相应页面所有者。人工保护、dirty 路径、别名和前驱撤销仍保留。缓存常驻回调使用 JNA `Native.detach(false)`，由线程终结解除 ART 登记；UID/PID 台账查询增加索引，不跳过权限检查，不增加 Binder 缓存方法或共享协议。

prctl 的 Go 辅助程序实际在 PC `0x7020c` 触发编译 Input 错误：独占分支的一条放弃路径执行 guest BL，原编译器把它交给只处理区域内非调用分支的逻辑。现保留普通 guest 调用发射；修复前回归检查明确失败，修复后通过，并新增原生检查覆盖放弃/成功两条路径和完整现场。单独 ART 调整后 itimer Active 通过但 Idle 样本 91 仍失败；按页扫描后两项均通过，主线程样本分别 32/29，阈值仍为 80。该结果来自定点筛选，最终以本轮完整失败目标复验为准。

验证：Rust 49 项、Supervisor 16 项通过；纯页面快照及独占放弃调用的 Miri 各 1 项通过。六轮 A/B × Rust/Go 信号次序均通过 113 差分、跨进程写入及附加检查，包含新增的独占放弃调用。证据及失败复现日志在 `baseline-fix-20261004/`。gVisor 仍干净，未改变 systrap 布局、通知或内核功能；原始完整 DBT/isolated/性能/72 小时要求继续保留，26 项回退是否全部恢复尚待实际复验。

**2026-10-04 baseline-001（本段优先于下文历史记录）**：用户在接续原需求后明确要求“继续干，干到跑 baseline 为止”。已启动实际 isolated 产品的完整 arm64 / 4 KiB、255 项 baseline，4 并发、每项 600 秒，未改变历史通过判定和逐项零回退门槛。结果目录为 `.tools/handoffs/01a0d6a4-history/baseline-001-20261004/`；全部 255 个测试二进制与冻结的历史清单 SHA-256 一致。APK SHA-256 `9fe9ab2a1683546b74866acb02ea5fa9690c4e1d73b4dbe548eceae722acd04f`、runsc SHA-256 `bf028a9754e05369a7de25e84b61b0c2baa4388ad973aaf5acba373fd8312ba4`，源码快照和运行参数已冻结；本轮运行期间不替换安装产物。2026-10-04 04:26 UTC 的中间结果为 94/255 完成、76 PASS、18 FAIL、8 个历史通过项回退，未完成且不达验收。`comparison.json` / `comparison.md` 保存逐项对照与未完成状态，以后续完整结果为准。启动 baseline 不代表原 DBT、isolated、性能或 72 小时要求已经闭合。

本轮进入 baseline 前修复了实际 glibc 启动故障：SP 相对 load 改写继承 pin 的 guest 寄存器后，必须撤销 pin，避免后续访存沿用旧地址；修复后 `uname_test` 通过，并新增真实差分探针验证 SP 改写 x0。六轮 A/B × 信号安装次序的 113 项及附加检查通过。缓存增加按真实 Binder 死亡释放的 namespace 读 FD 保留、Supervisor 恢复元数据、旧 inode 预算、并发上传取消/超时检查，并用内存索引替代逐次 WalkDir；Supervisor 16 项通过。未响应 Sandbox 的停止增加限定期限和父 sentry 回收路径，但真实挂起进程验证尚未完成。Rust dev 使用 opt-level=2；观察线程每轮最多检查 128 块，syscall/交接/ISB 仍精确检查全部快照。以上调整没有关闭源代码校验、修改 systrap 消息协议或扩展 gVisor。全量日志暴露出的超时和 itimer SIGPROF 分配回退仍待定位，不把超时改判为通过。

冻结版本的完整宿主 Rust 46 项、Supervisor 16 项再次通过，日志在 `baseline-prep-20261004/{rust-all-final,supervisor-all-final}.log`。`baseline-001-20261004/collect.py` 随当前测试任务持续更新逐项对照；runner 打印完整总结或提前终止后，保存 `collection-status.json`、logcat 快照及 `collected-sha256.json`。该收集器只整理本次运行，不修改产品、重跑失败项或把未完成判为通过。尚未进行统一性能、敏感硬件和 72 小时验收。

**2026-10-04 接续 01a0fab1 的当前状态（本段优先于下文历史记录）**：已逐项核对原始 DBT 全文、review 后“ok开始干”、isolated 纳入同轮、允许探针而不跑完整 baseline、撤回代码写入协调、空库重装和单类实现约定。原文、后续人工消息的原件路径/行号及 SHA-256 保存在 `.tools/handoffs/01a0d6a4-history/continued-20261004/`；[完整需求对账](dbt-requirements.md)保留全部原目标和未完成门槛，不以本轮局部接通缩减范围。

本轮完成产品基础接线：SystemService 128 / SandboxService 512、ISystem / ISandbox、驱动 UID/PID 和不可变 instanceId 登记、Supervisor 恢复核对、sentry 子绑定解除、独立控制端点、原版两处实际中断路径的 tgkill 代理及 Sandbox 本地线程优先级。身份采集在 Supervisor Binder 入向线程完成；恢复不读 isolated `/proc`，不使用 AUTO_CREATE 冒充旧实例。Go 只保存类别和不透明宿主标识，组件选择仍仅在 Kotlin。共享 sysmsg / ThreadContext / 队列 / futex 布局未变；gVisor 仍为干净的 `83dac9df`，无 MM 通知、写入协调或环境迁移复活。

缓存按原方案使用两个类型化 CacheKey 的 FD 方法，无缓存对象和显式提交。生产 Bootstrap 不再带 cacheDirectory；Rust 通过 UniFFI CacheHost 取得只读文件 FD 或管道写端，后台写入。Supervisor 根据驱动 UID/PID 和 parent sentry 台账导出内部作用域，检查固定键、128 字节头、SHA-256、压缩/展开长度和完整 EOF；并发上传 8、期限 5 秒、可见文件预算 256 MiB，原子发布及 LRU。格式为 6，旧记录不迁移。探针才保留本地目录后端。未响应上传、长期空间含已 unlink 的活 FD、完整淘汰/并发同 key/权限矩阵仍待验证，不能称为缓存专项全部验收。

真实 arm64 / 4 KiB Android（Medium_Phone_API_36.1，SDK_INT 36）已从备份后的空库重装运行：isolated guest 输出退出；同容器 Exec 命中新进程的磁盘缓存；暂停/恢复、clone/wait4、暂停后 delete、gofer 死亡回收通过。35 秒不发送门铃后杀 Supervisor，AMS 自行重启认养，System 的两个 PID/UID 和 Sandbox 的 PID/UID 均保持原实例。类型化缓存版本记录在 `typed-cache-lifecycle/lifecycle-results.json`，APK SHA-256 为 `4b877c773eef584e896c9d09a8e5823be2585a29bf3e70c928b214652f41bb43`。结束后仅 Supervisor 是产品 FGS。最后的 FD 所有权/注释收口已联合编译，新 APK SHA-256 为 `44e5ff5b9fe607839cadd4dfde5a67939dac3117707b70c44c4270396a3aa023`；该产物的 isolated hello 也已重新运行通过。完整生命周期证据仍绑定前述类型化缓存版本，不用旧哈希替代新产物。

针对性验证：宿主 Rust 45 项、Supervisor 13 项、KSP 2 项通过；纯缓存编解码 Miri 1 项通过。文件 roundtrip 的 Miri 因不支持打开目录中止，未计通过，native roundtrip 已通过。诊断 APK 的 A/B × 三种 Go/ART 信号次序共六轮，每轮 113 差分及跨进程附加检查通过（`diag-final`）；这些 A/B 是普通诊断进程，不冒充完整 isolated 差分矩阵。独立原生缓存管道检查验证真实 128 KiB 背压和默认 SIGPIPE 下 EPIPE，不终结进程。Android sentry 的 5 项检查以 0 退出，原始 GoLog（PID 8909）另保存；stdout 为空，不能凭空 stdout 统计。

实测失败及修复保留原始日志：isolated 对 guest 源文件的宿主 PROT_EXEC 被拒绝，现仅给 arena 翻译代码宿主执行权限，映射簿保留 guest EXEC；原版 interruptStub 的直接 SYS_TGKILL 最初漏接导致暂停 EPERM，现只替换最后的宿主调用，目标选择和 ESRCH 分支仍按上游；正常 init 退出最初过早终结 System，现等待 runtime/执行端回收，控制端点在死亡哨兵确认之后释放。未用内核或 systrap 新协议解决。

**整体重构仍未完成**。继续完整独占/全 GPR+Q/稀疏及动态区域、完整 ISA 与任意信号现场、生产写入和调试同步、FD/共享字段授权与失败清理、API 26/敏感真机、缓存治理及完整 roundtrip/fork、寻址/arena/分支/trace 等性能工作。最后统一差分、Miri、性能全表、≥229/255 且逐项零回退和 72 小时持续负载。完整 baseline 尚未运行；本轮任何一次性探针都不替代最终验收。


**2026-10-03 最新追加范围**：用户要求 isolated-sandbox-plan.md 与 DBT 主线一块完成后再跑 baseline。按已完整读取的 434 行方案实施 Supervisor/System(128)/isolated Sandbox(512)、真实 Binder 身份登记、独立 godbus↔zbus P2P 的原始 tgkill 宿主代理及 Supervisor 两方法缓存。只授权该方案的具体宿主接线，不恢复 MM 通知或代码写入协调，不改变共享 systrap ABI，不引入旧数据库迁移。完整 baseline 在两部分全部实现后统一运行。

**本轮进展（exclusive-extent/isolated）**：独占源码分析会报告未读取的前向路径，执行端仅按需要扩大 256 字读取，当前最多 4096 字；条件的一条近 STXR 和一条下一页 STXR 不再误判为完整区域。已有映射之间的静态跨页路径因此融合，探针另检查实际已发布源码长度 ≥1025，排除模拟器忽略辅助访存造成的假通过。宿主 43 检查、新增 Miri 2 检查及六轮各 113 差分/附加检查通过。它仍不等于任意稀疏/反向区域或全 GPR/Q 压力已解决，Registers 缩块及未知动态出口继续是欠账。

isolated 的第一项生成基础已落地：注解 isolated 参数、KSP 多组汇总 Manifest 和冲突拒绝；两项测试覆盖 128/512 的 UID 策略和命名冲突，应用编译通过。真实 System/Sandbox Service、跨 UID Binder 登记、D-Bus P2P 和 Supervisor 缓存尚待接线，未运行半接通产品或完整 baseline。下一轮继续这些实现，不先跑非 isolated baseline。

控制基础继续实施：锁定 godbus v5.2.2/zbus 5.19.0，Go control.Client 已有端点所有权转换、EXTERNAL、无 destination 的类型化 Tgkill、未决上限、期限/取消、errno 与关闭行为。未把它接成旁路共享协议。Go 宿主/Android arm64 编译、Rust 宿主依赖检查和联合 Android 构建通过；Rust P2P 服务端、实际互操作和身份/服务/缓存接线仍未完成。SDK 专用 probe 的 macOS cargo check 失败已留存，不算执行或通过。

Rust 控制服务端现已在 runtime::sys 实施：SO_PEERCRED 创建 UID 校验、EXTERNAL、五秒握手限期，本进程 PID 验证后调用原始 tgkill 并回实际 errno。真实 Android Go/Rust socketpair 检查已通过成功/SIGCHLD/ESRCH/EINVAL、64 并发、预取消、断线和错误创建 UID 拒绝；native APK/检查 ELF 编译成功，证据在 isolated/control-interop-run-final.log。诊断同为 shell UID，不冒充实际 isolated 授权验证。下一轮重点为服务分组和真实 Binder 登记、控制 FD/Engine 停止/优先级接线及 Supervisor FD 缓存；不运行完整 baseline。

**最新执行授权（2026-10-02）**：用户明确说“你可以做探针试验的……只是不要跑完整的 baseline”。允许现在运行针对性探针、差分案例及相关检查，暂不运行完整 baseline；本条覆盖下文历史“仅编译、完成后才运行”的限制。原统一验收目标不变。历史编译记录仍不能当作已运行通过。

**最新数据库约定（2026-10-02）**：用户明确要求“不要原始数据库，不写数据迁移代码，直接卸载重装”。已删除 migrateHostBindings、旧 slot/capacityAnchor 兼容和迁移探针，只初始化当前 workers/containers 表与唯一绑定索引；未修改 xattr provider。测试设备 emulator-5562 已成功 uninstall/install com.github.rosetta.app，安装后 files/databases 均不存在，再从空库启动专用 OCI guest，输出 DBT_LIFECYCLE_EXEC 并以 0 退出。联合编译成功；无 NativeEnvironment/Go 环境补丁、无代码写入协调接口。证据在 fresh-install。

**review 后继续实施的当前结果（2026-10-02，lifecycle-final）**：用户以“ok开始干”授权继续完整 review 计划。最新产品 APK `bc4e5304c2a29648390863077cc6c937c3247ad86b914947e48d4556d7176754` 已验证运行中与暂停中的 Supervisor 死亡恢复：两次都先保持 35 秒不发送门铃、杀掉唯一 Supervisor，再等待 AMS 自行重启并完成认养，随后才查询状态。原 sentry/gofer/executor PID 保持不变，恢复后 Exec/Pause/Resume 成功，暂停状态认养后 delete 完整回收。连续 12 次 Exec 前后，sentry/gofer/executor/Supervisor FD 数分别保持 117/123/93/100。gofer、executor、sentry 及客户端分别被杀后父命令以 137 结束、全部 worker 回收；clone/wait4 输出并正常退出。结束后仅 Supervisor 是 FGS。这是针对性生命周期检查，不是性能、baseline 或长稳验收。

本轮发现并修复两层真实生命周期问题：Supervisor 死亡后 AMS 会先排队销毁只被它绑定的 sentry，死亡回调里的 startService 已经太晚；因此 sentry 在内核存活期预先持自身绑定，终结时解除。临时绑定不能维持恢复中的 Supervisor，而后台重新 startForegroundService 在门铃短时豁免过期后又会被拒绝；因此 Supervisor 返回 START_STICKY，由 AMS 重启既有 FGS，sentry 只等待认养，UI 显式启动该唯一 FGS。未修改 Go/systrap 或添加执行端缓存通知。Kotlin 的旧数字槽位兼容解析也已删除。

最新 Android arm64 检查实际通过：Supervisor 台账 11 项、sentry 入向 FD/并发启动 5 项、boot 关闭后的控制拒绝 1 项。后两组因 gomobile 将输出导向 logcat，另保留对应 PID 的原始 GoLog。lifecycle-final 的前两次恢复失败、后台 FGS 拒绝、探针脚本错误与最终结果均保留；旧版本成功不覆盖当前版本。Miri 的 isa/translate/source/abi 合计 33 项通过，arena 因 PROT_NONE/权限切换不受支持而中止，7 项不能计为通过。剩余通用独占/生产缓存一致性/性能工作仍在推进，未运行完整 baseline。

**当前性能定位（perf-probe-001）**：十核小样本校验通过，但首个产品是未优化 Rust dev，不能据此判定目标。已修复 AGP Release/RelWithDebInfo 生成目录不符，并按变体隔离 JNI 交付；debug/release/probe 联合构建通过。Rust 冷路径记录 lookup/dispatch、源码扫描、disk/translate/publish 累计时间，不增加生成码、共享 ABI 或 Binder 接口。在 dirty 集合为空时免去重复别名查找，仍比较全部源码。优化后的六轮 A/B × 三种信号次序每轮 113 案例和跨进程写入全部通过。

同 ELF、多入口 64×1000 的 release 三组交替对账全部校验通过，热态中位数 before 39.92 ns/次、after 30.76 ns/次，扫描累计时间/页的中位数 30138→25986 ns；样本波动大、包含锁等待，不作为正式达标成绩。原 APK、ELF、逐轮值、hash 和日志已保存。下一项核对 guest ISB 的即时同步保证；只依赖周期扫描不能证明它。最新完整源码快照为 progress-017，后续未完成内容不算验收完成。

**2026-10-03，instruction-sync**：已修复 ISB 仅原样执行导致后继沿用旧翻译的问题。ISA 分类 InstructionSync，翻译在该处结束并复用现有 Rust SourceCheck；校验源码和前驱后，从下一条逻辑 PC 恢复。无 Go/内核/systrap、Binder 或共享布局扩展。仅 probe feature 可暂停周期观察，排除异步兜底：guest 发布 entered 后，写入者改码再发布 ready；NOP 为旧值、ISB 为新值，并核对完整现场。本地与真实另一 AMS 进程均通过，六轮 A/B × rust_only/go_before/go_after 每轮 113 差分及全部附加检查通过。当前 APK 的 OCI hello、clone/wait4 正常退出，宿主 41 检查及新增 Miri 检查通过。NDK oracle、APK/hash、原始结果在 instruction-sync，最新完整源码快照为 progress-018。

间接提示成对读取实验通过宿主/Miri/六轮差分，但三组 100 万次 release 对账的其他核出现未解释的波动/退步，暂未接受；仅恢复该实验修改的 isa/encode.rs 和 translate/block.rs 到 progress-018，保留 ISB 修复和源码扫描优化。before/after APK、逐轮数值、原始日志和撤回决定在 indirect-pair。不能把单个核改善写成整体性能完成。

后续重点为合规复杂独占序列中的辅助访存、生产外部写入/调试同步、原型寻址/arena/间接跳转优化、磁盘缓存/fork，以及最终性能和逐项零回退。Arm 对含 ISB/间接分支等序列本身不承诺独占进展，但不能借此掩盖翻译器在原本合规序列中新增的访存。完整 baseline 当前仍禁止，未宣布重构完成。

此前 Supervisor 6410 已在旧库副本、app UID、工作目录 /、空 TMPDIR/SQLITE_TMPDIR 下定位到新增 parent_worker_id 回填关联 UPDATE；该迁移路线已按用户要求全部废弃，不恢复、不导入旧库。

**用户再次明确的最高实施边界（2026-10-02）**：重新完整读取原始 DBT 请求和 253 行计划。sentry 尽量沿用原版 systrap，a64shim 在 AMS 创建的进程中复刻 stub 环境，bug 隔离在执行端；只保留 §4.3 的 S1–S6。任何新增内核或 systrap 功能扩展必须先取得明确允许。此前写入协调及后来新增文档条目是助手实施偏离，不是用户批准。

已直接 reset gVisor 到 `83dac9df178d5c0a4f710d184fe064b0433cc3b5`，两个通知提交及后来两个 revert 均不再位于当前历史。已删除 ICodeWriteCoordinator、Go backing 索引/租约、Binder/UniFFI 接线、Rust 写入租约/控制线程及专属检查；仅保留执行端本地写保护、源码校验和缓存管理。撤回前 116 个文件及完整 gVisor 历史保存在 progress-014。上游 unmap 的代码已恢复，投影范围处理放回 a64shim。

prepareNativeEnvironment 和 prepareHostEnvironment 已撤掉：只确认过 Supervisor 初始化 6410，尚未定位具体 SQL，不能据此改变全部 worker/xattr 的环境。此前 probe-006 的启动通过使用了已撤回的环境配置，不能算当前版本启动通过。后续须定位新增数据库操作的实际问题，保留原 xattr 行为。

## 最新已执行结果（2026-10-02）

**最新一轮（progress-014）**：此前 39 项宿主检查增加动态出口热路径回归后，40 项全部通过；诊断 APK 的六轮 A/B × 三种信号次序再次全部通过，保存于 probe-007。每轮仍为 113 个原生差分案例，另实际执行未知动态独占、直接/动态跨页独占、全部 GPR/Q 压力及 25 个动态取指故障检查。窗口外 radix 保护页故障归一为 guest 未映射取指 code=1，原 PC 从回译后的目标寄存器取得。BR/RET 的热命中不再提前写 requested_pc/contract，BLR 等会改写目标寄存器的路径仍保留提前保存；持久元数据格式升到 5。敏感硬件上的通用独占仍未完成证明：跨区及全部 Q 压力路径仍有辅助访存/缩块，模拟器通过不能被写成全部硬件保证，也没有采用弱化为 CAS 的替代语义。

**真实 OCI 链路已开始执行**：probe-006 保存产品 APK/guest/CLI 哈希、配置、原始日志和 results.json。专用无 libc guest 通过 Supervisor → sentry/gofer/executor 输出并正常退出；零 syscall init 的 Exec、Pause/Resume、恢复后 Exec、运行中 kill、暂停时 delete 都通过；客户端被杀后容器与全部 worker 回收；executor 被杀时父命令以 137 结束且 worker 回收；clone/wait4 通过，日志记录父/子 executor PID 19925/19949。结束后仅 Supervisor 保持 FGS。旧数据库已备份并以 immutable 只读方式确认 integrity_check=ok。没有运行完整 baseline。

本轮真实启动修复了仅编译未发现的问题：Go 的临时目录快照需在绑定启动入口显式设置（Kotlin 同时设置原生环境）；首次 unmap 尚无 backing 索引时不能写 nil map；guest 上限低于独立 stub 区时不能计算上方 munmap 的无符号负长度。新增首次 unmap 回归及原三项代码协调检查在 Android 实际通过（四项）。CLI 接上现有 IContainer.exec，修复 stdin EOF 句柄关闭、EOF 后继续监听客户端死亡、单一网络读者及 stdout/stderr 句柄关闭；kill --all 支持标准参数次序。早期 SQLite 错误和两次 sentry panic 均在原始日志中保留，最终通过不抹掉它们。无 gVisor MM/Kernel 通知恢复或第三方推送。

下一步仍包含 Supervisor 死亡后的认养、gofer/sentry 死亡及更完整 FD 回收；敏感硬件/通用独占、生产代码写入/调试同步；Miri、完整性能与 72 小时。完整 baseline 当前仍禁止运行，最终逐项 ≥229/255 零回退门槛保留。

- 在 `emulator-5562`（arm64-v8a、API 36、4 KiB 页）实际安装诊断 APK。最新六轮 A/B × rust_only/go_before/go_after 均 PASS；每轮执行 113 个差分案例，SM3/SM4 的四个案例因 HWCAP 缺失明确跳过。原始日志、结果、环境、APK 与内含 ELF 哈希在 `.tools/handoffs/01a0d6a4-history/probe-002/`。这是针对性产品路径探针，没有运行完整 baseline，也没有完成性能/72 小时验收。
- 六轮都启用真实跨进程写入：Binder 复制 memfd 给另一 AMS Service，远端 `pwrite` 返回实际 PID，Rust 强制核对与执行端 PID 不同。覆盖无通知改写正在运行的循环、dirty 融合独占区域内部回边改写、显式租约改写及两个 EXEC 别名失效。有限 dirty 独占循环必须 STXR 成功，不能以持续失败通过。诊断服务验证产品 Engine；仍不等于生产 sentry/Binder 协调器与全部 MM 写入的完整集成证明。
- 宿主 arm64 Apple 的 39 项 Rust 单元检查已实际通过。源码批量比较、精确去重、保护位图回收、链接/代数、MSR/FP16FML、译码和独占发射均已执行；宿主 DBT guest 执行路径仍要求 Android。
- Android arm64 的三项树外 CodeWriteCoordinator 检查也已实际通过：多可执行空间去重暂停、新映射等待事务、写入方死亡撤销租约。使用此前撤回内核通知之后编译的检查件，仅运行 `^TestCodeWrite`，日志和二进制哈希保存在 probe-002；未运行完整 Go/OCI 或 baseline。
- 实测修复：文件别名空交集的 `then_some` 提前求值导致长度下溢；Stop 后再次队列等待重复撤销 active 计数；yaxpeax-arm 0.5.0 的 MSR Rt 少取一位导致高 GPR 重命名遗漏；FP16FML vector 漏译并统一 indexed 操作数；差分参照错误偏置纯算术的 x1；Go 初始化切碎窗口，恢复原生库初始化时的提前预留；Darwin 宿主缓存检查不能用 Linux CTR_EL0，改为 SDK 接口并由 bindgen 生成声明。NDK oracle 与 LLVM 编码源已保存在 probe-001。
- 探针增加检查点、panic 位置/栈、完整现场差异和唯一 run_id；Java 明确上报原生 FAIL，运行脚本不会读取旧轮次 PASS。此前失败及修复过程保存在 probe-001，不能只看最终通过日志。

剩余优先项：未知动态/跨区域独占及全部 GPR/Q 同时压力；生产 sentry 写入、调试写入、不可保护 backing 的完整同步；真正 OCI 启动/Exec/Pause/Stop 和死亡回收；之后性能、完整逐项 baseline（目前禁止运行）与 72 小时验收。观察线程的扫描周期不是架构同步或延迟保证；本轮探针不提供性能达标结论。

最新源码快照为 progress-014。以下 progress-012/013 及“仅编译、未运行”段落保留为历史记录；以本节实际结果覆盖。

## 此前实现记录

**最新边界（本节覆盖下文的历史 S7 记录）**：旁支 `01a0fbbc-c152-7f71-8d40-8e1b4e130597` 转来撤回 MM/Kernel 通知补丁的要求，用户随后在主线再次提供该聊天 ID。读取接口返回临时会话不支持轮次读取，未声称读到完整原文。gVisor 缓存通知补丁现已撤回，以执行端及树外宿主补齐等价处理；不自行恢复内核通知。

撤回前源码、补丁及完整 gVisor bundle 位于 progress-006。本地 revert `f8e749b0` 撤回 Kernel 转发，`fa4ef563` 撤回 MM 通知；当前 gVisor 内容与这两个补丁之前的 `83dac9df` 一致，工作树干净，未推送。core 的 MemoryWriteObserver/MemoryWriteLease 接线及专属测试已移除。映射管理、guest IC 维护、跨 worker 协调和显式租约保留。

发射物现保存精确源码快照，持久格式升到 3。上下文交接和 syscall 重取时校验全部缓存块，包含直连后继；变化后暂停执行者并撤销别名及不可变前驱。新增停住 task 后不通知、不 remap、不 IC 而改写后继的检查。产品、探针、宿主检查及树外代码协调检查二进制均已编译。

**未完成的一致性缺口**：执行端已接入源码观察线程，可在没有 syscall/队列交接的循环中发现改写，并通过既有暂停闸撤销别名及直连前驱；每次扫描之后等待 1ms，不等于保证 1ms 内发现。交接仍同步校验。执行端写保护、不能保护 backing 的严格处理、跨进程和调试写入的完整语义及性能仍须补齐验证，不能把观察线程或编译成功当成全部等价处理。

观察线程在 Stop 时被唤醒并回收。并发发布源码相撞时改为离开执行读闸、刷新快照并从 canonical 入口重试，不再把正常源码变化当成 worker 致命错误。发布去重也使用精确 source_words 比较，新增同摘要不同字节的检查；pread 的 EINTR 重试避免普通信号打断扫描导致退出。运行中改写探针先编译两个同 backing EXEC 别名，再不通知、不 remap、不 IC 地把正在执行的纯循环改成 SVC，要求两处旧代码都被撤销。这些检查仅编译，未执行。

源码比较现由纯 Rust 的 runtime/source 批处理：同一逻辑页在一次扫描内只读取一次，多个块及不同入口契约复用读到的字节；跨页逐段精确比较，短读/缺页判变化，真实 I/O 错误传播。相同区间去重失效，页内无关数据不参与比较。四项检查覆盖读取次数、跨页变化、缺页/短读/I/O 错误及重复契约，只编译未执行。Engine.Stop 新增串行闸，并发调用者均等待同一次完整线程/观察者/控制通道回收；停止探针并发调用两次 Stop。

本进程内的代码写保护已接线：发布/校验代码时按 backing 找出当前可写别名，暂时撤掉 native WRITE，保留原 guest 权限。信号侧使用稀疏原子位图，不锁、不分配、不等待；仅 SEGV_ACCERR、原指令确为 write、且命中 DBT 保护页时标记人工故障。冷路径暂停执行者、撤销全部别名/前驱、恢复原权限并从原 store PC 重试，不交给 sentry 作为真实故障。真实只读、对齐等错误仍正常上报。捕获后另一线程已撤保护或改变映射时也重试，以取得当前权限语义。

保护后的可写页暂留 dirty 状态，直到显式代码维护/映射同步再允许重新保护，避免重试 store 反复触发同一人工故障；脏页仍由源码快照和观察线程校验。mprotect 无法保护的页也保留在校验路径。信号位图有读者计数，清空叶后延迟回收，避免长期反复映射累积叶页。探针新增 guest store 改写已编译代码的可写别名，要求实际人工故障计数增长；随后改为真正只读，同一 store 必须得到真实 SIGSEGV 且人工计数不增长。编码经 NDK Clang 核对，宿主检查/APK 只编译，未执行。外进程写入、always-test 类严格处理和完整同步语义仍未完成，不能仅以本地保护宣布等价一致性。

dirty 或 mprotect 失败的源码现生成带必经 SourceCheck 边界的块。入口保存完整现场，在冷路径核对全部快照，只有块 ID 和缓存代数仍相同才一次性从已核对位置续入；更换或失效的块重新走入口。其自环不展开绕过入口，发布期直连不跳过目标的 SourceCheck。读写策略也纳入持久 key，格式升到 4；保护首次失败时尚未发布，重新选择对应策略发射物。新增链接/自环检查及实际校验计数，已编译未执行。内部已合并区域的回边、外部写入与严格同步仍须继续审计，不能把这个入口机制当成所有路径的完成证明。

冷保护范围转换新增零长度/溢出契约：零长度即使起点未对齐也不触及任何页；加法或向上取整溢出会拒绝范围，不饱和成另一片地址。保护、解除保护及 dirty 清理共用此转换，避免错误恢复一页写权限。宿主检查二进制和 APK 编译通过，未执行。

本轮还在独占读前缓存 B/TLS，换基址和只读 TLS 不再访问私有内存；Q 回退处理四对 CASP 临时占槽。常量传播只折叠可随逻辑 PC 重定位的内部 ADR/BR，绝对目标、W 截断、MOVK 改写及冲突合流不折叠，分析文件已纳入翻译器 hash。信号入口恢复宿主 x29，in_guest 标记覆盖整个架构恢复区间。差分矩阵最多 95 项；这些路径只编译，尚未执行。

最新源码、补丁和哈希快照为 progress-012。按页比较、本地写保护、dirty 块必经入口及冷页范围转换已实现并编译；继续审计合并区域回边、外进程/调试写入及同步语义，再继续动态/跨区独占、全 GPR/Q 压力、OCI 生命周期和完整统一验收。持续目标仍 active，原验收范围未缩减。

## 历史恢复

已逐段读取原会话的可读用户消息、助手回复及 10 月 1 日粘贴的完整 DBT 请求。会话摘要接口遗漏了若干历史轮次，因此另行读取了该会话的 7 份本地原始日志。

原件备份位于 `.tools/handoffs/01a0d6a4-history/raw/`，共 183,387,041 字节；`manifest.json` 记录每份文件的 SHA-256，7 份备份均已核对一致。另有完整的消息文本、工具记录和原始 DBT 请求。190 条 user 类型记录包含应用注入的环境及自动继续消息，不能全算成人工消息；可读助手回复为 714 条。压缩记录也已保存，不依赖解密内部内容来恢复工作。

接续前的索引、暂存和未暂存补丁、93 个变更源码文件、HEAD 及子模块状态已保存到该目录的 `worktree-before-continuation/`。主仓库仍在 `feature/supervisor-rework`，接续前 HEAD 为 `5c917401b3e5e49c5830de1073e203021e12f47b`。未重置、清理或改写原工作树。

## 当前有效目标

以 [a64shim v2 计划](a64shim-v2-dbt-plan.md)、当前 AGENTS.md 和用户后续授权为准：

1. 一次性完成纯 Rust DBT 替换 Gum、a64shim 分层重构及 core 的 systrap 环境复刻；同时完成必要的 Go、Kotlin、AIDL 和生成绑定接线。
2. guest 指令在 AMS 管理的 Worker Service 原生线程中执行。保留上游 guest task 与原生执行线程解绑调度、共享消息、队列和完整现场布局。
3. 每个 executor 独立预留 B+G 窗口；guest 和 sentry 始终使用逻辑 G，sentry 不持有 B。TPIDR_EL0 虚拟化，宿主硬件 TLS 不被改写。完整保留 GPR、SP、PC、PSTATE、FPSIMD、TLS 和故障语义。
4. 完整覆盖目标 CPU 实际暴露的 A64 指令。性能工作纳入本轮：优先内联与汇编边界、进程共享内存代码缓存、磁盘缓存、跨块钉住、常驻轮询锚、无 tag 跳转槽及可正确失效的链接。运行热路径不添加 guest 地址边界检查。
5. core/systrap 回到上游加最小宿主接缝。S1–S6 管进程出生、线程创建、存活、FD、禁进程池及死亡唤醒。原 S7 通知授权由上方最新撤回边界替代；一致性在执行端及树外宿主补齐。
6. Supervisor 是唯一产品 FGS；Kotlin 管 AMS、组件和 Binder 接线，Go 管内核、编排与状态，Rust 管 DBT 和执行端。Binder 传代理引用，不传 Go/Rust 堆指针。sentry 保持对子 executor/gofer 的实际重要绑定。
7. 实现完成前只编译。完成后统一执行单元、差分、Miri、4 KiB Android、信号共存、迁移、代码一致性、性能及 baseline 验证，最后检查 72 小时稳定性。

验收是至少 **229/255 且逐项零回退**。历史清单位于 `.tools/backups/a64shim-v2-20261001/baseline-manifest.json`：229 清单由历史记录重建，不能称为新 DBT 的运行结果。

不启动 x64；需要新的明确授权。不创建 worker 进程池或预加载进程，不修改参考仓库，不推送第三方分支。早期 seccomp/Gum 方案、224/255 门槛和当时的回 main 工作顺序已由本轮 DBT 请求替换，不能拿来覆盖当前主线。[isolated 专项计划](isolated-sandbox-plan.md)按其规定在主线完成及冻结成果之后实施。

## 原会话停止时的实际状态

- 新 isa/translate/arena/abi/runtime、共享缓存、汇编 syscall 现场交接、信号入口和队列已有实现；旧 worker 平行调度已删除，S1–S6 集中在 `stubhost_arm64.go`。
- S7 按 backing 身份关联可执行别名，执行端使用暂停租约；gVisor 通用接口独立本地提交为 `bd0d181b`。
- Kotlin 槽位归属、子 worker 重要绑定、按 sentry 身份划分的死亡回收和容量承诺已有调整。
- Gum 源码、构建件和 Git 对象库已保存到本地备份；产品构建不再依赖 Gum。
- 67 条编码经 Clang 编译核对，形成覆盖输入；有界独占控制流和借未使用 Q 寄存器的分配方案已有实现。
- 产品 APK 与新探针 APK 有编译通过记录。原生参照路径刚写入并编译，原会话最后检查的是管道读取与 S7 写入通知的调用链。
- **新 DBT 未运行执行测试、设备探针或 baseline，重构尚未完成。** 动态/跨区域独占控制流、极端寄存器压力、全 ISA 差分、缓存一致性与信号共存仍需完成实现和验收。

## 本会话已接续的修改

1. 发现新 `Memory::map` 在消费外部映射 FD 前校验参数并返回错误，重现了历史上已修过的有序通道错位问题。已改为先消费这份 FD，再校验并关闭失败请求持有的 FD；探针增加失败 mmap 后读取下一份正确文件的场景。
2. 发现 `MemoryManager` 的平台实际是 `Kernel` 包装对象。仅在底层 Systrap 实现可选 `MemoryWriteObserver` 不会被嵌入接口自动转发，S7 会被跳过。已增加 `Kernel.BeforeMemoryWrite` 通用转发和三项检查，arm64 检查二进制已编译；独立本地提交为 `f09dc629`，未运行检查或推送。
3. 窗口外静态跳转、窗口末尾的返回槽，以及持久发射物重定位到窗口边缘时，统一使用永久空入口槽进入取指派发。根/叶表增加相邻保护页；未对齐的冷路径查表不会向下取整后别名到合法入口。相关宿主检查二进制和 Android APK 均已编译。
4. 修复 DIT 的第 24 位与第 0 位混用：入口按寄存器布局恢复 DIT，两个保存路径先提取第 24 位再写入 PSTATE。新增入口恢复、guest 清位及 syscall 保存探针，NDK Clang 已核对编码。原生边界增加 CLREX，避免跨 guest 任务继承硬件独占预约。
5. 新差分矩阵比较完整 GPR/FPSIMD、NZCV/DIT、逻辑写回、信号/故障地址和两个 backing 页的写入。寻址/独占部分有 45 个场景；另有 39 条来自目标 HWCAP 的 Clang 编码核对输入，覆盖加密、半精度、dot product、复数和标志操作。设备缺少的 HWCAP 项会明确列出。原生参照允许受控的区域内分支，不执行 guest syscall、动态调用或宿主 TLS 操作。
6. 线程迁移探针用两个执行线程及三个上下文强制更换真实线程，并核对上游 last_thread_id 与全部现场。写入租约探针暂停真实纯指令循环，修改同一 backing 的两处 EXEC 别名，检查逻辑 PC 续跑及两个别名的失效；这些新增探针已编译，尚未执行。
7. 回收已解除或失败 mmap 留下的 Weak backing 身份项，避免索引及 Arc 控制块随历史文件累计；FD 顺序探针同步检查回收。探针生产者按并发上下文维护 awake 计数，并等待旧执行者归还 thread_id 后再复用现场。
8. 启动、Exec 和 gofer 回包的入向 FD 在错误路径关闭，Stage 使用的原始连接在其复制后关闭。Go 以 starting 状态阻止并发创建多个 gofer；Kotlin 将 sentry 的首次 attach 串行化。Android 检查二进制和联合构建通过，未执行检查。
9. 共享代码发布在刷 dc/ic/dsb 后、入口槽可见前同步执行核。新内核使用已注册的 private expedited sync-core membarrier；旧内核通过 SIGCHLD 请求/确认同步。登记、注销与信号确认在冷路径串行，handler 只写原子确认与中断位；完整原生入口有 ISB，块内热路径没有新增检查。两条路径均已写入探针，宿主检查和联合构建通过，未执行。
10. 核对 Android 8.0 和 9 的 ARM64 原始调用策略发现 membarrier 未被放行，因此 API 26–28 不执行能力查询，直接用信号同步。Android 10 的公共允许清单已有 membarrier，API 29 起才查询内核。设备 API 等级通过 NDK 的公开属性接口经 bindgen 获取，未手写外部声明；NDK device-api getter 在 API 29 前是 C inline，不能当作已有动态符号导入。策略及相关源码保存在本地历史目录，设备兼容性仍待最终验证。
11. 已接入生产 syscall 同上下文快续跑：汇编保存共享 payload 后保留原生入口帧，在宿主栈/TLS/x18/浮点环境上执行队列交接回调；发布 syscall 前释放执行读闸。只允许同 ContextID 的 x0 返回值变化，其他架构字段精确相等；重新取得执行闸后只取当前代已经缓存的 canonical 块。现场变化、不同任务、中断、冷块或停止均返回普通恢复路径。Rust C ABI 保留 guest x19–x28，调用回调前恢复宿主 x29 帧链；快路径恢复 caller-save、guest x29、SP、NZCV/DIT 和完整 FPSIMD。参考原型的 XOR 折叠、寄存器豁免及遗漏 FPSR/FPCR 的比较未移植。产品及探针均已编译，尚未执行。
12. syscall 探针新增：仅 x0 变化的实际快路径、抵消式 GPR/Q 修改及 FP/TLS/PSTATE 变化的慢路径、等待时改写已缓存下一块、重取读闸时共享中断、相同现场交给不同 ContextID。暂停租约结束前不允许 guest 入场，缓存改写后不能使用旧块。
13. 差分矩阵再增加两个条件分支通向不同 STXR 的路径、全 GPR 压力下初始 LDXR 故障及区域中途 LDR 故障。另有产品独占区内全 GPR 与虚拟 TLS 读写检查，核对所有 Q 原值保存；新增编码由 NDK Clang 核对，宿主检查二进制和 APK 已编译。当前矩阵最多 92 个场景，设备 HWCAP 缺项仍明确列出，不能把场景数量当成完整 ISA 证明。
14. Go/ART 共存探针支持 rust_only、go_before、go_after；后加载次序先装 Rust handler，再调用 Go 导出函数确认 runtime 初始化完成。DBT 前后检查真实 Go 空指针 SIGSEGV 恢复与 SIGUSR2 通知，执行中并发 Go GC 和 ART 的分配/异常/GC 活动。核对已安装 Go 的 sigfwdgo/arm64 sigtramp 源码，未盲目重装并包住后装 Go handler，以免形成转发循环。Go 空指针函数的 ARM64 编译产物已核对为实际向零地址存储；仍待设备执行。
15. sentry S7 编排检查以真实 memfd 身份覆盖两个执行地址空间、同文件多 EXEC 别名去重、逆序归还暂停 token、写入租约期间新映射串行及死亡回收；替换的仅是 Binder 对端。修正空区间仍调用 DataFD、违反接口前置条件的问题。Android arm64 检查二进制已编译；这不等于真正跨 Worker Service 集成已经验收。
16. 新增基准入口 a64bench dbt 与 JSONL 对账工具，覆盖计划中的九个计算/访存/分支维度，以及首次取用/热态的多入口吞吐。流式 RMW/SIMD 全量校验 backing，间接分支逐目标计数，callret 保留跨调用 NZCV 与 LR 检查。标准汇编器生成指令，arm64 musl ELF 已编译并留存反汇编；对账脚本只做语法编译。SP 形状及首轮磁盘命中边界单列，尚无新性能数字。
17. 核对流式核发现普通原地指针算术会撤掉地址钉并反复重建。翻译器增加 64 位同基址 ADD/SUB immediate 镜像，完整保留 imm12/sh/方向，辅助指令清 S 保留 guest NZCV；W 形仍撤钉。增加带移位的故障差分与 flags 检查。宿主检查二进制及联合 APK 编译通过。
18. 发现 Runtime.ExecStart 只 CreateProcess 而没有调用上游 StartProcess，新 exec task 不会运行；已接线并将创建、启动与关闭串行。Close 先 Kill，归还持有的暂停，WaitExited 并等待异步 I/O 停止，最后释放 Kernel/FD；并发 Close 等待同一次清理完成。关闭后的 Pause/Resume/Signal/Exec 及旧 ExecHandle.Signal 均在访问内核前拒绝。Stage 后 Start 失败清理当前 sentry，不再留在 created。产品与 Android 生命周期检查二进制已编译；纯指令 init 的真实 OCI Exec/Pause/Stop 集成仍待统一验收，a64bench 新增 spinidle 输入。
19. FD 接收在 recvmsg 被 EINTR 打断时重置消息输出字段并重试，防止未消费的 SCM_RIGHTS 排到下一份 mmap。新增独立空通道的真实 SIGCHLD 中断探针，要求观测到 EINTR 后仍取到原文件；未用模拟返回值。另有两上下文同时在真实零 syscall 循环持有执行闸时的停止检查，分别记录 stop_ns 和 interrupt_ns。产品及探针联合编译通过，尚未执行。

联合编译命令为 `./gradlew :app:assembleDebug :tests:dbt_fgs_probe:assembleDebug`。FD 顺序、跳转目标、差分矩阵、线程迁移、backing 回收、代码写入别名、HWCAP 输入、sentry 所有权及跨核代码发布各次编译日志在 `.tools/handoffs/01a0d6a4-history/check-*.log`；日志均已记录成功。sentry 检查只用 `go test -c`，Rust 检查只用 `cargo test --no-run`。没有安装 APK 或运行测试。

跨核发布依据：[Arm 多线程代码同步说明](https://community.arm.com/arm-community-blogs/b/architectures-and-processors-blog/posts/caches-self-modifying-code-working-with-threads)、[Linux membarrier ABI](https://android.googlesource.com/kernel/common/+/refs/tags/5.4-android12-8/include/uapi/linux/membarrier.h)。发布者自身的 ISB 不替代执行核同步；本实现不采用并发改写已发布分支的路线。

gVisor 两项通知補丁现已独立本地撤回，未推送；后续先补齐树外一致性，再继续 ISA/独占、跨 worker/sentry 写入及生命周期审计。全部实现完成后才开始统一执行验收。

当前继续优先项：动态/跨区域独占与全部 GPR/Q 同时压力的正确续接；真正跨 worker 与 sentry 写入的集成探针；完整死亡回收与 OCI 启动/Exec/Pause/Stop 集成；其后整体执行、差分、信号次序、完整性能、229 逐项零回退与 72 小时验收。有限区域超出分配形状时的缩块不能被当作所有独占语义已解决；不得用编译成功宣布运行或验收完成。

最新完整快照在 `.tools/handoffs/01a0d6a4-history/progress-012/`；撤回前完整 gVisor bundle 在 progress-006。旧历史与其他快照均保留，当前子模块 HEAD 为 fa4ef563，工作树干净。没有重置原改动或推送。

本轮新增编译记录：check-syscall-handoff.log、check-signal-load-order.log、check-exclusive-pressure-probes.log、check-exclusive-pressure-host.log、check-s7-coordinator.log、check-art-go-s7.log、check-pin-mirror-host.log、check-pin-mirror-android.log 和 check-dbt-performance-final.log。Go 检查编译成功时日志可为空，退出码及 ARM aarch64 ELF 身份另有保存。用户持续工作授权仍有效，任务尚未完成。

此后编译记录：check-runtime-shutdown-final.log、check-boot-lifecycle-closed-exec.log、check-sentry-lifecycle.log、check-fd-receive-interrupt.log、check-stop-running.log、check-host-frame-lifecycle-final.log 及 check-dbt-performance-lifecycle.log。boot 的旧 Android 检查有一个未使用 fmt 导入，已删除；最终检查二进制已编译成功。检查执行仍未开始。
