# a64shim v2 完整计划与实现审计（供 review）

2026-10-04 接续说明：用户已授权继续本完整计划，并将 isolated 纳入同轮；本文件全部正确性、性能、框架调研及验收要求保留。最新实现和分版本证据见 [接续记录](dbt-continuation.md)，原文与后续覆盖条款见 [需求对账](dbt-requirements.md)。isolated 基础接线局部通过不表示 A–G 完成。


日期：2026-10-02。用户 review 后已以“ok开始干”授权继续 A–G 的剩余工作；原实施边界不变。

本文件不扩大原始需求，不把助手后来添加的方案视为授权。依据是当前 AGENTS.md、用户确认的目标、原始 DBT 请求和 `a64shim-v2-dbt-plan.md`。原计划保留；这里说明当前真实实现、证据、欠账和后续工作顺序。

## 1. 当前结论

**纯 Rust DBT 和 AMS/systrap 接线已落地，并通过部分针对性执行检查；还没有完成重构验收，也没有证据证明产品性能达到原型地板或最理想状态。**

已吸收三个框架和 a64dbt 的部分机制，但“已研究”“代码里已实现”“在本架构下正确”“在产品上获得收益”是四种不同状态。目前主要证据在前两层和局部正确性；性能层已有小规模诊断，仍缺正式对账。尤其是 MAMBO 的 trace/TRIBI、原型后续的代码映射/大页方案、基址装载三件套和通用独占进展，都不能算完成。

此前新增的内核通知、代码写入协调和全进程环境配置偏离了需求，现已删除。gVisor 直接 reset 到 `83dac9df178d5c0a4f710d184fe064b0433cc3b5`；没有恢复它们的计划。

## 2. 不可改变的目标与边界

1. 用纯 Rust 自研 DBT 替换 Frida Gum，整体重构 a64shim；单 crate 分层，采用成熟 Rust 译码、编码、压缩和数据布局底座。
2. guest A64 指令在 AMS 管理的 Worker Service 原生线程执行。guest task 与执行线程解绑，任意线程可续跑任意 context；共享代码中没有线程或 context 特异地址。
3. sentry 尽量沿用原版 systrap。a64shim 复刻 stub 地址投影、syscall 服务、sysmsg 队列、自旋/睡眠、中断、现场交接和死亡语义，让 bug 能隔离在执行端。
4. core/systrap 只保留 S1–S6 的结构性接缝，集中在 `stubhost_arm64.go`。原版消息和寄存器布局、dispatcher、等待和调度语义不另造协议。
5. B+G 地址偏移对 guest 透明，GPR/SP/PC/LR/故障地址保持逻辑值；TPIDR 虚拟化，宿主 bionic TLS 不改；完整保留 FPSIMD、FPSR/FPCR、NZCV/DIT 等已暴露架构状态。
6. 能内联的执行机制内联，客体 syscall 全部交 sentry。保持多线程正确的 acquire/release、缓存发布和失效顺序，不用单线程放宽换成绩。
7. 不添加热访存边界检查。保护带用于正确的客体故障报告。
8. 不做进程池或预加载，fork/新地址空间创建真实新 executor；不做 x64，除非得到明确授权；不推送第三方分支。
9. `isa/translate` 禁止 unsafe；原生效果限制在既定叶模块。外部声明由 bindgen 生成，对象接口由 UniFFI/gomobile 生成；Binder 不传原生堆指针。
10. 组件选择仅在 Kotlin；Supervisor 是唯一产品 FGS；sentry 持有到子 worker 的实际重要绑定。
11. 先认真核对用户态实现。任何内核或 systrap 功能扩展，都必须先给出依据和方案并取得用户明确授权；“可选”“树外”或改名不改变此要求。
12. 使用新数据库直接初始化，不写旧库迁移代码、不导入旧数据库；保持原 xattr 行为。
13. 当前可做针对性探针与编译检查，不运行完整 baseline。最终仍要求 ≥229/255 且逐项零回退、完整性能和 72 小时稳定性验收。

## 3. 最终架构与 S1–S6 审计

