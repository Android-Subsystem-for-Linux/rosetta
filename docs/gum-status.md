# Gum 专项当前结论

2026-09-27，4 KiB 页 Android ARM64 模拟器。**地址偏移、公开入口与零 syscall 停稳均有正面探针；原版 Gum 的 q16–q18 保存缺口已由固定 fork 的单独补丁修复，并通过双 FGS 目标探针。** 这仍不是完整产品后端或 baseline 验收。Gum 改动在 `codex/frida-feasibility-20260927` 工作树；原 `main` 的 systrap 改动和 `codex/systrap-backup-20260927` 未改写。

## 已经在设备上证实

| 问题 | 结果与范围 |
| --- | --- |
| 各 worker 的独立地址窗口 | 两个 `isForeground=true` 的 Service PID，各预留 256 GiB 空 memfd 底板，基址分别约 64 GiB、80 GiB。同一约 2 GiB 逻辑页可各自映射到 `Bᵢ＋G` 并原子恢复底板。 |
| 指令级偏移 | 在两个异基址 Service PID 执行同一低逻辑地址代码。Transformer 内联处理了本探针中的普通读写、逻辑 SP 的读写和预索引栈存储、`LDXR/STXR`、PC 相对取址及间接跳转。检查了逻辑寄存器、内存结果与逻辑 PC；无逐次访存 callout。**这是指定指令序列，不是完整 A64 覆盖。** |
| 栈边界 | 硬件 SP 仍指向原生安全栈；guest 逻辑 SP 在已映射页起点时，Gum 辅助代码不先踩 guest 保护页。guest 自身的预索引存储触发预期故障，故障地址可回译；修正为访存成功后才提交逻辑 SP。两个含 ART＋Go 的 FGS 均输出 `GUARD_PASS`。 |
| 稳定完整入口 | 使用公开 `gum_stalker_follow_me` 从受跟踪的入口块进入，Transformer 在目标块入口恢复 x0–x30、NZCV、FPSIMD、FPCR/FPSR；不直接跳入 Gum 内部缓存体。相同原生线程的缓存续跑及切到第二组 task 现场通过；两个含 ART＋Go 的 FGS 均输出 `PUBLIC_ENTRY_PASS`。逻辑 SP 作为独立 task 状态保存。 |
| guest TPIDR | 探针将 guest `MSR TPIDR_EL0` 改写为 bionic TLS 中的虚拟值写入，将 `MRS TPIDR_EL0` 改写为虚拟值读取。两个含 ART＋Go 的 FGS 中，guest 读回正确，硬件 TPIDR 保持宿主值。 |
| 零 syscall 中断 | 定向信号处理器只通过裸 `gettid` 查预登记原子线程槽并置标记；缓存块内联安全点在正常上下文接管现场。两个 guest 线程共用进程级 Stalker 的探针连续 11 次通过；两个含 ART＋Go 的 FGS 也通过。所测投递到安全点约 0.1–1.5 ms。**当时仅核对 q0/q31；扩展到全部向量寄存器后，原版分支路径失败，见下文。** |
| 缺页与代码失效 | 空 memfd 的首次代码取指、数据读取分别触发真实故障；公开 GumExceptor 探针映射后从原指令续跑。两个含 ART＋Go 的异基址 FGS 均输出 `FAULT_PASS`。另在安全点停稳后改写 JIT 源码，控制线程调用公开 `invalidate_for_thread`，两 FGS 续跑均看到新指令。 |
| 向量现场补丁 | fork 从 17.17.0 节点仅增加 Gum 最小序言/尾声对 q8–q31 的保存恢复。无地址改写的最小反例由失败变为通过；两个含 ART＋Go 的 FGS 完整 32 个 Q 检查均通过。用 fork 构建出的 APK 再次通过双 FGS 的入口、栈边界、故障、JIT 与地址偏移回归。详见[修复证据](gum-fpsimd-review.md)。 |
| 公开入口与共享队列 | 双 FGS 的普通原生调用入口及其低地址偏移组合通过。正式 Rust worker 已改为普通调用与目标块全现场前缀；原版 systrap 队列探针通过同上下文 syscall 直返、跨 task 及回到缓存目标块，含 `SCM_RIGHTS` FD 模式。产品不再读取 Gum 私有缓存体地址。 |
| worker 自有地址窗口 | Rust 不再固定占用宿主的 guest 地址；每个执行进程独立选择 `Bᵢ`，Go 只读取 `0..L` 的逻辑容量。`mmap/mprotect/munmap` 的共享页执行端按 `Bᵢ＋G` 操作并恢复空 memfd 底板。三次独立原生进程得到不同基址；两个含 ART＋Go 的 FGS 进程在产品预留模式下均得到 256 GiB 并通过低逻辑页映射。完整 Transformer 指令覆盖尚未完成。 |
| 容量协商与取消 | sentry 先经 Kratos 会合取得首个 executor 的实际逻辑容量，随后才交付共享页；新 executor 容量不足时拒绝加入。未认领的 worker 可通过控制 RPC 取消并结束等待。Android arm64 设备上的 Go 控制面测试已通过。 |

