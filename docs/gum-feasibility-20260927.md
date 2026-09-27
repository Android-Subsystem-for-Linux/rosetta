# Gum 地址偏移与异步中断专项：首轮源码审计及设备反证

> **历史首轮审计，执行结论已更新。** 后续公开 API 入口、双 FGS 异基址、内联翻译、安全点、缺页与停稳后 JIT 探针推翻了本文关于“完整入口必须依赖私有缓存地址”的判断。当前状态以 [Gum 专项当前结论](gum-status.md)为准；下文保留旧工程源码审计和当时的负面对照，不作为今天的不可行性结论。

日期：2026-09-27。状态：**门槛未通过，全面迁移未启动**。本报告区分源码事实、旧工程回归记录、当前原生探针和仍需在双 FGS worker 中验证的内容。运行中的 guest 必须始终留在 AMS 管理的 worker Service 进程；多个 guest task 仍可复用原生执行线程池。

## 现场与边界

- systrap 工作树的可恢复本地分支为 `codex/systrap-backup-20260927`，提交 `8272a5ecfc58fe3e4eae5023d1c346851f2f7eb7`，父提交 `65dd032300c3507dd89a5310d60a6de41138e0a3`。它包含当时已跟踪及未跟踪源码、索引状态对应的最终内容和子模块指针。`third_party/gvisor=b231670cad9abec49fc3408edd1f82db5de9162d`，`third_party/box64=2f130fab1d6e1a4ee8a71dc60cfdfcc839ad192a`，`third_party/corrosion=1499b14e4906a2890f5cee1547c8848db261753d`。
- `.tools/backups/systrap-20260927/` 另存了原索引、暂存/未暂存差异、状态、子模块日志、被忽略的运行产物及本地 Git bundle。备份时核对了分支树、工作树和索引的内容差异，并对 bundle 做了 `git bundle verify`。原 `main` 仍在原工作树，未清理、重置、改写或推送。
- Gum 专项工作树为 `.tools/worktrees/frida-feasibility`，分支 `codex/frida-feasibility-20260927` 从未改动的 `codex/frida-stalker-backup`（`124c33c8875002980345a69fa58698e5a9c8f05e`）切出。以下探针改动只在专项分支。
- 固定研究对象：Frida Gum `17.17.0`，上游 tag `ddc10c5559cbb41a3dd72866bfba6ff3945ffa5c`。源码暂存于本工作树被忽略的 `.tools/research/frida-gum-17.17.0/`，不修改第三方源码。

## 目标地址模型

```mermaid
flowchart LR
  S["sentry：只维护逻辑 G 与统一上限 C"] -->|"MapFile：G、长度、FD"| W1["worker 甲：先预留 B₁ 至 B₁＋C"]
  S -->|"同一逻辑 G 与文件页"| W2["worker 乙：先预留 B₂ 至 B₂＋C"]
  W1 --> E1["实际取指／访存：B₁＋G"]
  W2 --> E2["实际取指／访存：B₂＋G"]
```

`Bᵢ` 是进程独有的宿主基址；`G` 始终是 guest 可见的地址。上图只是待验证的设计，不是已实现的事实。容量须在 worker 加入实例前承诺；不足 `C` 就拒绝加入。每个 worker 的 `Bᵢ` 既不进入 sentry 状态，也不进入 guest 寄存器和 gVisor VMA。Wine 的低固定页只要求 `G` 在逻辑范围内，物理映射在高位 `Bᵢ＋G`；因此无需在含 ART 的进程里抢低宿主地址。

## 旧工程审计：思想与实现分开

阅读范围包括旧工程的 Go `rosetta/app/vessel/sentry/platform/rosetta/` 七个核心文件，Rust `a64shim` 的 boot、entry、arm64 前端、fault、control、transport、databus、thread、trace，以及 `slib` 的信号、线程与 task 死期，x64loader 的 Box64 ABI、信号、JIT 映射与构建接线；同时检查了对应载荷、L2 runner 和相关提交。以下路径均相对 `/Users/luke/AndroidStudioProjects/andock`。旧提交中的“通过”只作回归线索，未当成完整正确性证明。

### 可以保留的思想