| 层 | 最终职责 | 禁止转移过去的职责 |
|---|---|---|
| Kotlin/AMS | 创建、绑定和回收 Service；组件槽位、Binder 生命周期、FD 交付 | guest 执行、热 syscall、DBT 缓存失效协议 |
| Go Supervisor | 容器与 worker 台账、业务状态、恢复决策 | Android 槽位、原生地址与翻译器细节 |
| Go sentry/gVisor | 原版内核、MM/VFS、systrap 调度和 guest syscall | DBT backing 索引、写入租约、新的代码通知接口 |
| Rust a64shim | stub 环境复刻、原生线程、信号、边界、地址投影、代码缓存与失效 | 修改 sentry 协议来弥补执行端缺口 |
| Go gofer | LISAFS 与树外文件扩展 | DBT 执行或缓存管理 |

| 接缝 | 必要性及最终边界 | 当前状态与还需证明的内容 |
|---|---|---|
| S1 | 用 AMS/Binder attach 替代 ptrace 的进程引导；后续共享区映射仍走上游 | 已实现；新安装 OCI hello 通过。继续核对所有地址标签、投影和初始化失败回收 |
| S2 | 创建实际原生线程并返回 TID；上游完成栈/Msg/线程表初始化后开执行闸 | 已实现；诊断迁移/中断有证据。继续覆盖创建失败、共享栈回收和全部 kick/自旋状态 |
| S3 | 非父子进程使用死亡 FD HUP；不依赖 sentry waitid | 已实现；之前 executor 死亡探针通过。当前版本还需重新覆盖 sentry/gofer/Supervisor 死亡与认养 |
| S4 | 用 SCM_RIGHTS 复刻上游 CLONE_FILES 的 FD 可见性；常驻 memoryFile 一次交付 | 已实现；失败 mmap 顺序与 EINTR 接收探针通过。继续检查真实产品的所有 FD 所有权与并发请求 |
| S5 | 不进入上游进程池 | 已实现；之前 clone/wait4 记录不同 executor PID。需在最终版本重验冷启动/回收 |
| S6 | 原版 futex 等待在 executor 死亡时被唤醒并返回相同失败语义 | 已实现；继续验证每种在飞 syscall/queue 等待下死亡，不引入固定超时平行协议 |

归一化导入路径后，当前共享/arm64 实现差异仅在六个上游文件，其中 shared_context.go 和 sysmsg_thread_unsafe.go 等含导入排序差异，不能把文件数量直接当作接缝数量或验收结果。功能差异主要是宿主指针、S1/S2/S3/S5/S6 调用点与参数接入。`MapFile/Unmap` 的额外写入索引已删除，`unmap` 上游条件已恢复，投影处理放在 a64shim。

证据：[归一化补丁](/Users/luke/GolandProjects/rosetta/.tools/handoffs/01a0d6a4-history/coordinator-removal/systrap-normalized.patch)、[接缝实现](/Users/luke/GolandProjects/rosetta/core/pkg/sentry/platform/systrap/stubhost_arm64.go)。此补丁是审计材料，仍需最终逐项验证，不表示全部接缝已验收。

## 4. 当前进度和证据版本

### 4.1 实现状态

