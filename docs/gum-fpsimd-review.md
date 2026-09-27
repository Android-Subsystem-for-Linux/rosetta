# Gum ARM64 向量现场：需要评审的接缝

**结论范围：Frida Gum 17.17.0、Android ARM64 4 KiB 模拟器。** 这是具体正确性缺陷，不是“Frida 路线逻辑上不可行”的证明。未修改 `third_party/frida-gum`，未建立 Gum fork。

## 实证

新增独立最小探针 `stalker_vector_minimal_probe`：普通 Rust 调用进入含回边的原生 arm64 函数；Gum 仅用 `iterator_keep` 跟踪，既没有客体完整现场入口，也没有地址重写、信号或 syscall。原生执行与普通 Gum 跟踪均得到 `gum_mask=0x0`。仅在**首次编译跳转目标块**的 Transformer 回调中，依照宿主调用约定主动改写由调用方负责保存的 q16–q18，Gum 跟踪后得到 `gum_mask=0xe`，目标块的 callout 同时记录 `callout_bad=0x70000`。这把缺口限定在 Gum 从客体执行进入变换回调时的向量保存边界；不能再归咎于我们的地址重写或信号处理。

同一 guest 入口用信号帧/变换前缀恢复 32 个互不相同的 Q 寄存器；执行纯用户态回边，再在安全点比较全部 32 个值。

| 路径 | 结果 |
| --- | --- |
| 原版 `iterator_keep` 虚拟化回边，无信号，只由控制线程置待暂停标记 | `SAFE_POINT_FAIL`，q16–q18 改变，`bad_mask=0x70000`。排除了信号处理器为直接原因。 |
| 同一路径，经定向信号置标记；设 `trust_threshold=0` | 同样损坏 q16–q18。 |
| 公开 writer 把该**块内直接回边**编为缓存内分支，绕开 Gum 分支助手 | `SAFE_POINT_PASS`，32 个 Q 全部正确。仅适用于这种已知直接回边。 |
| 公开 Transformer 在原版分支前保存 q8–q31、目标块恢复 | `SAFE_POINT_PASS`，32 个 Q 全部正确；含 ART＋Go 的 FGS PID `29435` 通过。 |

含 ART＋Go 的 FGS PID `29359` 在原版分支路径得到同样 `bad_mask=0x70000`；PID `29402` 的块内直分支通过，PID `29435` 的逐分支保存通过。原始日志见 [4 KiB 设备日志](../tests/gum_fgs_probe/results/2026-09-27-4k-logcat.txt)。

固定 tag 的 [`gumstalker-arm64.c`](https://github.com/frida/frida-gum/blob/17.17.0/gum/backend-arm64/gumstalker-arm64.c) 中，`gum_exec_block_write_prolog_helper` 的 **MINIMAL** 分支只存 q0–q7，对 `GumCpuContext.v[8:32]` 仅留空位；对应 `gum_exec_ctx_write_epilog_helper` 也只恢复 q0–q7。`gum_exec_block_write_jmp_transfer_code` 的分支慢路径使用该 MINIMAL 序言调用 C helper。AArch64 guest 的普通分支不是一次 ABI 函数调用；q16–q31 仍属于 guest 现场，不得由宿主 helper 随意改写。以上代码事实与上述 A/B 探针吻合。

最小探针复现命令（4 KiB arm64 Android 设备）：构建 `a64shim` 的 `stalker_vector_minimal_probe`，推送到 `/data/local/tmp/rosetta_vector_minimal_probe`；直接运行输出 `clobber=false ... gum_mask=0x0 ... callout_bad=0x0`，加 `--clobber-in-transform` 输出 `clobber=true ... gum_mask=0xe ... callout_bad=0x70000` 并以断言失败退出。故意改写 q16–q18 只发生在宿主 Transformer 回调里，不会写入生成的 guest 代码。该回调按 AArch64 调用约定可以使用这些寄存器；跨越回调前的 guest 值应由 Stalker 保护。

## 可选处理及代价

| 选项 | 收益 | 代价和仍需验证 |
| --- | --- | --- |
| **A：只用公开 API，在所有可能进入 Gum helper 的分支前后自行保存 q8–q31** | 不维护 Gum 改动；具体探针已证明可恢复正确性 | 每个相关分支移动 384 字节向量状态，还需给所有动态目标添加安全的条件恢复。相同约 50 ms 紧循环里，完成轮数约为块内直分支方案的 **1/5–1/6**。这对 Wine/DXVK 是重大性能风险，但整体负载尚未测。 |
| **B：在固定 Gum release 上给 MINIMAL 序言/尾声补齐 q8–q31 保存恢复** | 只在 Gum 进入慢 helper 时保存；回填后的热分支有机会保持原速。上游代码已为 32 个向量寄存器留出上下文布局 | 需要维护、构建和升级一个明确的 Gum 补丁；还须审计 FPCR/FPSR、PSTATE 与所有慢路径，并在 FGS/Box64 JIT 上量化成本。此处只提出方案，尚未实施或验证。 |
| **C：公开 writer 自行降低全部 guest 分支** | 已知同块回边可正确且快速 | 间接目标、条件分支、跨块缓存与失效会逐步变成自己的 DBT 后端；偏离复用 Stalker 的初衷。 |

**建议评审 B 作为下一项针对性验证**，条件是仅从固定 Gum tag 起做可复核的小补丁，先验证全 FPSIMD 和热路径成本，再决定是否长期维护。若不接受 Gum 补丁，A 仍可继续，但应先在 Wine/Box64 代表负载上验证其成本。systrap 备份继续保留。

若选择 B，首个可复核补丁的范围很窄：MINIMAL 序言把目前“存 q0–q7、为 q8–q31 留空”的循环改为存满 q0–q31；配对尾声把“只恢复 q0–q7”改为恢复全部 32 个 Q。`GumCpuContext` 已经为 32 个 Q 分配了空间，故不需改公开结构体或 systrap 协议。随后单独检查 FPCR/FPSR 与其他 PSTATE 位，并复跑本报告的双 FGS 负/正对照、JIT、栈边界和缓存命中基准。Gum 后端本身是 C 实现，这一处修复无法通过在 Rust 侧多写 FFI 来替代；正式产品的其余 shim 抽象仍由 Rust 承担。