| 思想与源码／历史依据 | 解决的问题 | 迁入代价与界限 |
| --- | --- | --- |
| `context.go:553-570` 的定向 `tgkill`；`tests/payloads/sigint_spin.S` 与 `tests/l2_device/run_all.sh:198-205` 的零 syscall 自旋判别 | sentry 可在 guest 不主动 syscall 时请求中断 | 保留“定向通知”，处理器只置标志；旧测试仅断言信号处理后的输出、退出码和 q0，不能证明任意落点全帧正确。身份必须在 guest 起跑前发布，不能依赖首个 syscall 补报。 |
| `boot/mod.rs:59-77` 的空 memfd 底板，提交 `68c4e79`；新备份 `a64shim/src/guest_memory.rs` 的单次 `MAP_FIXED` 恢复底板 | Gum 把不可读源页变成可读时，仍用内核定义的越 EOF `SIGBUS` 表示未提交页；解除映射时不把虚拟地址还给 ART/Go | 改成每 worker 的 `Bᵢ` 窗口，覆盖整个承诺容量；不能沿用旧固定同址窗口或旧 `munmap`。需独立验证 Gum 取指故障的完整续跑。 |
| `engine.rs:245-252` 与提交 `17541f4` 的翻译期页界守卫 | 阻止迭代器为了读下一条指令越过未映射页 | 仍需按实际物理代码页和逻辑 VMA 双重判断；只阻止跨页预读，不能解决块首未映射、执行时缺页。 |
| `engine.rs:482-515` 与提交 `8e2d64c` 把代码变化交给正式 `invalidate_for_thread` | 停稳后的块失效和重新编译 | 只能用于已停稳线程。上游实现需要远程改线程，可能调用短时 `clone`／`ptrace`；并发 JIT 的停稳协议和设备 SELinux 仍须验证。 |
| `addrspace.go:392-430` 的 `DataFD`＋`SCM_RIGHTS`，以及 `addrspace.go:444-469` 先发布死亡再关闭通道 | 文件页免大拷贝；拆卸时避免在途等待自锁 | 迁入后使用 systrap 原有共享消息和统一 FD 通道，验证 UID、ACK、所有权和孤儿 FD 关闭；不移植 databus 协议。 |
| `slib/src/taskdeath/mod.rs` 的“离开执行栈后清理、最后发送死期应答”，提交 `5e59849` 的 FP 交接数据离开活动栈 | 防止释放当前栈或在 sentry 收割后再次上行；避免深 RPC 栈覆盖交接帧 | 保留生命周期顺序和独立交接存储，重新接入 systrap task／worker；旧固定 VA 页不照搬。 |
| `x64loader/src/x64/abi.rs:1406-1459` 对 Box64 JIT 权限账与 mmap/mprotect/munmap 的同步 | Box64 必须知道哪些 x64 页可生成／保留翻译块 | 保留“权限和代码版本必须一致”的约束；新路线以正式 Box64 可执行程序和 gVisor binfmt 为起点，不能移植旧 x64loader 或 libc 仿真。 |

### 必须重新设计的思想