| 范围 | 已存在的代码 | 当前结论 |
|---|---|---|
| 分层与构建 | isa/translate/arena/abi/runtime，Gum 构建依赖移除，Rust/Go/Kotlin/AIDL 联合构建 | 已落地，最近联合编译成功；不是最终验收 |
| ISA/寻址 | 普通与 SIMD 访存、pair、结构访存、LSE/CASP、独占、PC 相对、SP、TLS、部分扩展 | 有实际差分；完整 ISA 四分类与全部寻址组合仍未证明 |
| 完整现场/信号 | 汇编边界、宿主 x18/x29/SP/FP 恢复、GPR/FPSIMD/TLS、DIT、故障回译 | 40 项宿主检查和局部设备证据；ART/Go 全次序须在最终版本统一重验 |
| syscall | SVC 直写原版共享现场；同 context、仅 x0 变化的快续跑 | 已实现并有设备路径计数；端到端时延未建立新基线 |
| 线程解绑 | 进程级共享代码、per-context 入口/返回提示、真实 TID | 强制跨线程迁移探针有证据；更长并发与死亡交错待补 |
| 内存缓存 | radix 原始指针槽、不可变发布、前驱撤销、读写执行闸、故障索引生命周期 | 已实现，局部单测/探针通过；长期治理与极端并发仍需验收 |
| 磁盘缓存 | 语义重定位、翻译器/配置/源码键、双摘要、LZ4、原子替换、格式 5 | 代码已存在；跨基址 roundtrip、加载/逐块校验成本和治理尚无完整产品证据 |
| SMC | 本地 writable alias 写保护、人工故障冷路径、精确 source_words、dirty SourceCheck、观察线程 | 有针对性证据；通用跨进程/调试/COW/不可保护 backing 语义仍未完备 |
| 独占进展 | 有界 CFG 融合、ADR/BR 常量分析、B/TLS 缓存、Q 暂存 | 当前模拟器案例通过；未知跨区、全部 GPR/Q 压力仍有辅助访存/缩块，敏感硬件进展未证明 |
| 产品生命周期 | typed attach、FD、Exec、Pause/Resume、Stop、重要绑定、数据库新 schema | 新装 OCI hello 当前通过；其余旧轮次不能自动覆盖撤回后的当前版本 |
| 性能 | 同 ELF 原生/guest 九个固定指令核、cold_blocks、四轮 JSONL、比较脚本 | 100000 次/64 块的 debug 产品诊断完成并通过全部校验；正式性能表仍待执行，无达到地板的结论 |
| 最终门槛 | baseline 清单和历史备份 | Miri 纯逻辑 33 项通过；arena 受保护页支持限制。无完整 baseline/72 小时成绩，不宣布完成 |

### 4.2 已执行结果的适用范围

- **当前源码**：联合构建成功；40 项 arm64 Apple 宿主 Rust 检查通过；撤掉协调接口后单轮 A/rust_only 设备探针通过，113 个差分案例，4 个 SM3/SM4 案例因 HWCAP 缺失跳过。另执行了动态/跨页独占、GPR/Q 压力和 25 个动态取指故障检查。设备是 API 36、arm64、4 KiB 模拟器，不是所有物理 CPU。
- **当前新安装产品**：卸载重装后确认 files/databases 尚不存在；空数据库启动 Supervisor、sentry/gofer/executor，专用 guest 输出 `DBT_LIFECYCLE_EXEC` 并退出 0；没有环境补丁、迁移代码和协调接口。
- **历史版本**：probe-002/007 的六轮信号次序及跨进程检查、probe-006 的 Exec/Pause/Resume/kill/delete/clone/死亡回收有原始证据，但包含后来删除的协调/环境配置。它们用于定位和回归设计，**不当作当前完整版本通过**。
- **229/255**：属于重构前历史清单，不是新 DBT 的实测结果。
- **新增实际证据（review 后）**：lifecycle-final 中 running/paused 各保持 35 秒不发送门铃，再杀掉 Supervisor，AMS 自行 sticky 重启并认养，原三个 worker PID 不变；恢复后控制和退出、四种进程死亡、clone/wait4 及 12 次 Exec 的 FD 稳定通过。Android 台账 11 项、FD/并发启动 5 项、关闭控制 1 项通过。Miri isa 4、translate 19、source 5、abi 5 项通过；arena 首个检查因 Miri 不支持 PROT_NONE/权限切换中止，不能算通过。
- **没有的证据**：完整 baseline、原生效果模块的完整 Miri、正式产品性能全表、真机完整覆盖、72 小时稳定性。不能用编译或少量探针代替这些。

证据目录：[当前快照](/Users/luke/GolandProjects/rosetta/.tools/handoffs/01a0d6a4-history/progress-016/snapshot-info.json)、[撤回后的执行结果](/Users/luke/GolandProjects/rosetta/.tools/handoffs/01a0d6a4-history/coordinator-removal/probe/results.json)、[宿主检查](/Users/luke/GolandProjects/rosetta/.tools/handoffs/01a0d6a4-history/host-after-coordinator-removal.log)、[新安装结果](/Users/luke/GolandProjects/rosetta/.tools/handoffs/01a0d6a4-history/fresh-install/result.json)。