诊断 APK 位于 `tests/gum_fgs_probe`，其 Go `c-shared` 库只用于让 Go 运行时与 ART、Gum 同进程共处；正式构建目标仍是单 `libgojni`。测试服务在输出结果后主动结束进程，故其生命周期不是产品验收。

## 已测的热路径代价

- 500 万轮读改写循环：同一模拟器上，Gum 原样跟踪约 9–12 ms；每次访存独立计算偏移约 28–34 ms；同块相邻读写共用一次地址计算约 19–20 ms。ART＋Go FGS 中分别观察到约 12、33、19 ms。它表明偏移改写有明显成本，且块内优化有效。
- 500 万轮单指令自环：Gum 原样跟踪约 1.6–2.6 ms；每轮内联检查中断标记约 9–10.5 ms，约慢 4–6 倍。这是刻意构造的最短循环；Wine/DXVK 整体成本尚未测，不能由此宣称不可用。
- 为补偿原版 Gum 分支慢路径漏存的 q8–q31，用公开 Transformer 在每个分支前把这 24 个向量寄存器压到原生栈、在目标块恢复。全 32 个向量寄存器检查通过，但相同约 50 ms 自旋期间，循环次数从块内直接分支的约 2,700 万降至约 470 万，**该诊断修法约慢 5–6 倍**。它不是对真实 Wine/DXVK 的性能预测。
- 以上均是缓存命中测量；原生对照受模拟器调度影响较大，主要比较同类 Gum 热路径。

## 尚未证实、继续阻挡全面迁移

1. **完整指令覆盖：**上述探针只覆盖若干具体编码。仍须覆盖其他普通和特殊访存、原子与排他序列的复杂组合、SVE/SME、权限与异常细节、间接跳转的所有目标和 PC 相对指令。未知编码须拒绝，不能悄悄 `keep()`。
2. **其余 CPU 状态：**已修复并验证当前 q16–q18 缺口；FPCR/FPSR、PSTATE 除 NZCV 外的可见状态以及其他 Gum 内部路径仍须逐项审计。当前补丁的长期维护和升级成本也需计入。
3. **故障现场：**诊断故障处理器知道单个探针的生成指令和借用寄存器位置。产品需按生成代码区间记录逻辑源 PC、访存阶段及暂存布局，在任意故障位置重建全部 guest 现场。
4. **并发与生命周期：**已证实“停稳、改写、失效、续跑”；尚未覆盖 Box64 多线程并发写同一代码页、跨线程缓存版本、线程退出后的 TID 复用和任务/地址空间回收。内联目标块寄存器恢复检查的成本也要计入真实负载。
5. **正式接线：**探针没有接入 systrap 的共享队列、`MapFile`/有序 FD、gVisor VMA、真实 `libgojni`、Kotlin spawn 与 Kratos 注册发现；也没有跑 224/255 arm64 baseline 或 Wine/DXVK。完成这些前不会迁入 systrap 业务成果。

**现阶段判断：固定 fork 解决了已定位的向量寄存器缺口；地址平移的完整覆盖、故障现场、任务生命周期和 arm64 baseline 仍是全面迁移前的验收门槛。syscall 保留现有 Gum callout。**