| 旧依据 | 缺陷或新要求 | 需要的验收 |
| --- | --- | --- |
| `engine.rs:284-323` 只重写 SVC 与 TPIDR，其余 `keep()` | 旧代码没有对普通访存实行 `Bᵢ＋G`；旧版能运行不能证明偏移模型可行 | 对每一类 A64 指令建立语义表和反例载荷，未分类指令在准入前拒绝；缓存命中路径逐类验证。 |
| `engine.rs:517-535` 的“最大缓存 PC 不大于当前 PC”回译 | 无严格区间上界，Gum 辅助代码或旧缓存地址可错映成 guest PC；至多扫描 100 万条，信号时延无界 | 每个生成区间记录半开范围、源 PC、指令阶段、代码版本；只对可证明“guest 全寄存器已恢复”的点采样，发布后无锁有界查找。 |
| `fault/mod.rs:1033-1108` 从同步信号中直接调用 `transport::report_interrupt` | `databus/mod.rs:554-588` 的 Android 等待路径调用 `Condvar::wait_timeout`，且使用标准库计时；信号上下文不满足 async-signal-safe | handler 仅核验 TID 并原子置待暂停；变换代码在安全点转到原生栈，再以正常线程上下文使用 systrap 队列。需含零 syscall 无限循环的有界延迟与全现场测量。 |
| `entry` 全帧和 Gum 备份分支 `binding.rs:800-830` 的“预取后跳缓存体” | 从外部直接进入 Transformer 观察到的缓存体地址不是 Gum 公共入口契约；直接回到源地址绕过 Stalker | 设计并验证由公开 API 管理的完整进入/切换接口，包含 x0–x30、SP、PC、PSTATE、FPSIMD、虚拟 TPIDR；若需扩 Gum API，先评审 fork。 |
| 旧 TPIDR 虚拟槽与 `callout.rs:293-316` | 保留 bionic 硬件 TPIDR，guest MRS/MSR 走虚拟值；旧版 x19–x28 读使用伪故障魔数 | 用生成指令或经过验证的调用接口覆盖全部 Rt；虚拟值随 task 切换和 systrap 交接，不能让 guest 改写宿主 TPIDR。 |
| 旧 `control/mod.rs:162-224,251-280` 的 `MAP_FIXED` 和 `munmap` | 未先检查每 worker 的实际预留边界；原 `munmap` 释放宿主地址洞 | 逐次检查溢出、页对齐和 `[Bᵢ,Bᵢ＋C)`；解除 guest 映射必须原子换回空 memfd 底板。 |
| `addrspace.go:400-430` 与 `ctrl.go:100-173` 的 FD 接线 | 旧控制 RPC 自建协议；`readLoop` EOF 后直接返回，而 `call()` 无超时阻塞收件，注释所说“各自超时”并不存在 | 共用新工程已有 UID 校验／`SCM_RIGHTS`／ACK／认领超时；systrap `MapFile` 保持有序 FD 冷通道。 |
| `x64loader` 的动态缓存、信号和程序退出路径 | 旧版把 Box64 嵌进定制引擎，与当前“系统级 Box64 可执行文件”模型不同 | 用现行 Box64 构建与 binfmt；对 JIT 的并发 W→X、同址改写、执行中失效作版本化、停稳和重编译验证。 |

### 应放弃的具体实现

- `a64shim/src/fault/mod.rs:970-985` 的 q 寄存器存储偏移每对只增加 16 字节，`stp qN,qN+1` 实际写 32 字节，连续对相互覆盖；后面却按完整 528 字节读取。旧 `sigint_spin` 只检查 q0，无法发现 q2–q31 损坏。此代码不能作为全现场中断入口。
- `a64shim/src/frontend/arm64/enter_aarch64.S:72-94,136-158` 以 x17 保存目标 PC 并 `br x17`，没有装入 guest x17；旧文案声称“全寄存器恢复”不成立。不能用每块 `restore_x17` 弥补正式热路径。
- `a64shim/src/frontend/arm64/engine.rs:404-479` 的 `UnsafeCell` 源页数组在读者运行时原位改写已发布项；“单写者”不能消除与 Gum 变换线程或信号读者的数据竞争。需要不可变快照或有序原子结构。
- `a64shim/src/trace/mod.rs:123-127,170-176` 的条目先把 `a` 写在偏移 0，又在偏移 0 发布 `seq`，导致 `a` 的低四字节被覆盖；旧追踪值不能作为精确证据。
- 把 `gum_stalker_flush` 当作代码失效、把“下次 SVC 补报”当作零 syscall 循环的中断保证、以未验证的缓存体地址作为产品入口，以及旧固定同址预留，均不得迁入。
- 旧 `tests/payloads/thread_churn.S:15` 的实际循环次数是 **50**，但文件注释和 `tests/l2_device/run_all.sh:221` 称“600 次、覆盖超过 255 的旧上限”；`git blame` 显示该矛盾从载荷首次加入即存在。它仍能测基本线程创建/退出，不能作为“线程 key 超过 255 后可回收”的证明。新测试需直接核对执行次数，不能沿用旧通过记录。

## 当前 Gum 17.17.0 的公开接口边界