## 5. 三个框架与 a64dbt：到底吸收了什么

### 5.1 已核对的只读来源

| 仓库 | 本地源码与 revision | 说明 |
|---|---|---|
| Frida Gum | `/Users/luke/GolandProjects/a64dbt/study/frida-gum`，`81f17539a2f326d64a45b89e155b94aa2a12e2d0` | 包含 rosetta 的历史本地补丁，不能称为全部上游原版 |
| box64 | `/Users/luke/GolandProjects/a64dbt/study/box64`，`2a0623116931c391819277f462dfb5b47a18fcb9` | 阅读代码缓存/SMC/重定位机制，不构建或运行 x64 |
| MAMBO | `/Users/luke/GolandProjects/a64dbt/study/mambo`，`dcdf19a751092c18cccc1e31fea684dfc599c8b8` | A64 scanner/dispatcher、cache/trace、线程数据结构已按源码核对 |
| a64dbt | `/Users/luke/GolandProjects/a64dbt`，main `cc87f0defd40860a1d81a230a7001cdebd65194b` | 当前有用户未提交改动；只读。不能把 HEAD 哈希当作这些改动的版本 |
| 原型分支 | gaddendum `bf9c536cde1efc67ebead35c1952ee1c36aa75ed`；gsafepoint `3c56dafca5b109eac85acb8914601dbb5b4a9873` | 地板数据与具体机制必须对应分支、配置和设备 |

历史 box64 调研报告确有传输截断，不能据它声称“全部吸收”。本次重新直接核对了 `custommem.c`、`dynablock.c`、`dynacache_reloc.c` 和缓存头/装载流程；仍不是整个框架的穷尽审计。

### 5.2 机制到实现的对照

| 来源/优点 | 原始证据 | rosetta 当前吸收程度 | 还缺什么 |
|---|---|---|---|
| box64：以稳定跳转槽管理块，失效后重新派发 | `dynablock.c:86/233/290`，`custommem.c` jump table 操作 | 已有原始指针 radix 槽、不可变块、前驱撤销；是适配后的实现 | 长期碎片/回收、发布/失效/执行交错、实际查表成本 |
| box64：写保护、dirty/hotpage/NEVERCLEAN 管理 | `custommem.c:2315/2338/2379`，`dynablock.c:490/520` | 写保护和人工故障冷路径已做；dirty 必经校验已做 | hotpage 衰减、mixed code/data、NEVERCLEAN 的完整策略尚未做，不能把当前 dirty 机制称为完整 box64 SMC |
| box64：磁盘版本/配置/源码、完整性与 reloc | `dynacache_reloc.c:20`，`tools/dynacache.c:100/681/736` | 语义重定位、PIC、双摘要、压缩和治理框架已做 | roundtrip、fork 冷/热收益、布局与写放大实测 |
| box64：多 pass 尺寸/状态纪律 | `dynarec_native_pass.c` | 没有完整照搬；当前是纯函数发射加元数据验证 | 发射尺寸/未决字面量/寄存器计划一致性与更系统的数据流检查 |
| Gum：完整边界、异常现场、缓冲区续链 | `gumstalker-arm64.c:47/2981/4053`，arm64 glue.S | 汇编边界和逐指令 fault recipe 已做，区域结束重新派发 | 任意容量边界、部分写回/信号落点、全部 continuation 语义的系统证明 |
| Gum：独占链标记、传播与重编译 | `gumstalker-arm64.c:5480`，深度上限 8 | 有界区域融合与静态 ADR/BR 分析已做 | 没有完整通用链上传播/重编译机制；不能宣称复杂独占已解决 |
| Gum：IC/返回门、冷路径与热路径分离 | `pending_return_location`、inline cache/backpatch 代码 | 四路目标提示、稳定返回槽、内联出口已做 | 高多态、深度调用、画像、热布局和真实负载收益 |
| MAMBO：近分支缓存域与直链 | `dbm.h:51`，dispatcher_aarch64.c:67 | 16 MiB 域和发布期直连已做；未照搬发布后回填 | 跨域失败比例、代码布局/取指成本，当前 16 MiB 仅限单段，不能保证所有块同域 |
| MAMBO：按目标查表降低多态 miss | `scanner_a64.c:435` | 四路按目标提示加 radix 回退；不是 MAMBO 的全局内联哈希原样移植 | ≥8/16 目标站点、目标分布画像，比较更合适的内联布局 |
| MAMBO：trace、IBI/TRIBI 与热布局 | `traces.c`、VEE 2020 论文 | **未实现** | 真实画像与消融后裁决；不能因微核快就直接否决，也不能凭论文直接移植 |
| MAMBO：TPIDR 槽虚拟化、ADR/LDR-lit 重写 | A64 scanner | 已有同构机制 | 对全部系统寄存器/字面量宽度/跨页边界统一验收 |
| a64dbt：地址吸收、镜像写回、SP、self-loop×2 | gabsorb/gflow/gaddendum 代码与 notes | 大部分基础机制已做；SP 使用硬件 B+G 路径，与原型 x15 钉方式不同 | 原型“窗口池 + ADRP 数据页”三件套没有完整对齐；每种形状逐字节与性能核对 |
| a64dbt：Tpidr/轮询锚、共享竞技场和迁移 | gsafepoint、migration/exec | 常驻 TLB 锚和共享块、全现场迁移已做 | 单元迁移数值不可代替 systrap 调度/中断承诺；须审计每个重新入场路径 |
| a64dbt：单映射翻转/大页方案 | DESIGN §4.1、ADR-011 | **当前未充分吸收**：产品仍双映射优先、失败才单映射，未见 MADV_HUGEPAGE 路径 | 按本架构验证并发发布、页冻结、取指同步及 THP；测量后决定，不直接套原型单执行者结论 |

