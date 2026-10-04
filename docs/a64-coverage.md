# A64 地址语义覆盖矩阵

本表是实现与后续验收索引。2026-10-02 已执行宿主 arm64 的 39 项检查；4 KiB arm64 Android 的 A/B × 三种信号次序六轮均通过，每轮 113 个差分案例，四个 SM3/SM4 案例因设备 HWCAP 缺失跳过。详见 `docs/dbt-continuation.md` 及 probe-002 原始结果。67 条寻址/控制编码和新增 MSR/FP16FML 编码由 NDK Clang 核对。这些是针对性检查，完整 baseline 尚未运行，不代表全部 ISA 已覆盖。

最新 probe-007 六轮再次通过，另包含四种通用独占与 25 个动态取指故障检查；宿主现为 40 项。BR/RET 的目标从 canonical guest 寄存器恢复，热命中延后私有状态写入，fault recipe 新增 fetch_target，持久格式为 5。高压力/跨区路径仍有辅助访存或缩块，敏感硬件进展不能从模拟器结果推断。

| 类别 | 当前转换 | 必须验证 |
|---|---|---|
| 普通标量/SIMD 立即数 | GPR 基址换成 B+G 地址钉;SP 保持实际 B+逻辑 SP | 宽度、符号扩展、ZR、跨页、保护页、完整故障现场 |
| 寄存器偏移 | 保留原有扩展/移位,只替换基址 | UXTW/SXTW/LSL/SXTX、索引与目标别名 |
| 非对齐、预/后索引 | 保留原生访存和原生写回;GPR 逻辑写回单独更新 | 中止时原生写回值、SP 对齐、逻辑写回 |
| 成对/非暂存 | 保留原生 pair 编码与宽度 | LDPSW、SIMD pair、部分写入、双元素故障 |
| SIMD 结构/重复/单 lane | 保留结构访存;逻辑寄存器写回 | 组数、组跨 q31、lane、立即数/寄存器后索引 |
| LSE/CAS/CASP | 原生原子操作,连续寄存器对一组重命名 | 32/64 位、顺序属性、ABA、跨线程、故障回译 |
| LDXR/STXR 与 pair | 有界区间融合,避免成功路径辅助 store | 复杂跨区、动态分支、跨页、无可用 Q、每 CPU 的独占进展 |
| 高 GPR 压力 | 四个区域未使用 Q 保存影子,内部 INS/UMOV | 所有 GPR、完整 FPSIMD、TPIDR、分支与任意故障 |
| ADR/ADRP/字面量 | 逻辑 PC 常量或 B+逻辑字面量地址,语义重定位 | 磁盘缓存跨基址、跨页、浮点字面量 |
| BR/BLR/RET | 逻辑目标查 canonical 原始入口;task 提示和返回槽 | 全部 GPR、未对齐/无映射目标、嵌套调用、失效 |
| SP 显式运算 | 逻辑值运算;SP→SP 的 64 位非置标志加减原样 | NZCV、32 位运算、溢出、异常中的 SP |
| TPIDR | task 虚拟值,硬件 TPIDR 不改 | 线程/task 迁移、独占区域、完整恢复 |
| DC/IC | 地址投影后原生维护,IC 后执行端撤销软件代码缓存 | 无映射地址、别名、跨 worker、sentry 写入、故障续跑 |
| syscall | 汇编直写上游 ThreadContext,PC 为 SVC+4 | 全寄存器/PSTATE/FPSIMD/TLS、重启和线程迁移 |
| 等待/调度 HINT | 采用立即完成的 HINT 语义 | 零 syscall 自旋、长串 WFE/WFI、及时中断 |
| 未暴露扩展/未知编码 | 明确分类并报告架构异常 | 与 gVisor AllowedHWCap1/2 对账;合法已暴露编码不能漏译 |

## 一致性边界

guest 自身修改 A64 源码需按架构要求执行缓存维护。IC 的软件缓存管理只在 a64shim 执行端处理，不新增 sentry/systrap 内核通知或 Binder 协调。此前助手添加的 S7/写入协调已撤回；跨进程、调试写入及不能写保护的 backing 仍须在原始协议边界内完成验证。

## 运行验收

重构期间允许针对性运行，对同一输入比较原生与 DBT 的寄存器、PSTATE、FPSIMD、逻辑地址、写回及信号。已执行诊断 Service 的跨进程 FD 写入、别名失效、Go/ART 共存及现场迁移；生产 sentry/worker 集成与完整同步仍需补齐。完整 baseline 暂不运行，最终仍须 ≥229/255 且逐项零回退。