固定 tag 的 [ARM64 Stalker 实现](https://github.com/frida/frida-gum/blob/17.17.0/gum/backend-arm64/gumstalker-arm64.c) 在 `2611-2660` 行于 Transformer 运行前写入恢复 x16/x17 的块前缀；`3925`、`4480-4510`、`5030-5055` 等辅助代码依赖当前 SP 下方的空间。[公开头文件](https://github.com/frida/frida-gum/blob/17.17.0/gum/gumstalker.h) `165-255` 行的方法可变换指令、预取、跟踪、停用、失效和设置 observer，但没有“辅助代码使用独立栈”或“以任意完整 CPU／FP 现场进入缓存”的方法。`GumCpuContext` 缺 FPCR/FPSR。公开 `gum_process_modify_thread` 仅解析/写回通用寄存器，其 [Linux 实现](https://github.com/frida/frida-gum/blob/17.17.0/gum/backend-linux/gumprocess-linux.c) 为短时 `clone(CLONE_VM|CLONE_SETTLS)` 子进程＋`ptrace`；它可作为控制面候选，不能单独恢复完整 FP 现场，也须在真实 FGS 验证 SELinux。不应按更新的 `main` 猜测固定版本行为。

`gum_stalker_invalidate_for_thread` 的固定版本实现在目标块入口失效跳板仍被执行时循环重试；它不能当作异步中断。`trust_threshold=-1` 会在块再次进入时比较源字节，提供代码变化探测但不提供线程暂停；旧提交的“自环 13.6 倍、拷贝 48 倍”仅是历史测量，仍需本机重新量化。

另一个映射生命周期风险来自固定 tag 的 [`gum_ensure_code_readable`](https://github.com/frida/frida-gum/blob/17.17.0/gum/gummemory.c)：Android API 29+ 在 Transformer 读取源代码前给不可读页增加 READ，并把**宿主页地址**记入进程级哈希表；该表在此源码中没有解除登记入口。同一 `Bᵢ＋G` 经 `Unmap` 底板、重映射、权限变化后，Gum 可能把旧页登记误用于新页。空 memfd 的越 EOF `SIGBUS` 处理了首次软化后的缺页，但不自动解决这个跨代缓存问题；需设备探针验证并决定是保证物理代码页始终可读，还是修改 Gum 后端。API 26–28 未走这条软化分支，故要分别验收。

## 4 KiB Android 设备：已复现的原生探针

设备 `emulator-5554`，`getconf PAGESIZE=4096`。这些探针是 Android 原生进程，**不是 FGS worker**，只能证明局部机制，不能冒充执行门槛。编译使用本工作树 `a64shim`、NDK 30 和原样 Frida Gum 17.17.0 静态库，`--features direct-probes`。

| 探针 | 结果 | 证明范围 |
| --- | --- | --- |
| `stalker_entry_probe --cold` | 退出 0；首块及第二块现场检查均 `true` | 已缓存体入口在这个固定构建中可跑；仍不是公开产品接口。 |
| 新增负面对照 `stalker_entry_probe --cold --source-entry` | 连续 3 次退出 133；没有进入 syscall 回调 | 信号帧直接恢复到原始 guest 源 PC 会绕过已经启用的 Stalker。 |
| `stalker_entry_probe --cold --bad-sp --inspect-bad-sp` | 连续 3 次 GumExceptor 报 `stp x19,lr,[sp,#-144]!` 所在地址，SP 在保护页边界 | guest 本身尚未访存，Gum 辅助代码已触发保护页；当前路径不能接受。 |
| `stalker_interrupt_snapshot_probe` | 64 次合格现场需 88 次投递，24 次不在严格安全区；合格样本的 x16/x17 保持预设值 | 任意信号落点不能直接按 guest 现场上报。它只覆盖一个间接分支循环，未核对全 31 个通用寄存器和 FP。 |
| `stalker_interrupt_probe` | 运行中单指令自环，失效调用 1 秒未返回，随后探针按预期退出 0 | 失效 API 不可充当立即暂停。 |

复现方法：在本工作树执行 `ANDROID_NDK=/Users/luke/Library/Android/sdk/ndk/30.0.16248370 CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=/Users/luke/Library/Android/sdk/ndk/30.0.16248370/toolchains/llvm/prebuilt/darwin-x86_64/bin/aarch64-linux-android26-clang CARGO_TARGET_DIR=.tools/target cargo build --manifest-path a64shim/Cargo.toml --locked --target aarch64-linux-android --features direct-probes --bin stalker_entry_probe --bin stalker_interrupt_snapshot_probe --bin stalker_interrupt_probe`。然后将 `.tools/target/aarch64-linux-android/debug/` 中三个同名可执行文件分别 `adb push` 到 `/data/local/tmp/`，用上表参数经 `adb shell timeout 10` 运行。负面对照的退出 133 是 `brk` 终点被原生执行的预期反证；正常冷入口退出 0 是正对照。

## 尚未过门槛：逐项清单

| 项目 | 旧工程 | 现有探针 | 正式路径 | 此轮结论 |
| --- | --- | --- | --- | --- |
| 两个 FGS worker 各自预留不同 `Bᵢ`，统一容量 `C` | 没有；旧版同址预留 | 没有 | 没有 | 待实现与实机验证。 |
| Wine 固定低逻辑页 `G` 映到 `Bᵢ＋G` | 没有 | 没有 | 没有 | 待验证。 |
| 取指、普通/特殊/原子访存、间接跳转、PC 相对指令和 SP 的内联平移 | 没有；旧 Transformer 大多 `keep()` | 没有 | 没有 | 需要完整 A64 语义覆盖，不能以小载荷通过代替。 |
| `MapFile/Unmap`、故障地址、syscall 指针边界 | 旧同址模型有 FD/映射接线 | 空 memfd 底板局部通过 | 偏移模型没有 | 须按 worker 基址重接，卸载保留底板。 |
| 零 syscall 无限循环有界中断、准确全帧 | 旧信号投递及一次 L2 自旋载荷 | 64/88 采样与失效负测 | 没有 | 只置标记＋内联安全点尚未实现；热路径成本尚不可报告。 |
| Gum 辅助代码与 guest 栈保护页 | 旧交接数据另页，未解决 Gum 自身压栈 | 当前负测稳定复现 | 没有 | 公开 API 无辅助栈配置；需架构选择。 |
| 首次/跨 task 完整入口 | 旧跳板丢 x17 | 固定版本缓存体探针通过，源入口负测 | 没有 | 需要稳定公开入口或先评审 Gum fork。 |
| 未映射代码故障与续跑 | 旧空 memfd＋页界守卫 | 有 SIGBUS 局部探针 | 没有 | 变换期、运行期、Gum helper 三类故障需分别处理。 |
| 同址代码页重映射后的 Gum 可读性缓存 | 旧模型没有跨代校验 | 没有 | 没有 | 固定版本 `gum_ensure_code_readable` 按宿主页地址永久记账；需验证重映射和权限变化。 |
| Box64 JIT 并发改写 | 旧引擎有部分权限账 | 停稳后的单页改写曾做探针 | 没有 | 并发 writer/runner、停稳、版本和失效成本未测。 |
| Go/ART 信号共存、x18、虚拟 TPIDR | 旧有装配/TPIDR 实现 | Gum 备份有单进程、双 FGS 局部探针 | 没有端到端新路径 | 要在 API 26+ 真实 FGS、含 Go/ART 版本上重新验收。 |

## 需要评审的架构分叉

1. **只用 Gum 公共 API，完整虚拟化 guest SP。** 硬件 SP 长期指向安全的原生执行栈，所有 guest 读写 SP、以 SP 为基址的访存、栈增长与异常都由 Transformer 内联重写到 `Bᵢ＋G`。Gum 的辅助压栈因此安全。代价是 A64 全面重写，普通栈指令也付热路径成本；必须覆盖排他访问序列、SVE/新扩展、非法指令和缓存命中。完整入口仍须经公开 API 单独找到稳定接缝。当前没有足以认定它可行的设备证据。
2. **维护 Gum fork，补正式的客体执行接口。** 在 ARM64 后端增加独立辅助栈、受支持的完整现场入口和准确缓存 PC 元数据，再用 Transformer 完成地址偏移及安全点。可收敛最高风险，但会长期维护 Frida 17.17.0 变更、Android ABI 和每次升级的后端差异；Box64 JIT 停稳和访存重写仍不会自动解决。未经评审不开始 fork。
3. **继续保留 systrap 备份路线。** 它已有 224/255 arm64 baseline 的历史目标记录，但含 ART 的同址冲突仍未解决。它是本专项未过门槛时的可恢复基线，不将当前 Gum 局部探针误判为替代完成。

建议先评审 **“完整虚拟化 SP 的公开 API 路线是否值得承担完整 ARM64 DBT 成本，还是允许维护 Gum fork 以提供明确的执行接口”**。在此之前只进行诊断性探针；不迁入 systrap 业务成果，不修改 Gum 上游，不声称双 FGS 地址偏移或 224/255 baseline 已实现。