对应实现：[块翻译](/Users/luke/GolandProjects/rosetta/a64shim/src/translate/block.rs)、[缓存生命周期](/Users/luke/GolandProjects/rosetta/a64shim/src/arena/lifecycle.rs)、[代码映射](/Users/luke/GolandProjects/rosetta/a64shim/src/arena/mem.rs)、[磁盘缓存](/Users/luke/GolandProjects/rosetta/a64shim/src/arena/cache.rs)、[执行边界](/Users/luke/GolandProjects/rosetta/a64shim/src/runtime/asm.rs)、[信号回译](/Users/luke/GolandProjects/rosetta/a64shim/src/runtime/signal.rs)。

### 5.3 不能直接搬的部分

- Gum/MAMBO 的每线程缓存与本项目 N:M 解绑调度冲突；需要进程级共享代码和 per-context 提示。
- 发布后回填、trap 解链、全线程缓存 flush 不能越过当前不可变发布与执行闸的正确性协议。
- 原型 SMC 中明确存在单执行者探针假设及处理器内锁/失效调用；生产信号处理器不能照搬。
- 原型 XOR 归约不能用作完整现场相等证明；生产目前采用逐字段比较。
- Box64 的 guest ISA/寄存器和单客体假设不同，复用机制需要重新核对 B+G、FPSIMD 和共享块语义。
- MAMBO 论文性能不等于本项目性能。VEE 2020 作者资料报告 SPEC CPU2006 几何平均开销约 7–11%，PARSEC 多线程约 6–8%，包含 trace/IBI 优化；其硬件和执行模型不含我们的 B+G 与 sentry 往返。不能把“近原生”当作本 DBT 已获保证。[作者/大学资料](https://research.manchester.ac.uk/en/publications/optimising-dynamic-binary-modification-across-64-bit-arm-microarc/)

## 6. review 后的完整工作顺序

以下是一次整体重构的工作顺序，不是缩小交付范围，也不要求用户每一步重新确认。只有新增内核/systrap 功能或其他计划级偏差需要事先明确授权。

### A. 完成原版环境复刻与接缝闭合

- 对当前六个差异文件逐个把功能差异映射到 S1–S6；排除额外等待、调度、寄存器、写入协调分支。
- 核对上游 stub C 的 get_context/switch_context/sighandler 每个字段、原子次序、ThreadID/TID、fpstate_changed、SentryFastPath 和所有 wake token。
- 验证正常/失败 mmap 的 FD 次序、并发创建 sysmsg 线程、queue 饥饿与已有上游抢占；失败返回值对齐原版。
- 在最终无协调/无环境/无迁移版本重跑真实 OCI Exec/Pause/Resume/Stop、clone/wait4、各进程死亡、Supervisor 认养、FD 回收。

产物：S1–S6 差异清单与原始设备证据。完成依据：所有与平台适配有关的异常均能定位到接缝或 a64shim，不引入 sentry 的新调度/缓存协议。

### B. 完整正确性与独占分配

- 固定 HWCAP 契约，系统化生成四分类/寻址/扩展矩阵，独立核对已知 yaxpeax 缺口，不以“decode 成功”代表正确分类。
- 覆盖写回中止、pair 部分效果、跨页/未对齐、ZR/SP、SIMD 组跨 q31、LSE/CASP、系统寄存器、逻辑控制流与动态取指故障。
- 为未知跨区独占和同时 GPR/Q 压力建立真实执行路径；替换当前仅靠缩块的未完成处理。检查辅助访存是否造成系统性 STXR 失败；不使用漏掉 ABA 的 CAS 替代语义来宣布正确。
- 提供信号任意落点、thread/context 切换、宿主 x18/x29/FP 环境与 guest 完整现场的对称证明。
- 对纯 isa/translate 和可隔离逻辑运行 Miri、性质检查/编码 oracle。物理敏感 CPU 的缺失必须明确记录。

产物：覆盖矩阵、错误样本、故障/现场/独占证据；完成依据：范围逐项可核对，不能用 113 个案例充当完整 ISA。

### C. 用户态缓存一致性及生命周期

- 按执行端 backing/映射别名处理本地写保护、真实权限、COW、remap 和源码范围；源代码变化撤销全部不可变直连前驱。
- 完善不可保护页、混合 code/data、dirty/hotpage 与严格校验策略；任何入口、内部回边、直接链接都必须遵守所选策略。
- 覆盖真正跨 worker、guest 合法 IC/同步序列、任务停止后的调试写入和并发发布。发现问题仍先在执行端定位，不加内核/Go/Binder 协调。
- 核对代码/故障元数据/位图/线程注册的静止期回收，控制竞技场与无效块长期占用。
- 精确比较源码的当前 1ms 全缓存扫描作为已知成本问题；建立扫描字节、CPU、锁等待指标，再用执行端页级去重、校验调度或必要的重新翻译减少成本。不能仅关闭观察来获得性能成绩。

产物：缓存状态机、并发/别名/SMC/死亡回收证据和成本指标。完成依据：正确性策略覆盖实际入口路径，无外部新通知要求。

### D. 把既有原型优化逐项对齐并测量

- 对照 gaddendum/gsafepoint：区域窗口基址池、引擎数据页寻址、SP/寄存器偏移/pair 吸收、镜像写回、跨块 pin/轮询锚/原始槽。
- 对照 Gum/MAMBO：直连与落地入口、分支布局、callret、IC 多态行为、冷路径分离。保留必要轮询和完整现场，量化每项代价。
- 审计实际代码 arena 双映射优先的取指、TLB、页大小和内存占用；验证单映射页冻结/发布、THP 等用户态方案。没有并发/缓存同步证明不采用。
- 建立 decode/emit/reloc/缓存维护/发布/查找/失效的冷路径分项；先验证可合并的缓存维护范围，再评估批量发布，不牺牲跨核同步。
- 每项同轮 A/B 与消融，报告无收益或退步项；原型数字只作为候选目标和原因线索。

产物：发射形状对照、优化开关/差分、native/DBT 时延表、代码尺寸、缓存和内存成本。

### E. 真实负载裁决 trace/画像/分层

- 在 musl 静态程序、实际 ELF 动态程序及典型计算/访存/分支/调用负载获取块/边频率、IC 目标分布、直接链命中、dispatcher 比例、源码校验成本。
- 对 MAMBO 的 trace 布局、IBI/TRIBI 建最小正确候选，检查 N:M 迁移与不可变入边失效；只在本架构的正收益证据成立时合入。
- 评估低成本冷翻译与热区域优化的分层方案。首先证明重译/替换、故障元数据和运行中失效正确；禁止无数据立项或凭微核直接否决。
- 常量传播、死寄存器区减少 spill、≥8/16 目标间接站点、深调用返回预测都按真实热点裁决。

产物：取舍清单与明确测量结论。完成依据：每个剩余性能差距能定位到具体机制与不可避免的架构代价，不能笼统写“已到地板”。

### F. 磁盘缓存与 fork/首启闭合

- roundtrip、不同 B、相同代码不同逻辑 PC、无效/损坏/旧版本缓存、重定位类型、首次源码校验、源变化后所有入口失效。
- 分别测空持久缓存的首次翻译、磁盘加载、进程内热命中，不把第一轮命中磁盘缓存称为冷编译。
- 核对批量写、压缩、fsync/rename、预算/淘汰、长期碎片；fork 新 executor 不继承原生指针，借助持久 PIC 数据。
- 区分 AMS 出生、Binder/FD/共享区、首个块翻译、syscall 和 scheduler 成本；不引入进程预加载。

### G. 最终整体验收

- 全仓 arm64 构建、完整差分/信号/迁移/SMC/死亡测试和 Miri。
- 本节性能全表与系统级指标，报告未达成项的具体原因。
- 实现完成并按用户允许的执行范围进入最终验收时，完整 baseline ≥229/255，重构前逐项通过集合不得回退；当前 review 阶段不运行完整 baseline。
- 72 小时持续工作负载，包含真实调度、映射、写入、退出、fork/Exec 和进程恢复；诊断 APK 一次性通过不计作长稳。
- 新接口/接缝、分支或与既定约束的方向级偏差必须先取得用户明确允许。isolated 专项在主线完成并冻结后另按既有计划实施。

## 7. 性能验收口径与目标

所有比值为 DBT 时间 / 同设备 native 时间。微核与真实程序分开，冷与热分开，翻译器成本与 sentry/AMS 成本分开。APK 构建类型、Rust 优化级、ELF/源码 hash、设备 CPU/页大小、参数、缓存状态和温度/频率状态均保存。

原计划中某些原型核名/口径有重复：callret 的 2.37x/≤2.4x 行与 1.67x 行不能混用；当前独立 SP 核也不等于历史 sp_dense。先冻结同一指令形状再判断门槛，保留原计划更严格目标，不挑较宽阈值报通过。

| 类别 | 原计划目标或参照 | 本工程当前实测 | 必须补齐 |
|---|---|---|---|
| cpu_int | ≤1.05x | 未建立 | 原型同形状、正常轮询、当前共享执行模型 |
| rmw_run / rmw_adds | 1.10x / 1.09x 参照 | 未建立 | 保钉/镜像/轮询/展开消融与正确性 |
| rmw_regoffset / simd_regoffset | 1.70x / 1.43x 参照 | 未建立 | 指令形状/足迹/迭代数同口径 |
| sp_dense | 1.13x 参照 | 未建立 | 当前硬件 SP 路径与原型形状分别对账 |
| ibranch mono/poly4 | ≤2.4x | 未建立 | 再增加 ≥8/16 目标的多态站点 |
| callret | 1.67x 参照，并厘清旧表的另一口径 | 未建立 | 嵌套/递归/返回槽/宿主预测器拆解 |
| syscall | 历史约 206µs，仅旧口径 | 未建立 | asm、queue/futex、sentry、fastpath 分项 |
| fork/Exec | AMS 出生主导，不和纯 native clone 比值混作翻译税 | 未建立 | 新 executor、地址空间、磁盘缓存状态各阶段 |
| 冷翻译/磁盘加载 | 建新基准 | 未建立 | 指令/秒、ns/块、发射尺寸、维护/发布占比 |

基准工具：[固定指令核](/Users/luke/GolandProjects/rosetta/tests/bench/a64bench/src/dbt_kernels.rs)、[对账脚本](/Users/luke/GolandProjects/rosetta/tests/bench/a64bench/compare_dbt.py)。同一个 ELF 运行四轮，第一轮单列、后三轮取中位数；逐核校验值/完整 backing 必须一致。实际 SIMD、SP、原子、错误现场和 IPC 行为还需对应功能门槛，性能绿不能抵消正确性失败。

首个诊断在 emulator-5562/API36/4KiB 执行，ELF 为优化的 musl release，产品 Rust 为 dev 未优化；100000 次、64 入口、四轮校验全部相同。热态倍数依次为 cpu_int 1.009、rmw_run 1.277、rmw_adds 1.391、rmw_regoffset 1.236、simd_regoffset 1.015、独立 sp_dense 1.557、ibranch_mono 4.584、poly4 1.961、callret 1.288。小样本和不同 SP 形状不作为上表达标依据。64 入口的单次热轮太短且波动明显，另用 dbt-cold 将热轮延长到每轮 64000 次，测到约 156–182 ns/调用；继续定位，不用原始极大比值代替机制分析。原始 ELF、JSONL、hash、构建记录和比较在 perf-probe-001。

Rust 增加运行时边界的 lookup/dispatch/source check 次数、源码扫描页数及 disk/translate/publish/scan 累计耗时；生成码与共享 ABI 不变。这些时间含锁等待、跨核同步及 I/O，并可能跨线程重叠，不直接当 CPU 时间占比。诊断 APK 113 个差分案例通过；产品正常回收可能由 AMS 终结，统计也保存在冷 unmap 边界。debug/release JNI 与 UniFFI 生成目录按实际 CMake 类型隔离，release 性能对账继续推进。

“最理想状态”的可核对定义是：关键表项达到已确认目标，真实热点的剩余税均有命名和实测依据，必要的中断/地址偏移/共享调度/IPC 代价明确；没有未评估的明显优化被隐藏在“已经借鉴”一句话后面。当前尚未达到这个状态。

后续实际进展：dirty 集合为空时免去别名查找，保留全部源码比较。同 ELF、三组交替 release 诊断的热调用中位数 39.92→30.76 ns/次，扫描累计时间/页 30138→25986 ns；样本有明显波动，不是正式达标成绩。优化后的六轮信号/跨进程探针通过。

guest ISB 已结束当前翻译块，复用 Rust SourceCheck 校验后继和前驱后，从下一条逻辑 PC 重新进入；不改 Go/内核/systrap、Binder 或共享协议。关闭周期观察的探针中，guest 发布 entered 后才允许写入者改码再发布 ready；NOP 对照保持旧值，ISB 得到新值并保持完整现场。本地和跨 AMS 进程均通过，六种信号/进程组合每轮 113 差分及附加检查、真实 OCI hello/clone、宿主 41 项和新增 Miri 检查通过，记录在 instruction-sync。[Arm 跨线程同步说明](https://developer.arm.com/community/arm-community-blogs/b/architectures-and-processors-blog/posts/caches-self-modifying-code-working-with-threads)

独占审计按架构条件区分：B2.9.5 的进展保证排除了配对之间的 ISB、额外显式访存、间接/带链接分支等。对合规 guest 序列，翻译器新增的辅助访存仍必须解决；不能借排除条件删去需求或换用 CAS。[Arm D20397 勘误，页 96–97](https://documentation-service.arm.com/static/644c18cbaa78c007af74fa2c?token=)

## 8. 风险、取舍和 review 关注点

1. 最大正确性欠账是通用独占进展与用户态缓存一致性的完整覆盖。必须先解决，不借内核扩展绕过。
2. 最大已见性能缺口是未测量的源码扫描/严格校验成本、竞技场映射策略、间接跳转/调用成本、未完整对齐的原型寻址优化。
3. MAMBO trace/TRIBI 值得实测评估，但不能直接套 per-thread/回填/flush 假设；它是后续候选，不是已经交付的优点。
4. 当前数百次小探针与六轮历史结果不等于 229 项回归或长期稳定。已经发现并撤回的错误方向必须保留记录，旧成绩不覆盖新版本。
5. 无可靠百分比进度。当前可描述为“主要模块和基本链路已落地，局部执行验证通过，正确性闭合和性能收尾仍有实质工作”。
6. 本次 review 不要求接受新的内核接口、环境兼容、旧库迁移或进程模型改变。只有用户 review 后决定继续，才推进上述剩余实现。
