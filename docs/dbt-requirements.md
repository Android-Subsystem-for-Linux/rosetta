# DBT 与 isolated 原始需求对账

2026-10-04 接续 `01a0fab1-370a-7011-9716-01f5717c48f4`。本表用于防止跨会话缩减需求；实现状态不是授权。原始全文与历次用户消息保存在 `.tools/handoffs/01a0d6a4-history/continued-20261004/`，包含原件路径、行号、时间及 SHA-256。原始请求还在 `dbt-original-request.txt`，不改写其历史文字。

依据：[原 DBT 计划](a64shim-v2-dbt-plan.md)、[完整 review](a64shim-v2-review-plan.md)、[isolated 方案](isolated-sandbox-plan.md)、AGENTS.md，以及用户后续明确决定。后续决定仅覆盖冲突条款；不取消其他原始要求。发现方向级偏差先给出具体依据和方案并取得授权。

| 原始要求 | 最终完成依据 | 当前未闭合部分 |
|---|---|---|
| 纯 Rust DBT 替换 Gum，单 crate、类型化和分层，成熟库作为底座 | 全仓构建、无产品 Gum 依赖、生成绑定和模块边界核对 | 整体实现和最终构建仍须完成 |
| isa/translate 禁 unsafe，原生效果集中在指定叶模块 | 静态核对与可运行 safe 模块的 Miri | 已有 Miri 结果不覆盖后续修改或不支持的 arena 检查 |
| TPIDR 虚拟化，宿主 TLS 不变 | 完整现场、读写、迁移及信号差分 | 最终版本全矩阵 |
| B+G 对 guest 透明；SP、PC、LR、故障地址保持逻辑值 | 全寻址和故障现场差分 | 完整 ISA、部分效果和复杂控制流 |
| syscall 交 sentry；完整状态和同 context 快续跑 | 原版消息布局、完整 GPR/Q/标志/TLS 对账 | 最终 isolated 产品路径 |
| 信号及 ART/Go 共存、宿主 x18/x29/浮点环境 | 三种安装次序、任意落点、真实中断和故障 | 最终版本与真实设备覆盖 |
| 内联优先，不用 callout 代替热路径 | 发射形状和实际成本 | 原型寻址、arena、分支和调用优化 |
| guest task 与原生线程解绑调度 | 多 context、多线程迁移，无换线程重译 | 最终 isolated 迁移与死亡测试 |
| 尽量沿用上游 systrap，执行端复刻 stub | S1–S6 逐文件差异；队列、dispatcher、线程登记、真实 TID、死亡语义 | isolated 的已授权宿主 tgkill/优先级接线 |
| 不扩展内核、MM 通知或 systrap 写入协调 | gVisor 保持 `83dac9df`；无协调接口和替代协议 | 缓存一致性继续由执行端解决 |
| 进程共享内存缓存、PIC 磁盘缓存、正确失效 | 重定位、不同 B、源码校验、别名/COW/前驱撤销、回收和 roundtrip | 生产外部写入/调试同步、治理、isolated FD 缓存 |
| 跨块钉存活、常驻轮询锚、原始无 tag 槽 | 发射与协议核对，并发失效与性能消融 | 不能仅凭基础机制存在判定全部完成 |
| 完整目标 CPU 指令与正确独占语义 | HWCAP 契约、编码 oracle、差分、合规独占序列进展 | 稀疏/反向/动态独占及全 GPR/Q 压力；敏感硬件 |
| 学习 box64、Frida Gum、MAMBO 与 a64dbt，独立核对 | 源码/revision/机制映射、实际热点与取舍证据 | trace/IBI/TRIBI、布局/映射/寻址等候选仍须评估 |
| 正确性不降、性能逼近本架构地板 | 同形状 native/DBT 全表、系统级 syscall/fork/冷翻译与归因 | 小探针成绩不等于性能达标 |
| 不加 guest 运行时边界检查 | 发射核对；保留正确性保护带 | 可信 IPC/FD 输入校验按已批准 isolated 方案保留 |
| Supervisor 唯一产品 FGS、槽位只在 Kotlin、sentry 重要绑定子进程 | AMS/Manifest、恢复/死亡/回收实测 | System/Sandbox 分组及真实 isolated 生命周期 |
| isolated 也一起完成后再跑 baseline | System 128/Sandbox 512、驱动 UID/PID 登记、独立 P2P tgkill、两方法 FD 缓存、权限与恢复 | 产品基础接线和真实 isolated 生命周期已局部通过；完整权限、缓存治理、未响应停止及 API 26 仍未完成 |
| 无进程池/预加载，不做 x64，不动只读参考，不推送第三方分支 | 源码、产物及 Git 状态核对 | 全程约束 |
| baseline ≥229/255，重构前通过项逐项零回退 | 冻结清单、完整运行结果与逐项差分 | baseline-008 已重新执行全部 255 项：231 PASS/24 历史 FAIL，历史 229、baseline-001/007 三组对照均零回退；26 项原回退全部通过。两并发、600 秒、无过滤、不复用子集结果；APK、源码及全部输入再次核对。baseline 门槛已通过，四并发性能记录及其他原始验收项仍保留 |
| 72 小时持续负载零 tombstone、无资源泄漏 | 最终持续工作负载原始证据 | 未完成；一次性探针不能替代 |

后续明确覆盖：2026-10-02 已允许针对性探针，完整 baseline 留到整体完成；不写旧数据库迁移，卸载重装从空库开始；唯一 FGS 是 Supervisor，覆盖旧交接中的“双 FGS”；isolated 已纳入同轮，覆盖旧“主线结束后另做”；单类实现逻辑放类内，不拆仅服务该类的文件或非工具顶层函数。

2026-10-04 用户最新要求“继续干，干到跑 baseline 为止”，本轮据此进入完整 baseline 验证阶段。该运行不取消表内尚未闭合的原始要求，不以局部修复、启动测试或较旧产物的通过记录替代最终验收；当前冻结版本、原始日志和逐项对照见 `baseline-001-20261004`，状态见 [接续记录](dbt-continuation.md)。

接续顺序仍包含全部正确性、缓存、性能、fork/首启及最终验收。当前先接 isolated 产品通信和身份，不据此删除或推迟到范围外的 DBT 欠账。
