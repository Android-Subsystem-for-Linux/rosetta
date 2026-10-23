# shim 双前端执行端

`shim/` 是用 Rust 独立实现的新执行端，使用 yaxpeax-arm 和 yaxpeax-x86 解码 A64、x64，由同一个 A64 后端生成满足虚拟 TLS、地址窗口及 syscall 虚拟化契约的最终代码。Box64 等 DBT 仅供研究机制、功能和性能对照，不作为运行时依赖，不导入其执行器、装载器或库包装实现。它没有对旧 `a64shim` 的代码或运行时依赖，已经能沿真实 Sentry 路径运行部分普通 A64 程序；完整指令、源码一致性和产品验收仍未完成。当前产品继续使用旧模块，旧模块保留为只读参考，正式切换以前不删除。

```mermaid
flowchart LR
    A[A64 原始字节] --> AF[A64 前端]
    X[x64 原始字节] --> XF[x64 前端]
    AF --> O[共享操作与原始 A64 轻路径]
    XF --> O
    O --> B[A64 后端]
    B --> P[不可变 Artifact]
    P --> E[Executable：Arena 中的执行视图]
    F[调用方独占的 Frame] --> T[ExecutionThread]
    T --> E
    E --> R[边界或同步故障及架构状态]
    E --> D[普通 A64 原生分派]
    D -->|目标命中| E
    D -->|未命中| R
```

## 职责与所有权

| 部件 | 当前职责与限制 |
|---|---|
| `source::Source` | 唯一的原始来源，保存 ISA 与按地址排序的真实字节段，相邻段合并；空洞不填字节。A64 要求四字节对齐；x64 保留可变长度及跨页指令。逐段字节相等才是相等证明，它本身不观察并发写入。 |
| `target::Target` | 显式区分代码的原生特性条件与 A64 guest 已获承诺的特性，不探测编译主机、不自动取交集。当前只跟踪 DIT，不能代表所有 A64 扩展均已校验。 |
| `bootstrap` | 从唯一 `proto/` 生成既定引导配置与回执。Hosted 构造按生成的 Go ABI 核对完整协议区、槽位及算术；初次容量为零时采用明确的预留策略。 |
| `frontend` | 区分截断、非法、合法但未实现的指令。普通 A64 数据处理可保留编码，需要虚拟化的效果变成共享操作。x64 直接产生共享操作，不调用 Box64 dynarec。 |
| `frontend::Block` | 临时拥有唯一的来源、实际入口与已译码指令。A64 普通区域沿本次已取源码收集可达控制流，独占区域可请求缺失来源；发布来源只保留实际译码的相邻指令段。后端直接消费它，避免整块重译码；独占区域的 SIMD 使用归集目前还会单独解析原始操作数。 |
| `ir` | 表达逻辑寄存器、有效地址、TLS、访存次序、运算、标志位及控制转移。A64 不强迫展开成通用 SSA。 |
| `backend::Compiler` | `compile(source, target)` 显式接收全部当前编译条件，生成进程地址无关的机器码与逻辑 PC 区间。区域内部边直接链接；符合条件的普通 A64 区外跳转、调用、返回和顺序接续经固定原生分派器衔接，其余出口返回调用方。 |
| `backend::Artifact` | 单一不可变编译结果，持有来源、独立的实际入口、未取得的静态后继、Target、机器码、原生 PC 区间及去重的位置描述。普通 A64 可带相对的衔接前缀偏移；来源起点可以低于实际入口，不含可执行映射、宿主指针或数据库连接。 |
| `runtime::Arena` | 一次建立 memfd 的 RW/RX 双映射，按显式页对齐预算在同一区内追加发布多份产物。对写别名做数据缓存清理，对执行别名做指令缓存失效；不会为每一份产物调用 mmap/mprotect。当前尚无区内回收，满额报错。 |
| `runtime::Executable` | 持有产物、执行偏移和代码区的共享所有权；原生入口描述与段表只引用该产物已有的 Source 字节。Arena 销毁后已发布实例仍有效，最后一个持有者释放两份映射。不与旧运行时共享缓存。 |
| `runtime::NativeCache` | 同一 Hosted Code 的有界原生入口索引，保存非拥有的入口描述指针和机器码发布代数。强所有权与准入、退休规则见[原生分派与发布同步](shim-hosted.md#原生分派与发布同步)。 |
| `runtime::hosted::Executor`、内部 `State` | 通过既定 UniFFI/Bootstrap 入口拥有一个 A64 Hosted 实例，组合真实服务、启动闸、取码/产物复用与停止回收；当前限制见[Hosted 执行](shim-hosted.md)。 |
| `runtime::RunControl` | 一份本地命令字及执行许可，许可覆盖取码和整条跨产物执行链。暂停映射编辑时先发布状态并通知，再等待所有执行者归还许可；不修改共享 systrap 协议。 |
| `runtime::ExecutionThread` | 绑定创建它的原生线程，不能跨线程移动。入口登记唯一 Active，原生衔接时更新其当前产物，退出清除登记；同步故障返回 `Stop::Fault`，正常退出返回 `Stop::Boundary`，原生控制通知返回内部 `Stop::Interrupted`。独占本线程的外部 pipe、内部唤醒接收端及信号栈。 |
| `runtime::Wake` | 只向目标原生线程发送内部通知，内核持有原 task 身份；不保存待复用的数字 TID。由控制者持有至该线程真实退出并 join，不代表停止条件或暂停确认。 |
| `runtime::filter` | 在 Hosted 的实际 a64-exec 线程启动时安装一次策略，成功后才发布 TID；不使用 TSYNC，不向辅助线程安装，不在每次 run 安装。 |
| `runtime::control::ControlServer` | 同步接管并核对端点，异步完成既定 P2P 认证并运行压力监测。Hosted 拥有服务线程与取消端点，Ready 不等待认证。 |
| `runtime::files::Table` | 沿用[映射文件交付契约](../ipc/mapping-files.md)，只维护一份资源与关联。控制服务在锁外导入 FD、取得 dev/inode 与不可变访问模式，再校验关联与退役并原子提交序号；映射取得 Arc 后不持表锁，退役不撤销仍被持有的 FD。O_PATH 不被误认成可读映射，不缓存可变 seals 或状态标志。 |
| `runtime::memory::Reservation` | 独占一段精确容量的原生预留区，两端各保留一个实际宿主页大小的保护带。替换、保护及清空仅限内部范围，清空以 PROT_NONE 固定映射替换；只管理原生区域，不保存 guest 映射记录或协议状态。 |
| `runtime::memory::AddressSpace` | 独占 guest/stub 两个预留区、复用同一文件资源表，并维护一份区间簿。支持映射、权限与解除映射的逻辑地址投影、FD 引用及分段偏移；已发布协议视图的完整页不可重映射、改权限或解除。原生失败只在证明重新取得范围后恢复所有者，否则返回不可继续的错误。冷读与内部热比较共用范围规则，热比较的信号及许可前提见[取码与复用](shim-hosted.md#取码与产物复用)；源码写监视尚未完成。 |
| `runtime::syscall::Message` | 校验并固定 AddressSpace 中实际的 R 请求页和 RW 回复页，借用原映射执行上游序号与 futex 握手；不另建映射或修改 Sentry 的 state。关闭唤醒受已交付序号约束。调用方负责唯一服务、地址空间与 backing 活期、映射操作同步和停止后 join；Hosted 拥有实际服务线程并在停止后 join；APK 调用方仍未切换。 |
| `runtime::queue::{Queue, Thread, Context}` | Queue 借用原共享队列和全部 context 槽；Thread 绑定一个原生线程的 Msg 与 active 计数义务；槽 CAS 产生唯一 Context token，其 Frame 是唯一执行现场，完成消耗 token。实现取票、计数、spinning 与 futex 等待；已由 Hosted 接入 Create/Start、实际 Frame.PC 调度、内部暂停/停止和 join；完整程序与 APK 验收仍未完成。 |
| `runtime::SignalInfo`、`Fault` | 完整 128 字节 siginfo 是 signal/code/errno/address 的唯一信息源。真实同步故障保留其它 union 字段，仅重写对应的逻辑故障地址；软件异常自行构造。原生 PC 与可选 ESR 单独保留，不用零伪造缺席的 ESR。 |
| `recovery` | 纯 Rust 的位置解释和架构恢复，基于原生快照与保存帧恢复当前支持的状态；不访问宿主内存、不分配、不等锁。 |
| `state::Frame` | 独立执行器的寄存器帧。A64 保存全部 GPR、逻辑 SP、完整 guest PSTATE、Q0–Q31、FPCR/FPSR 和虚拟 TLS；按 Target 托管 NZCV 和可选 DIT。x64 当前只保存已实现整数指令所需的 GPR、RFLAGS 与 FS/GS，完整 SIMD、x87 等架构状态尚未完成。 |

原生交互和 `unsafe` 只在 `runtime`。源码、操作、解码、发射和恢复层禁止 `unsafe`。`ExecutionThread::run` 仍有明确的原生前提：调用方保证 guest 地址只能访问它拥有的地址窗口或产生故障，不能指向宿主对象，已发布机器码保持不可变。独立调用方仍须提供源码一致性保证；Hosted 的入场字节核对不代替完整并发写入语义，详见[取码与产物复用](shim-hosted.md#取码与产物复用)。程序须能终止，或已绑定控制 pipe 并有外部通知来源；受控线程须屏蔽未托管的异步信号。窗口基址须按 32 字节对齐，入口在改变 Frame 前校验；产品的页对齐窗口满足此条件。地址平移因此保留当前最宽 SIMD Q pair 的天然对齐和对齐块边界，包括 Arm FEAT_LS64WB 的 32 字节访问条件，不在每次访存前检查。独立同步故障、控制返回和 A64 Hosted 调度已实现；源码一致性、完整指令和产品验收尚缺，因此还不能替代现有产品。

预留区采用 Linux 的匿名 PROT_NONE、MAP_NORESERVE 映射，不自动缩小请求容量或建立全局基址镜像。QEMU 的 [reserved_va 解除映射路径](https://github.com/qemu/qemu/blob/v10.0.0/linux-user/mmap.c#L254)同样用 MAP_FIXED 的 PROT_NONE 替换保留地址。这里的严格范围接口不接受上游全空间清扫参数；后续地址空间层须先投影到实际 guest 窗口或 stub 私有区域。空闲 stub 归还时保留执行器地址空间，最终停止且所有执行线程、信号和共享视图读者退出以后才能销毁预留区。

会扩张映射范围的 MAP_GROWSDOWN、MAP_HUGETLB 和 hugetlbfs 文件不接受；普通文件替换在冷路径用 fstatfs 核对文件系统类型，该成本不计为免费。参数检查失败不触碰映射；真正的 MAP_FIXED、mprotect 失败沿用原生错误，不能宣称旧 VMA 已回滚。

MAP_FIXED 错误可能已解除旧映射，空洞可被宿主其他分配者占用，因此 `replace` 和 `reset` 是原生层的 unsafe 接口：调用方负责与执行者和内存读者同步，不能使仍存活的 Rust 引用或协议视图失效；失败后若不能证明并恢复完整所有权，就必须放弃对象及其地址或结束原生进程，不能无条件重试、panic 展开后整区 Drop，也不能用 MAP_FIXED 覆盖未知映射补洞。完整地址空间层尚须处理恢复、失败和停止语义，unsafe 标注本身没有解决这一级问题。[Linux v5.4 mmap_region](https://github.com/torvalds/linux/blob/v5.4/mm/mmap.c#L1706) 在解除旧映射后仍会调用可失败的文件映射方法；[mprotect](https://github.com/torvalds/linux/blob/v5.4/mm/mprotect.c#L450) 也可能部分提交。

预留区使用实际宿主页粒度，但这不表示 Hosted 已支持 16KiB 页：现行共享消息要求两个独立 4KiB 页、不同 RO/RW 权限，不能通过扩大映射冒充相同协议。

`AddressSpace` 使用显式容量和 stub 逻辑范围构造，当前要求 4KiB 宿主页。guest 地址投影为 `B + G`；高位 stub 地址投影为独立原生区域的 `S + (G - stub_start)`，不能直接加到 guest 基址。全空间解除映射先与两个实际拥有的逻辑区间相交；映射与保护不能跨投影边界或裁剪后成功。最终返回的 mmap 地址仍是请求的逻辑值。Native EXEC 被去除，原 guest 权限留在区间簿；`read_code` 从实际可读投影取有界快照，保留私有 COW 和 EOF 尾页；原始 execute-only 的不可读投影明确返回 Unsupported，不改读原文件。快照不提供并发写入一致性。

区间簿以起点为唯一索引，拆分保留文件偏移、同一 Arc 资源及协议固定性质。只在修改完成后检查受影响范围与相邻项，合并地址、偏移连续、权限/flags/固定性质相同且资源 Arc 相同的记录；不把同 inode 的不同打开描述合并，也不跨真实空洞。权限更新依逻辑映射顺序提交，遇到后段只读资源或缺口时保留已成功的前缀；不把一次原生 mprotect 失败当作整段未改变。

协议视图在全部来源、权限、初始状态和 backing 别名校验成功以后，通过同一个 AddressSpace 固定覆盖它的完整 4KiB 页。仅允许固定 stub 投影中已有的完整映射，先验证整组范围再标记区间簿；不新增映射所有者、注册表或每次执行锁。后续 mmap、mprotect、munmap 只要与固定页相交，即在任何原生操作以前回复 `EBUSY`；跨 guest/stub 的全空间解除请求也先预检全部实际交集，不能先清 guest 再拒绝 stub。普通 guest 范围不检索协议标记，仍允许原 Go 的 stub 外全空间清扫。

固定性质持续到整个 AddressSpace 退役，不提供局部解除固定。原 Go 的成功 sysmsg 槽、queue 和 context backing 同样保留到执行器死亡，context 复用只重新初始化 payload；Start 以前的 Msg 准备映射仍可完成 RO→RW，最终 Thread 构造时才固定。固定页仍可按原权限读写 payload；它不防止 Sentry 违反既定契约而截短来源文件，也不代替所有 view、服务、关闭调用和原生线程退出后的真实 join。协议页拒绝须作为普通 Linux 错误回复，不能让 syscall 服务直接退出而使 Sentry 永久等待。

固定更新在调用原生函数前即用 ManuallyDrop 暂停该所有者的析构。`FixedError::BeforeUpdate` 才能无条件回装原所有者；`NativeUpdate` 仅尝试一次整段 PROT_NONE 的 MAP_FIXED_NOREPLACE，且不带 MAP_FIXED。精确返回原地址才证明重新取得整段 VA，此时移除旧逻辑映射并保留原 errno；这没有恢复旧内容。EEXIST 可能是旧映射、部分映射或宿主抢入，不能推断归属，也不覆盖补洞。无法恢复时放弃该预留区、使地址空间不可用，未知区间不再整区析构；调用方必须停止执行并结束该执行器，不能无限空闲复用。原生保护出现无法确定的部分失败时，同样禁止后续使用映射簿，但仍连续拥有的区域可正常析构。该失败路径不增加逐访存检查或常驻 VMA 轮询；Hosted 在解除暂停前先置停止，服务错误使角色真实退役。

后端代码按发射职责组织，所有发射方法共享同一个 `Compiler`，不复制代码缓冲、标签、恢复布局或 SP 对齐证明。访存的执行与成功后恢复点放在同一处维护。

`Target` 不含当前 Frame、CPU 编号或进程地址，也没有默认条件或自动降级构造。离线主机可以显式构造要求原生 DIT 的目标，这表示执行要求，并非已经探测到了该主机的能力。guest 承诺 DIT 而原生目标没有 DIT 时构造失败；编译器按 guest 条件译码，发布再校验实际宿主。当前 DIT 值属于执行现场，不进入编译条件或缓存身份。

`runtime/execution.rs` 维护同一 `ExecutionThread` 的活动登记、现场和退出，代码区所有权由 Arena 管理。实际宿主能力在发布冷路径由 `getauxval(AT_HWCAP)` 读取并作为进程级不可变结果保留，不采用构建时 `+dit` 假设或试执行非法指令。系统 HWCAP 是跨核迁移可依赖的用户态 ABI，见 [Linux A64 HWCAP](https://www.kernel.org/doc/html/latest/arch/arm64/elf_hwcaps.html)。`Arena::publish` 是 Executable 的唯一构造口，从 Artifact 读取条件并校验实际宿主；不满足时返回 `Unsupported`，不消耗代码区，也不改写请求条件。产物、系统能力与已发布代码均不可变，因此校验一次即覆盖该进程内的共享与执行，不在每次 `run` 或每条 guest 指令里重复检查。Arena、Executable 和 Frame 不复制一份 Target。

固定 Box64 源码的 `src/os/hostext_linux.c::DetectHostCpuFeatures` 用 HWCAP 建立宿主能力表，`dynarec_arm64_helper.c::doEnterBlock` 在发射时按 `cpuext.atomics` 选择 LSE 或独占指令。这里借鉴冷路径选择特性、生成码避免重复检测的做法；新 shim 还须保存可离线复现的 Target，不能直接以编译进程的全局表代替产物条件。

文件树表达实现的归属。A64 专属指令族位于 `frontend/a64/`，由 A64 译码入口组织，不与其他 ISA 的前端平级。机器码执行验证只由 `runtime/tests.rs` 引入：一般执行、访存、独立原生恢复各按职责组织；其他职责的单元测试随其模块维护。访存夹具与独立恢复预期模型保持分开，避免用实现本身产生测试答案。

依赖按实际框架职责保留。声明依赖不代表对应运行能力已经完成，产品替换仍须逐项接入和验证。

| 依赖与职责 | 当前状态 |
|---|---|
| `mimalloc`：全局分配器 | 宿主与 Android 统一使用，不按目标平台切换分配器。 |
| `android_logger`、`log`：Android 日志 | 已在执行线程冷初始化路径设置日志后端；完整执行器的诊断路径尚须落实。 |
| `zbus`、`async-io`、`futures-lite`：既定执行端控制通信 | 已接入 Hosted 的认证、首报、映射交付、取消和服务线程 join；APK 内验证尚缺。 |
| `uniffi`、`prost` 及生成工具：语言接口与共享消息 | 已导出 Executor 对象并使用唯一 schema 的引导/回执；Android 绑定交付与 Worker 切换尚未完成。 |
| `libc`、`rustix`、`ndk`、`ndk-sys`、`linux-raw-sys`、`zerocopy`：原生 API 与布局 | 当前部分原生路径已使用 libc；其余既定原生接入能力仍须逐项落实。 |
| `serde`、`postcard`、`xxhash-rust`、`rusqlite`：序列化、身份与持久缓存 | 保留依赖；完整缓存机制及唯一 schema 所有权的切换尚未完成。 |

| `backend/` 文件 | 职责 |
|---|---|
| `mod.rs` | 编译器唯一状态、公共入口和恢复布局登记。 |
| `compile.rs` | 消费已译码 Block，建立标签、实际入口及稀疏控制流的冷出口。 |
| `artifact.rs` | 不可变产物、原生 PC 区间及精确恢复查询。 |
| `aliases/` | 独占区域的整区寄存器使用分析、GPR/Q lane 分配和入退场；不另建运行期状态。 |
| `emit.rs` | 共享操作分派及操作完成后的证明维护。 |
| `registers.rs` | 寄存器驻留契约、帧装入与写回、常数物化。 |
| `a64.rs` | A64 原编码保留及寄存器重命名。 |
| `arithmetic.rs` | 整数运算与延迟标志位发射。 |
| `memory.rs` | 各访存族共享的基址装入、有效地址与寻址编码。 |
| `memory/alignment.rs` | 逻辑 SP 对齐检查与片段内证明。 |
| `memory/commit.rs` | 成功后的共享恢复点与基址写回提交。 |
| `memory/fault.rs` | 同步 Data Abort 的原基址/索引别名恢复。 |
| `memory/transfer.rs` | 整数单寄存器访存、扩展载入及预取。 |
| `memory/exclusive.rs` | 保留硬件监视器的独占载入、条件存储及状态提交。 |
| `memory/pair.rs` | GPR 成对访存、双结果提交及必要的寄存器借用。 |
| `memory/simd.rs` | SIMD/FP 单寄存器与成对访存。 |
| `control.rs` | 内部跳转、条件分支、调用和冷出口。 |
| `control/native.rs` | 普通 A64 的原生分派出口、相对衔接前缀及对应恢复区间。 |
| `cache.rs` | A64 地址型 cache 指令、原生 barrier 和 typed IC/ISB 出口。 |

控制服务按连接、线参数接收、压力监测组织；压力策略、目录清点和事件等待是同一监测器的关联实现，不再各建管理链。`start` 同步接管 FD、核对 UID 并返回认证 future，`run(self)` 消费服务所有权、立即首报；Hosted 在辅助线程运行该 future，构造不等待 Sentry 认证。资源提交并释放表锁后才唤醒监测，反向 RPC 不持资源锁。

监测预开一个 CLOEXEC 目录并复用固定缓冲，耗尽 FD 后仍可清点。服务另持取消用 FD 引用，同步 shutdown 可打断认证和挂起写入；单纯等待 zbus 的异步 close 可能先等待写锁。zbus 默认还有自己的连接驱动线程，shutdown 不等于 join 其内部任务。Hosted 停止时 shutdown 取消端点并 join 自己拥有的服务线程；协议映射保留到全部原生读者和服务退出。它不宣称独占 zbus 内部任务的 join 权威。

## 共享 ABI 与 syscall 服务

共享布局的权威是当前 `core/pkg/sentry/platform/systrap` 的 Go 声明。`shim/tools/abi` 从实际字段生成只含 `unsafe.Sizeof/Alignof/Offsetof` 查询的 Go overlay，以产品的 android/arm64、CGO=1、NDK/API26 和 `rosetta_mobile_assets` 条件编译求值，并与 `go/types` 读取的实际编译依赖逐字段互验。overlay 不修改原包，不另写结构声明；Rust 只使用 `shim/abi` 生成的偏移、尺寸、对齐、数组维度和状态常量。旧模块的手写 C 头不作为当前布局来源。

源码中只保留运行时使用的 Rust 布局定义，不保存 Go 依赖文件或目录的指纹快照。`--check` 使用当前 Go 工具链与产品目标条件重新计算 ABI，并与现有定义逐字比较；改变无关实现而布局不变时不要求再生。该校验接入 `:shim:check` 和根 `qualityCheck`。Cargo 只把实际 Rust ABI 定义纳入编译器指纹，不调用 Go、不枚举 Go 工程。生成中间模型、编译器身份和命令只写入忽略提交的诊断报告。完整产品仍须把同一次构建的 Go 与 Rust 产物一起验收。

双页服务只借用唯一 AddressSpace 的现有映射。构造时逐段校验两整页的覆盖、精确 R/RW 权限、MAP_SHARED、文件 dev/inode、文件偏移和实际文件长度，拒绝非零初始 state，全部通过后才固定两页；几何地址不能代替来源和权限证明。raw view 不拥有区域，调用方必须让地址空间和文件长度持续有效到所有服务与关闭调用退出。服务对象一生只能启动一次，同一个本地 stop 不可复位。

```mermaid
sequenceDiagram
    participant S as Sentry
    participant W as 原生 syscall 服务
    S->>S: 写 sysno/args，原子增加 state
    S->>W: FUTEX_WAKE(state,1)
    S->>S: FUTEX_WAIT(state,本次序号)
    W->>W: Acquire state，执行 dispatch，Release 写 ret
    W->>S: 重复 FUTEX_WAKE，直到确实唤醒一人
    W->>W: 更新本地已交付序号，等待下一请求
```

请求页只由 Sentry 写，回复页没有 response state。正常回复须保留上游的 wake-until-one：首次 wake 可能早于 Sentry 入睡，返回 0 不能视为已交付。普通停止 wake 也不能复用，因为它可能唤醒正在等待回复的 Sentry，让旧 ret 被误读为本次结果。

关闭者设置本地 stop 后，重复 `FUTEX_CMP_REQUEUE(state, wake=1, requeue=0, target=stop, cmp=已交付序号)`，直到真实服务线程退出再 join。已交付序号只在真实 ret 已写、正常 wake 返回 1 后推进；新请求发布后比较失败，关闭者不唤醒其回复等待。比较与 wake 由内核按同一 futex 锁排序，不改两个用户字段，也不搬移等待者；有效对齐的本地 stop 只是所需的第二地址。[Linux futex 实现](https://github.com/torvalds/linux/blob/v5.4/kernel/futex.c)与 [FUTEX_CMP_REQUEUE 语义](https://man7.org/linux/man-pages/man2/FUTEX_CMP_REQUEUE.2const.html)提供该条件唤醒机制。

正常等待没有周期超时；关闭期重复唤醒封住检查 stop 后才入睡的窗口。停止标记不表示映射可以释放：futex 真错、原生操作阻塞或服务失败时，必须保持所有者到线程退出，或走既定执行器终止和死亡确认。被中止的请求由 Sentry 现有 attachment 死亡确认取消；控制断连不能冒充进程死亡。目前独立调用端已经执行实际 mmap/mprotect/munmap/membarrier 分派，产品的完整 Hosted 和死亡联动仍未接入。

## Context 调度与现场回交

Queue 保留上游共享控制字、64 位槽值和 32 位票号。Sentry 先增加 end，再发布完整槽值，因此消费者看到 end 不等于 start、槽内票号却未匹配时，必须等待本次发布；不能把它跳过或当成损坏。匹配槽的 CAS 将它替换为 invalid，才取得该 CID 的唯一 payload 所有权，再递增 start、写逻辑 Msg.Context、ThreadID 与 AckedTime。票号和计数按原生 u32 环绕，不以 debug 溢出或额外 wake 预算改变协议。

协议视图复用同一个 AddressSpace 映射校验，检查完整覆盖、精确权限、文件来源和偏移连续性。队列、context 和 Msg 的逻辑区间不能重叠，同一文件的 backing 范围也不能别名覆盖。Queue 校验全部来源后固定队列和全部 context 槽覆盖的页；Thread 在初始化 State 的 Acquire 之后核验 Self/ID，固定 Msg 完整页以后才承担 Asleep 写入和 active 计数义务。构造失败不提前固定部分范围，也不改变 Msg 或 active 计数。所有视图不拥有第二份映射，调用者须保持地址空间与 backing 长度稳定直到读者退出。

```mermaid
flowchart LR
    P[Sentry 发布槽] --> C[CAS 认领 Context]
    C --> F[导入唯一 Frame]
    F --> I{待处理中断}
    I -->|有| R[构造既定中断事件]
    I -->|无| E[执行最终 A64 代码]
    E --> R
    R --> S[导出 payload 与完成元数据]
    S --> T[Release 发布 State]
    T --> W[条件归还 ThreadID 并按需 wake]
```

A64 GP、逻辑 SP/PC、完整 PSTATE 和 TLS 对应 Frame 的架构字段。TC.FPState 是 Linux FPSIMD **去除 header** 后的 520 字节有效载荷，顺序为 FPSR、FPCR、32 个 Q；其余数组容量不被覆盖。Android 偏移从现有 NDK UAPI 类型派生，不另写 C 结构。Frame 每次全量导入导出，不另设 FP owner、GuestImage 或上次线程寄存器缓存。源语义来自固定 gVisor release 的 `sysmsg/sighandler_arm64.c`，可从子模块 Git 对象核对；该 C 实现不进入新模块构建或运行。

DBT 的 SVC 没有经过宿主内核 SIGSYS 回卷，回交使用已有 `ContextStateSyscallTrap`，PC 已在下一条 guest 指令。误用内核信号路径的 `ContextStateSyscall` 会让 Sentry 在 x0 低 32 位等于 -513 时再加一次 PC。系统调用 siginfo 按 Linux UAPI 填写调用地址、编号和 AArch64 audit arch。真正故障交付完整 siginfo；SIGSEGV 缺失 ESR 时明确拒绝完成，不用零误导 Sentry 的取指/读/写分类。软件取指异常明确构造虚拟 IABT，真实读码故障保留 siginfo 并在已知 Data Abort 时转换其取指分类，详见[Hosted 取码](shim-hosted.md#取码与产物复用)。

完成先写全部 payload，归还 activeContexts、写 LastThreadID 和 CNTVCT_EL0 时间戳，再 Release 发布终态。此后只访问协议原子字，不再读写 payload。ThreadID 的清理使用强 CAS：仅当前值仍是旧线程 ID 时改为 invalid；如果另一线程已取得同一 CID，则保留新 ID。这样保留上游 State 在前、ThreadID 清理在后的可见性，同时避免迟到 store 覆盖新所有者。该保证依赖逻辑线程 ID 在旧线程退出并 join 前不复用。未完成 token 的 Drop 发布 UnexpectedDeath；Go 先判断该状态，不消费未导出的现场。唤醒错误保留诊断，不能当作执行器已死亡或可以提前释放映射。

Thread 的 active 标记只记录它实际承担的共享计数义务，防止停止和析构重复减数。等待保留睡眠前第二次领取，封住 Sentry 因 active 充足而不 kick 的窗口；没有任务才进入原 wake-token/futex 路径。spinning FIFO 是 Rust 执行端私有状态，Go 不观察其内存布局；它按原算法管理超时及再排队，不增加共享 schema。关闭只唤醒 numThreadsToWakeup 这个 worker 等待 key，重复到真实退出再 join；不修改共享预算或伪造 Context 完成。

当前独立调用端已用真实 Go producer、kick 决策和 SleepOnState 驱动上述路径。`Context::execute` 在最后一次确认通知之后检查 RunControl，再读取并清除当前 TC.Interrupt；没有本地暂停/停止及共享中断才进入代码，且产物起始 PC 必须等于当前 Frame.PC。Hosted 按精确恢复 PC 重新选取或编译入口，保留未完成 token，不重跑原片段的前缀。

## 原生控制与执行阶段

既定控制 pipe 的只读端由实际执行线程自行绑定 `F_OWNER_TID` 和 `SIGCHLD`；强制终止读端由进程自行绑定 `F_OWNER_PID` 和 `SIGKILL`。FD 必须是只读、NONBLOCK、CLOEXEC 的 FIFO，声明复用现有 NDK/Linux UAPI。绑定后立即检查旧数据或 EOF，因为开启 O_ASYNC 不重放之前的事件。`KillReceiver` 的已有数据或 EOF 会立即请求本进程 SIGKILL；正常实例由 Hosted Executor 持有至退役，不能随创建线程退出而丢弃。

控制绑定期间临时屏蔽会读取接收器的六个托管信号，发布稳定接收器后恢复原来五个故障信号的 mask 位并启用 SIGCHLD；失败恢复六位，其他位始终不覆盖。多来源绑定只保存最初附着前的 SIGCHLD 位，不用第二次绑定时已经启用的值覆盖它。受控执行线程还须在出生时屏蔽未托管的异步信号，防止控制通知嵌套在未知宿主 handler 中后直接返回 guest；Hosted 在创建 pthread 前临时屏蔽创建者的 CHLD，新线程继承后设置执行 mask；仍须 APK 验收，独立进程不代表产品安装。

`ExecutionThread::new_with_wake` 供专用原生线程使用，附着前 SIGCHLD 必须已屏蔽，否则构造失败。内部创建两端 NONBLOCK/CLOEXEC 的 Unix stream socketpair，接收端在目标线程内绑定 F_OWNER_TID/SIGCHLD，写端成为交给控制者的 `Wake`；外部 pipe 入口仍只接受原只读 FIFO。注册后回读 ASYNC/NONBLOCK，再补读旧数据或 EOF，确认完成后才可向控制者发布线程就绪。回读用于检查 [Linux socket fasync 注册](https://github.com/torvalds/linux/blob/v5.4/net/socket.c#L1283)可能隐藏的底层注册失败，不在每次 run 查询。

控制者先发布真实 stop/pause 条件，再调用 `Wake::notify` 发送一个字节。它不携带命令；EINTR、EAGAIN、EPIPE 保留原错误，发送成功不表示已经停车，关闭仍须重复通知并实际 join。MSG_NOSIGNAL 避免读端退役后的晚通知触发控制者 SIGPIPE。MSG_DONTWAIT 只排除缓冲等待，Unix GC 和内核分配仍可能等待；通知只在普通控制路径使用。内核的 fasync owner 保留原 pid 对象，目标退出以后不会误投数字 TID 相同的新线程；它不保活原线程，也不代替 join。

带内部来源的 Registration 注销前先屏蔽 SIGCHLD，再清 TLS 和关闭接收端，恢复后仍保持原来的 blocked 状态到内核线程退出。它防止 TLS 已删除、原线程仍活着的尾窗把迟到 SI_SIGIO 转给宿主旧 callback。屏蔽或 TLS 清除失败时记录错误并保留 inactive 节点及 FD，不能把 Drop 当成已经完全回收。普通外部 pipe 登记仍恢复最初的 SIGCHLD 位。专用线程由 Hosted 编排出生、最终退出和控制者 join，Wake 强引用保持到 join 完成。

同一登记节点只保留一个 pending 字，表示待确认通知或尚未完成的排空义务。无 pending 的确认路径不读取来源；有 pending 时先交换清零，再对每个已绑定来源各做一次至多 4096 字节的非阻塞读取。不能按一个 si_fd 只选一个来源，因为标准 SIGCHLD 会合并。读到数据、EINTR 或错误会重新置 pending，只有各来源均实际 EAGAIN 才不再置位，读后没有清零操作。大容量或 packet pipe 因而分批继续，最终 EOF 不会因标准信号合并而永久滞留；持续写入也不能延长单次 handler。每次读取使用独立栈缓冲，允许同线程重入。EOF 保留为 EPIPE，其他错误保留实际 errno，不能假装没有通知。

原生入口在保存宿主现场并建立有效 Frame 返回地址后，先发布原共享 Msg.None，再检查 pending。通知落在此前的入口前缀只置 pending，随后由入口门检查；落在可放弃的入口装载段直接恢复宿主，尚未执行 guest 的 Frame 保持原值；落在 Artifact 内则通过同一份逐 PC 恢复记录重建 Frame。退出开始及故障/中断恢复入口发布 Msg.Prep。退出中的迟到通知保留到下一次确认，当前已经形成的 syscall 等事件继续完成，不能被覆盖为中断。

`Stop::Interrupted` 只是本次原生调用返回的内部控制原因，不能直接发布成 Linux SIGCHLD 或消耗 Context token；调用方检查真实停止条件和当前 TC.Interrupt 后决定继续或完成。内部跳板用独立返回值表示它：A64 正常返回仅包含托管 PSTATE，x64 保存 guest RAX 后返回零，guest RAX 等于全一不产生歧义。同步故障与恢复错误优先检查，不把任意故障现场 x0 当作返回原因。

SIGCHLD 的 FASYNC 通知使用 Linux 的 SI_SIGIO；普通 child/user 通知仍先走宿主原处置链，再检查控制 pipe，以容纳标准信号合并。默认忽略不卸载全局 dispatcher；显式 SIG_IGN 保留自动回收子进程的语义，一次性 handler 保留 Linux SA_NOCLDWAIT 行为，依据分别是 [Linux fasync 递送](https://github.com/torvalds/linux/blob/v5.4/fs/fcntl.c#L749)与[信号处置和子进程回收](https://github.com/torvalds/linux/blob/v5.4/kernel/signal.c)。其他五个托管信号转交原 handler 后，同样用外层原始 ucontext 检查 sticky pending，防止内层控制 handler 已读空 pipe、外层却重新进入无限 guest 循环。恢复处理不分配、不取锁。

附加过滤使用 33 条栈上 cBPF：拒绝 execve、execveat、clone、clone3、ptrace、process_vm_writev、kill、tkill；process_vm_readv 与 tgkill 的目标限当前进程，futex 走较短允许路径，其余由既有宿主策略继续判定。先设置 NO_NEW_PRIVS，再安装无 TSYNC 的策略；仅 EINVAL/ENOSYS 尝试同程序的 prctl 安装，该路径不保留 SPEC_ALLOW 的推测执行策略。安装失败必须退役该线程，不能发布 TID；辅助线程须由未过滤控制线程创建。这些机制已用于 Hosted 的 CreateThread → 映射/初始化 Msg → StartThread，Ready 前 syscall 服务及取消/join；其真实 Worker/ART 环境仍需产品验收。

## 生成代码的成本约束

当前后端让普通 guest GPR 留在硬件寄存器中；x16/x17 用作临时值，x27 保存地址窗口基址，x28 指向寄存器帧，Android 的 x18 保持宿主值。对应 guest 寄存器在帧中有逻辑保存位置，不能把宿主 TLS 当作 guest TLS。

- 可直接保留的 A64 数据处理仍是一条原生指令。普通加减立即数由后端选择原生立即数形式。
- A64 数据处理的保留寄存器和 SP 根据原始编码的 GPR 字段重命名。零寄存器、SP、立即数和 SIMD 字段分开处理；只装入实际读取的值，只写回实际修改的值。两个临时寄存器不足时，借用本指令不触及的普通寄存器，保存其原值并在结束前恢复。
- 普通访存形成 `宿主地址 = 窗口基址 + guest 地址`，可编码的位移保留在 LDR/STR 内。普通目的寄存器直接接收 load 结果，避免额外复制。
- A64 整数单寄存器访存保留可编码的 unsigned12、signed9、寄存器扩展及缩放寻址；支持前后索引写回、带符号扩展载入和 PC 相对载入。基址与数据均为非保留 GPR 时，前后索引路径为地址映射、原生访存、直接减去窗口基址提交，共三条指令；SP 或保留寄存器仍有帧装入与提交成本。这是发射形态，不是整程序性能测量。
- GPR 的 LDP/STP W/X、LDPSW 以及 SIMD 的 LDP/STP S/D/Q 保留单条原生成对指令，保持其故障、可能的部分 store 和硬件原子性条件。普通基址不写回时为地址映射与原生访存两条；写回再加一条基址提交。双保留 GPR load 在无写回时直接使用 x16/x17；需保留写回地址或双保留 store 源时才借用普通 GPR。重复 store 源共用一次装入，不借用普通 GPR。
- SIMD B/H/S/D/Q 单寄存器访存支持 unsigned12、signed9、前后索引及扩展寄存器偏移；literal 支持 S/D/Q。Q0–Q31 直接驻留硬件，scalar load 用原生行为清零高位，store 不改源寄存器其他 lane。访存地址按实际字节数编码，整数 ALU 宽度不承担 Q 宽度。
- A64 以 SP 为基址时，额外检查原逻辑 SP 的 16 字节对齐，不能只检查有效地址。检查复用已经装入的基址，用不改变 NZCV 的 AND、CBNZ 跳到冷故障出口；普通 GPR 访存不增加这项检查。对齐证明仅在片段内有效，SP 加减 16 倍数可保留，未知 SP 写入或真实分支入口清空；跨片段或改变 SP 后的恢复不能直接沿用此证明。
- x64 的整数寄存器驻留在 x0–x15。运算产生延迟标志位记录，完整 RFLAGS 在冷退出时物化；同一基本块内可直接使用 NZCV 的条件跳转不先构造 RFLAGS。延迟操作数目前占用固定寄存器，仍有真实的附加指令成本。
- 片段内条件分支直接指向后端标签，循环回边不反复进入 Rust，也不重复完整保存现场。
- 标签只为真正的片段内分支目标建立，不为每条普通指令分配树节点。
- x64 访存目前使用保守的 DMB 排序，不能据此声称达到 Box64 的访存性能。屏障分析、未对齐与原子访问的完整语义和实测仍须一起完成。

### 普通 A64 可达区域

普通入口沿本次 Source 已提供的直接跳转和条件分支收集节点，前跳到循环判断、后跳到循环体以及分支合流可在同一个 Artifact 中执行。实际入口可以高于来源起点；跳过的数据和空洞不参与译码或字节校验。恒真条件在前缀扫描时即结束顺序路径，不让不可达指令影响区域分类。未来节点的非法或未实现指令生成其真实 PC 的退出，未走到的分支不提前报错。

Hosted 首次冷读取得实际入口所在的完整页，供上述扫描选择真实指令；不把页首当作执行入口，也不把整页都保存为依赖。若短读或 EFAULT 未取得入口的完整四字节，仍由实际入口的取码探针交付真实故障，成功时只使用该入口的四字节来源。当前页内映射权限一致，额外读取不会越过另一页或扩大执行权限。

来源外、跨度预算外以及新遇 LDXR 的普通边保留为区外出口，不请求新页或登记待补缺边。前缀已经进入的独占区域继续使用[独占区域](#a64-独占访问)的整体计划，避免普通扩区扩大其寄存器借用范围。调用、返回和间接跳转结束当前区域，但可经下节的原生分派衔接已有产物；SVC、IC 和 ISB 仍返回 Rust。区域内部共享当前恢复 owner 与执行许可，不增加循环轮询；源码修改和映射编辑遵守[Hosted 的一致性与暂停契约](shim-hosted.md#取码与产物复用)。

条件分支按实际生成码距离编码，不能用 guest 字节数推断 native 位移。通常一遍发射保留短分支；超出 TBZ/TBNZ 的 14 位或 B.cond/CBZ 的 19 位范围时，才发射反条件跳过一条 B。最多以全长布局作为跨度上界，再将安全分支收短；只删除四字节不会增大其余边的绝对位移，前向候选同时扣除自身删除量。IR 与别名计划只生成一次，重发前释放上一遍代码和恢复记录。每条新增指令仍归属原 guest PC，SP 故障分支使用同一距离处理。

Box64 的 [add_next 与内部目标分析](https://github.com/ptitSeb/box64/blob/e2345d735af36f7915ab861a55b489d69f2350c7/src/dynarec/dynarec_native.c)提供工程参照：区域包含多个基本块，先确定内部边与状态，再生成代码。本实现复用已有 Source、标签与精确恢复，不引入其 x64 专属缓存图或执行器。

### 普通 A64 跨产物衔接

普通 A64 的 Jump、Call、Return 和 Fallthrough 出口可转入固定原生分派器，在同一次执行许可内接续另一份 Artifact。只有不含独占区域、没有待补静态后继的 A64 产物生成衔接前缀（chain prefix）；x64、独占和带缺边的产物保持冷退出。SVC、IC、ISB、非法指令及故障出口也保留原来的退场语义。

Artifact 只保存 `chain_offset` 这个相对偏移。Executable 发布时才结合 Arena 执行映射计算实际入口，并建立引用唯一 Source 字节的原生段表；编译产物仍不含运行时地址。调用出口按原语义捕获目标并提交完整 LR，包括 BLR x30 先取旧 LR 作为目标；别名归位后才交给分派器。Frame 的宿主返回地址始终指向原跳板，未命中时仍沿同一出口完整离场。

分派器只暂存自己使用的 x0–x4、x30、Q0/Q1 和 NZCV，保留其余寄存器驻留。它通过本次调用的 `NativeControl` 访问索引，完成目标与完整来源核对后恢复工作集，再进入目标衔接前缀。prefix 使用该目标真实入口的标准恢复布局；没有 pending 时跳到原入口，包括来源起点低于入口时原有的初始跳转。有 pending 时保留目标 PC，形成普通 Jump 出口并完整离场，不清通知，也不把已执行的调用重新做一遍。

`NativeControl` 是一次原生调用的进程内 ABI，布局只由 Rust 类型定义并向发射器提供偏移；它不增加 guest Frame 或共享 systrap 字段。固定分派器的索引、发布同步、唯一 Active 交付和晚通知处理见[Hosted 原生分派](shim-hosted.md#原生分派与发布同步)。这一机制省去命中时的 Rust 完整入退场，仍承担工作集保存与完整源码比较，完整成本统一见[性能说明](../development/performance.md)。

### A64 独占访问

LDXR/LDAXR 与 STXR/STLXR 的成功由真实硬件独占监视器决定。字节、半字、字与双字形式保留原生宽度和 acquire/release 次序；CLREX、LDAR/STLR 也执行原生操作。状态寄存器按 W 写入清高位，SP 与 XZR/WZR 保持不同语义；受约束的 status/data/base 重叠选择明确的非法指令行为。

编译器为含独占 load 的区域分析可达路径和整区寄存器使用。直接分支及重试回边在同一 Artifact 内执行；向前或向后的目标都可纳入，实际冷入口位于来源中部时先跳到入口标签，回边不重做入场。来自不连续地址的指令仍按可达控制流紧凑发射。

| 阶段 | 实际状态与成本 |
|---|---|
| 冷入场 | 公共汇编清除上一 Context 或宿主留下的监视器。别名计划在区域前将虚拟保留 GPR、SP 和实际使用的 TLS 放入整区不用的普通 GPR；没有空闲 GPR 时借空闲 Q 的 64 位 lane。载体的原 guest 值仍在入口已经完整的 Frame 中，不重复保存同值。 |
| 独占区域内部 | 虚拟值直接在 GPR 或 Q lane 中读写；需要暂借普通 GPR 时，其原值暂放空闲 Q lane。引擎不在该路径读写私有 Frame、不返回 Rust、不调用 `process_vm_readv` 或插入轮询访存。guest 自己的访存仍照常执行；真实通知通过信号和逐 PC 恢复处理。 |
| 冷退场 | 先将全部虚拟值提交到 canonical home，再恢复借用的 GPR/Q。各个真实完成阶段对应恢复记录，无第二套运行期监视器状态。 |

[DynamoRIO 的独占监视器研究](https://dynamorio.org/page_ldstex.html)说明，保留寄存器落槽和跨块辅助调用本身就可能使重试无法前进。这里选择完整原生区域；不把 CAS 对 ABA 的弱化当成等价 LL/SC，也不通过总让 STXR 失败处理缺失能力。同机原生机制实验中，LDAXR/STLXR 之间插入实际同 PID `process_vm_readv` 后，两核均无成功；这支持移出该辅助调用，不是完整程序提速或普遍不可能性证明。

BR/BL/RET、IC/ISB 仍保留各自冷边界，不因静态分析遇到尚未配对的 load 就改成未实现指令。跨这些冷边界保持监视器进展尚未解决；这不能用调用约定作保证。LDXP/STXP、LSE 与寄存器资源完全耗尽的区域也尚未完成，必须明确报能力错误。

CNTFRQ_EL0/CNTVCT_EL0 读取同一宿主计数域，与 Sentry 的采样及 vDSO 参数配合；保留原 Rt 的重命名与精确恢复，不转成 syscall，也不借此放开 timer 控制或 PMU 寄存器。[Arm 的系统计数器说明](https://learn.arm.com/learning-paths/servers-and-cloud-computing/arm_pmu/assembly/)解释了频率与计数值的关系。BRK 交付真实 EL0 陷阱并沿既有恢复路径返回 guest。

这些是代码形态约束，不能代替普通程序的性能结果。Box64 的固定源码在 `third_party/box64/src/dynarec/arm64/`：`dynarec_arm64_emit_math.c` 根据 `gen_flags` 选择 native flags、立即物化或 deferred flags；`../dynarec_helper.h` 用访存序列分析安排屏障。新后端应按实际语义与生成代码核对这些机制，不能因为采用同样的名称就视为成本相同。

编译器内容身份由 `build.rs` 递归覆盖生产源码、私有执行 ABI、依赖、共享消息 schema，以及可观察的目标、cfg、profile 环境覆盖和常规 Cargo 配置。它包含拆分后新增或移动的源文件；测试目录不参与内容身份，测试整理不会改变已有编译产物的身份。`Compiler::FINGERPRINT` 不能代替来源字节比较、依赖验证或运行硬件条件，也不能独自证明任意 `cargo rustc` 追加参数或 `--config` 入口的完整构建身份；完整产品构建身份、缓存包、导入及持久化仍未实现。

已有 Cargo 配置文件参与内容身份；不存在的配置路径不登记为输入依赖，避免没有源码变化也反复判为过期。配置的装载与编译设置变化仍由 Cargo 追踪。

运行时 Target 与构建指纹是不同条件。即使源码与机器码相同，原生特性要求不同的产物也不能丢掉各自 Target；发布、共享和派生恢复探针均保留原条件。真实缓存必须同时校验构建身份、Target 和 Source，不能仅以机器码哈希或 Rust 的进程内 Hash 作为持久缓存身份。缓存格式、索引与持久化仍未实现。

## 同步故障与精确恢复

`Frame.flags` 对 A64 承载完整 guest PSTATE。NZCV 占位 31:28，DIT 占位 24；`Target::a64_pstate_mask` 是托管掩码的唯一派生处，其余位保留调用方的 guest 值，不导入宿主状态。单步、BTYPE、TCO 等执行语义仍须各自实现。

| guest DIT 条件 | 执行边界 | guest DIT 指令 |
|---|---|---|
| 未提供 | 只托管 NZCV，不读取或改变宿主 DIT；Frame 位 24 只作不透明保存。 | 在原 PC 返回软件构造的 `SIGILL/ILL_ILLOPC`，不发射宿主 DIT 指令。 |
| 已提供且宿主满足要求 | 保存宿主 DIT，装入 Frame 的 DIT；离场读取当前值，正常与故障返回均恢复宿主。 | MRS、MSR 寄存器形式和 MSR 立即数形式保留真实原生效果；保护 GPR 沿用既有重命名。 |

MSR 立即数形式接受完整 imm4，即 0–15，按最低位决定开关；寄存器形式只取输入位 24，MRS 只返回该位。编码和行为见 [Arm A64 指令手册 MSR immediate（印刷页 658–660）](https://documentation-service.arm.com/static/67e40f3398aa3c3b6eea6a85)。无特性异常的地址和 Frame.PC 均为原指令位置，`native_pc`、`syndrome` 为 `None`，不能伪造宿主 SIGILL 或 ESR。

正常 A64 离场先保存 guest x0，再通过原生返回寄存器 x0 交付当前托管 PSTATE；`Registration` 清除活动实例并检查内部错误、故障后，才将正常结果按 Target 合并回唯一的 Frame。故障路径直接恢复宿主，不提供有效的 PSTATE 返回值，不能再次覆盖已恢复的现场。恢复器从被打断的原生现场取得当前 DIT；纯整数完成先合并该值，再仅覆盖软件计算的 NZCV，不能退回入口旧 DIT。x64 仍由独立的 RFLAGS/deferred 规则处理，不把 RFLAGS 位 24 当作 DIT。

原生跳板按已发布产物和 ISA 选择普通或 DIT 入口、出口，共享 guest 装入和宿主恢复主体。宿主与 guest 的保存序列分别由同一汇编宏展开，不用内部函数调用覆盖 guest 链接寄存器，也不在普通路径加入模式判断。DIT 入口仅在既有 272 字节宿主栈帧末尾保存宿主 DIT，没有模式槽或第二份 guest 状态。普通入口不访问 DIT，故障返回也选择对应的宿主恢复入口。guest 保存完成才恢复宿主 DIT，随后恢复宿主寄存器；不逐指令查询硬件。原生跳板在正常与故障返回时均恢复入口保存的宿主 NZCV；[AAPCS64](https://github.com/ARM-software/abi-aa/blob/main/aapcs64/aapcs64.rst#general-purpose-registers) 不要求普通 C 调用保持 NZCV，完整宿主 PSTATE 管理也尚未完成。

DIT 的时序约束针对架构定义的适用序列及其数据值，不能推导任意含数据相关分支或地址的程序恒时，见 [Arm 架构勘误 D23813（PDF 页 142–147）](https://documentation-service.arm.com/static/690b6d106f7db8243c22d513)。这里实现真实状态与指令效果，功能测试不构成整程序时序证明。

每个原生区间指向一份共享位置描述，记录的是恢复规则和逻辑 PC，不在每个区间复制完整寄存器数组。普通状态按固定入口契约恢复；只有借用寄存器、临时结果和多条展开的中间状态需要额外位置记录。真正的 guest load/store 单独标记，内部状态帧的访问故障不会伪装成 guest 访存故障。

独占区域的描述还记录虚拟 GPR/TLS 所在的 Q lane 与被借用的 Q 集合。恢复先从未改动的原生向量现场读取 lane，再用同一 Frame 中的原值恢复 guest Q；不能先覆盖向量，再从已经恢复的 guest Q 读取虚拟值。该描述只用于冷恢复，不在正常执行时逐点查询。

load 指令成功后立即进入下一条 guest PC 的恢复阶段，不能为了补齐尚未写回的结果重新读取 guest 内存。保留目的寄存器的载入结果从临时硬件寄存器取得；x64 8/16 位载入与故障现场中目的寄存器的高位合并，32 位载入清零高位。这里的原目的值来自当前硬件现场，不能拿可能已过时的入口帧替代。恢复记录的变化不增加正常执行的机器码。

前后索引的逻辑基址只在访存成功后提交。尚未规范化的基址由恢复记录从映射地址减去窗口基址得到，载入结果从当前硬件寄存器取得；故障前不提前写回，也不以恢复时重读内存完成载入。载入目的与基址重叠时选择 Arm 允许的禁止写回行为（WBSUPPRESS）；存储重叠保留原源值。编码编号 31 对应的 SP 与零寄存器是不同架构值，不构成这种重叠。

成对 load 的两个目的重复时，明确选择 Arm 允许的 UNDEF 并报非法指令，包含 WZR/XZR 或 Q31 的重复；不能让宿主任选 NOP 后继续提交未产生的结果。SIMD Qt 和同编号 GPR 基址属于不同寄存器文件，不抑制写回。普通区域借用 GPR 的原值保存在其既有 Frame 槽，独占区域使用上述 Q lane；恢复记录一直保留到原硬件值归位。两个保留目的的结果逐项提交，期间都能恢复完整现场。[Arm A64 指令手册](https://documentation-service.arm.com/static/67e40f3398aa3c3b6eea6a85)定义上述受约束行为及成对访存条件。

同步 Data Abort 不等于所有 load 目的都保持旧值。Arm DDI0487A.k D1.13.3 要求恢复写回基址及与基址/索引重叠的 load 目的，其他 load 目的为 UNKNOWN。地址映射改变 Rn 后，后端仍须恢复原 guest 的别名：能保留原基址的寻址直接从 x16 减去窗口基址恢复，不增加机器码；合成地址丢失原输入时才保存该值。故障测试严格比较全部已定义状态和内存，UNKNOWN 目的的原生与 shim 原值分别记录，不强迫复刻某个 CPU 的任意选择，也不为此增加正常路径成本。[Arm ARM 原作的该节（镜像）](https://www.bitsavers.org/components/arm/ARM_Architecture_Reference_Manual_ARMv8_Rev_A.k_201609.pdf)

A64 SP 对齐失败在访存发生以前返回 `SIGBUS/BUS_ADRALN`，故障地址为原逻辑 SP、PC 为当前指令，store 不发生。该异常由冷出口直接构造，不制造额外宿主信号，也不伪造内核故障 PC：`Fault.native_pc` 为 `None`；真正内核故障则为 `Some(PC)`。当前独立执行仍以 Frame.SP 保存逻辑 SP，这项检查和基址装入是 SP 访存的真实额外成本，不能用普通 GPR 的两条路径代替其性能结论。

PRFM/PRFUM 是预取提示，保留地址与提示编码，但不做数据访问的 SP 对齐检查，也不建立后续访存可复用的对齐证明。其后出现真实 LDR/STR 时仍检查原逻辑 SP；这与 [Arm A64 指令手册](https://documentation-service.arm.com/static/67e40f3398aa3c3b6eea6a85)的预取操作语义一致。

对无 guest 访存、无同步异常的整数操作，前导代码尚未覆盖输入 GPR。信号恢复可以从这些输入完成同一整数运算及标志位计算，然后停在下一条 guest 指令。这样不必在改写延迟标志位临时值之前额外保存旧操作数。这条规则仅用于已支持的纯整数操作；内存、原子、I/O 或可故障操作不能套用。重命名的原生指令则区分执行前与执行后：执行后尚未写回的值从临时寄存器恢复，借用寄存器的 guest 原值从保存槽恢复。

冷出口用同一份 64 位描述发布出口种类与原指令长度。syscall、ISB 尚未提交时，以已有下一条 PC 减去实际长度重新到达原指令；不能猜测 x64 指令固定为两字节。A64 call 的中间状态同时恢复已捕获的目标和完整 LR，不能暴露常数物化到一半的 LR。

原生层复用 libc 的 `ucontext_t` 布局，按 Linux A64 UAPI 的扩展记录查找 FPSIMD，取得 Q0–Q31、FPCR/FPSR。恢复完成后通过专门的宿主返回入口恢复原生栈、callee-save 和浮点环境，跳过普通的 guest 保存步骤，避免覆盖已经恢复的帧。调用方可以处理映射错误后，从返回的逻辑 PC 继续执行。

`SignalContext` 在 4096 字节 reserved 区单次遍历到合法终止，同时取得 FPSIMD 与实际存在的 ESR（异常综合寄存器），不假定记录顺序，也不在找到 FPSIMD 后提前返回。已知记录校验尺寸与重复，未知有效记录跳过；extra 描述符只校验本地关系，不解引用外区指针。Linux UAPI 要求 FPSIMD 和 ESR 位于 reserved，二者不能借 extra 区补齐。[Linux A64 sigcontext UAPI](https://github.com/torvalds/linux/blob/master/arch/arm64/include/uapi/asm/sigcontext.h)

`NativeState.syndrome` 保存真实内核 ESR，`None` 区别于 `Some(0)`。普通 `Fault.syndrome` 保留该值，软件 SP 对齐异常没有原生 ESR；Hosted 的软件取指事件则明确使用虚拟 IABT。真实取码 Data Abort 仅以已知异常类别及 FSC 转换取指分类，不从 `si_code` 猜页表层级，也不把临时读码 Frame 写入 guest。Sentry 用该类别区分读、写和取指，原生寄存器编号不能直接当作 guest 编号。

首次执行线程登记时安装进程级同步故障处置。先检查信号来源：`kill`、`pthread_kill`、排队通知等宿主异步信号即使打断生成码，也交给原处置，不能读作 guest 访存地址。内核同步故障按唯一 Active 的当前产物判断原生 PC 归属；原生链在进入目标前交付该 owner，固定分派段中的临时状态不套用 Artifact 恢复规则，详见[Hosted 的交付与通知](shim-hosted.md#原生分派与发布同步)。非本实例的信号仍转交原处置。信号处理过程保持 errno，不分配、不取锁。

当前线程身份通过一个进程期内常驻的 pthread key 查询，执行期间只发布或清空当前 Active，不反复设置 TLS。未登记的宿主线程查询结果为空。Registration 独占一个由 Box 分配的稳定节点，发布 TLS 前转成原始所有权，活期持 NonNull，不让 Box 的独占借用与 handler 裸指针交错；没有全局节点链、登记锁或池。handler 只读取本线程节点。注销先清 Active 和 TLS，成功后才还原 Box 并释放。同线程信号返回后注销才继续，因此没有跨线程回收期；清 TLS 失败时保留该 inactive 节点并记录错误，防止 key 指向已释放内存。信号侧不调用 gettid、不遍历其他线程。Box64 的 `thread_get_emu_no_create` 同样使用 `pthread_getspecific`；[Bionic 的实现](https://android.googlesource.com/platform/bionic/+/main/libc/bionic/pthread_key.cpp)是固定次数的线程局部读，没有分配、锁或系统调用。这是 Android 平台实现的依据，不是 POSIX 对所有平台的保证，也不能代替完整故障路径的真机耗时对照。

Registration 同时独占该线程的独立信号栈，复用 Reservation 提供两端 PROT_NONE 保护带和按需提交的 RW 内部，不占用 guest 栈。容量至少 128 KiB，并覆盖两份内核最小帧及 64 KiB handler 工作区；内核最小帧优先读取 AT_MINSIGSTKSZ，较老内核缺席时使用平台 UAPI 静态最小值，再按实际宿主页对齐。栈机制在正常登记时各调用一次 mmap、mprotect、sigaltstack，正常注销时调用 sigaltstack 和 munmap；不在每次 run 分配或重装。注销恢复原 sigaltstack，成功后才释放映射；恢复失败时记录错误并保留映射，不能让内核引用悬空的 ss_sp。该容量不是任意深度嵌套信号的保证。

SA_ONSTACK 是进程全局的 action 标记，dispatcher 保留每个原 action 的该位；只有原来要求信号栈的信号才由内核选择本线程当前 altstack，未登记线程的选择不变。当前生成码的硬件 SP 始终是有效 host SP，因此此策略满足当前执行前提。不能直接把硬件 SP 换成 guest SP：届时须先解决强制选栈与宿主链透明转交，不能只开 SA_ONSTACK 后直接调用旧 handler。[DynamoRIO 的原生信号递送](https://github.com/DynamoRIO/dynamorio/blob/d8c05b4db67be9edc11152a563da692a2fa83837/core/unix/signal.c#L6594)包含完整帧重建，涉及不同职责范围；[Frida 的直接转交](https://github.com/frida/frida-gum/blob/d496938af399b9048dd6b0c44849f97d5a943799/gum/backend-posix/gumexceptor-posix.c#L498)也不保证原 handler 的栈选择，不能照搬为透明性依据。线程附着期间替换了该线程的 altstack，ART 内的处置链和完整 Linux guest 信号路径仍须产品接入验证。

信号文件按同一个 `Registration` 的职责组织：`signal.rs` 维护登记和生命周期，`stack` 拥有并恢复信号栈，`install` 保存进程原处置，`run` 管理本次执行登记，`control`、`mask`、`pipe` 管理本线程通知，`dispatch` 与 `recovery` 处理归属和现场恢复，`forwarding` 保留宿主处置链，`info` 管理完整 siginfo 与 Fault。它们共享唯一登记节点与活动实例，不增加第二份线程身份或管理器。原生跳板由 `runtime/asm/macros.S` 与 `entry.S` 组织，`source.S` 的精确比较叶与 `dispatch.S` 的固定分派器合为同一输入 text 段，保持私有寄存器调用契约；均由 Rust global_asm 内联并计入编译器指纹，偏移来自唯一 Rust 布局。

## 当前能力边界

| 范围 | 当前状态 |
|---|---|
| A64 数据处理、SIMD 原编码 | 已支持保留 GPR、SP、借用寄存器及 GPR/SIMD 搬运的重命名；无冲突形态直接发射。认证密钥、tag 状态等不能借用宿主；仍非完整 A64 覆盖。 |
| A64 地址、TLS、整数单寄存器访存、控制流 | 支持上述偏移、前后索引、带符号载入、literal 与预取；非特权 LDTR/STTR、原子和其他系统指令仍不完整。 |
| A64 GPR 成对、SIMD/FP 单寄存器与成对访存 | 支持上述宽度和寻址；LDNP/STNP、STGP、structure/lane、SVE/SME 等尚未实现，明确报错。 |
| A64 单寄存器独占与有序访存 | 支持上述原生区域、字节至双字宽度、CLREX、LDAR/STLR；成对独占、LSE、跨冷边界进展与寄存器完全饱和仍有缺口。 |
| A64 只读计数器与 BRK | CNTFRQ/CNTVCT 沿真实原生指令执行，BRK 使用真实信号恢复；未放开任意系统寄存器。 |
| 普通 A64 跨产物衔接 | 已实现固定原生分派、完整来源校验、相对目标前缀和唯一 Active 交付；x64、独占和带缺边的产物仍冷退出。 |
| A64 DIT 系统访问与状态 | 按显式 Target 支持三种访问形式、入退场及同步故障恢复；缺席时精确报软件 SIGILL。NZCV、DAIF、SSBS、TCO 等其他系统寄存器访问未因此放开；DIT 之外的完整 PSTATE 执行仍未完成。 |
| x64 MOV、LEA、部分整数运算、Jcc、syscall 边界 | 已有直接 A64 发射。高字节寄存器、复杂操作数、完整入口标志位契约等不完整，遇到未实现指令报错。 |
| PC 区间与同步故障 | 已为当前支持的操作生成逐点恢复记录，能从真实信号现场恢复并返回调用方；不能推及尚未实现的指令或完整 guest 信号语义。 |
| 完整指令、Linux 程序执行、ABI、回调与信号能力 | 必须由本项目独立实现，Box64 只作功能与原版运行对照；当前尚未完成，不以整数子集替代。 |
| 并发/JIT 源码一致性、失效、回收、线程迁移、fork/clone/vfork/exec/非局部跳转 | 尚未完成，不能用不可变验证片段的结果代替。 |
| 产品接入、JIT/AOT 共享缓存、完整 baseline 和端到端性能 | 尚未完成；新旧运行时没有共同管理地址空间、代码缓存或数据库。 |

完整替换须满足[性能归因和验收要求](../development/performance.md#优化分析的必需证据)，包括原版 Box64 完整功能与官方测试、A64 上游完整 baseline、显式 x64 gVisor 诊断、普通程序、精确状态、信号、并发和生命周期。当前子集通过不构成切换依据。

## 开发验证

`./gradlew :shim:check --warning-mode fail` 运行宿主纯翻译测试；根 `qualityCheck` 已包含新模块的宿主测试和宿主/Android Clippy。新模块没有修改旧模块或重新打包旧模块的入口。

独立真机测试覆盖实际机器码执行，尚不代表 APK 内产品验收。与产品共用设备时仍遵守不得在容器或 baseline 运行中安装 APK 的规则。

共享 ABI 更新运行 `python3 shim/tools/abi/generate.py`；`--check` 重新生成并比较实际 ABI，不改写已提交定义。生成文件不手工修改，不格式化。

`bash shim/tools/queue-tests.sh SERIAL REPORT_DIR [CPU_MASK] [released|state] [ROUNDS] [syscall|read|write|interrupt]` 用原 Go contextQueue 和真实 Compiler/Arena/ExecutionThread 回交完整 A64 现场。默认 syscall 事件、16390 轮，自原 q.init 起点自然跨越 u32 票号回绕；released 轮转合法 CID 并等 ThreadID 归还，state 固定 CID、看到完成即复用且不整块清零。保留每八轮一次的 syscall restart 低 32 位特例、完整寄存器/FP/TLS、未使用 FP 尾部、源码整页和计数校验，以及实际发射物。

`runtime::tests::interrupt::every_reachable_runtime_transition_pc_preserves_supported_state` 是显式忽略的原生诊断。父进程在子执行线程的原始 ELF text 上逐条单步，在选定 PC 写入真实控制 pipe，检查实际 SIGCHLD/SI_SIGIO 与未变化的交付 PC，再递送原通知。没有复制跳板、改写指令或寄存器。它覆盖普通入口/退出的 A64 与当前 x64 支持现场、Msg 门、未确认通知及确认后重入；不可达 PC 单独记录，不当作通过。默认测试只执行代表点，不能替代全 PC 诊断，也不能证明专用故障/取消适配段或完整 Hosted 生命周期。

`runtime::tests::interrupt::dit_native_pipe_interrupt_preserves_host_guest_state` 须在实际 HWCAP 提供 DIT 的环境另行显式执行。它逐 PC 检查独立 DIT 入口前缀、退出主体，并检查公共入口最后 BR、公共退出最后 RET 和 guest 无限循环；host/guest 初始 DIT 四组合、真实 guest 翻转、pending 再入场和确认后 NOP 都核验完整支持现场。测试专用跳板在 callback 返回第一条指令采 host DIT，并在回 Rust 前恢复测试线程原值。它不逐 PC 覆盖专用故障/取消适配段；模拟器结果只证明功能，不是手机时序或性能结果。

read/write 事件执行真实访存故障，用原 Go 的 syndrome 解析区分读写，检查逻辑地址、故障 PC 和已定义的完整现场，并保留内核实际 siginfo/ESR；这不代替同条件原生信号逐字节对照。interrupt 事件在发布前调用原 Context.setInterrupt，验证取得 pending 中断时不执行 guest 前缀并清除标记；运行中的异步中断另需完整线程生命周期支持。单消费者复用压力不能代替多消费者的确定性交错、完整 Hosted、普通程序或性能验收。

`bash shim/tools/syscall-tests.sh SERIAL REPORT_DIR [CPU_MASK]` 在设备运行新 Rust 双页服务与当前原 Go `syscallThread.syscall`/hosted `waitSyscall`。测试通过 Go overlay 加入独立入口，原生产源码不变；保留真实参数、errno、同机原生 membarrier query 对照，并双向核验整页共享数据。30 秒是这个独立互通会话的诊断期限，不改变上游 gVisor baseline 时限。测试 peer 的 stdin/FD 约定不进入产品控制协议。

运行 `bash shim/tools/device-tests.sh SERIAL REPORT_DIR [CPU_MASK]` 可交叉编译并执行独立设备测试，取回实际发射物，由 NDK LLVM 逐条反汇编。报告目录保存输入、机器码、恢复位置记录、设备信息与测试日志。恢复测试在每个可达原生指令前插入真实 BRK，从内核现场逐项比较已支持状态；不可达注入点单独列出，不计为通过。报告还保留对应原生现场及恢复后的捕获包。这条命令不安装 APK，也不运行 gVisor baseline。

库内 `boundary_cost_probe` 是默认忽略的边界计时诊断。将交叉编译的库测试二进制放到设备后，用 `SHIM_EMIT_DIR=REPORT SHIM_BENCH_CPU=7 taskset 80 TEST_BINARY runtime::tests::boundary_cost::boundary_cost_probe --exact --ignored --test-threads=1 --nocapture` 显式执行；CPU 编号与亲和掩码必须对应。A64 比较同一段 NOP 或加减分支循环的 Native C ABI 调用与真实 `ExecutionThread::run`，复用已编译和发布的代码；另以 x64 NOP 检查共用入退场路径，其原生参照仍是 A64 NOP，不能作为 x64 原生或 Box64 性能对照。两路使用相同形状的结果缓冲区，在计时外完成分配与初始化；输入复位、返回分类及收集、完整 Engine 入退场计入批次，编译、预热和校验在外。两路 API 与返回分类仍有差异，不能把时间相减当成纯翻译成本。报告记录 ISA、线程亲和性、批次前后 CPU、地址布局和原始样本；地址仍受 ASLR 影响。此诊断不运行 APK、syscall 或完整程序，不能代替产品分层性能验收。

同样的环境变量可显式执行 `runtime::tests::queue::entry_cost::real_context_entry_cost_probe`。它在同一个真实 Queue Context token 上比较 Native C ABI NOP、原始 run、未绑定与绑定空闲控制 pipe 的 Context.execute；后两路包含真实通知确认、TC.Interrupt 检查和 Msg 阶段发布。每层八批轮换顺序，三条 engine 路径逐次复位相同的 x0、x1、flags、入口 PC，结果缓冲形状一致。创建、绑定、认领、预热、完整 Msg 快照与校验在计时外；最后用真实 SVC 完成 token 并核验回交。该实验定位当前 NOP API 固定成本，不代表完整程序倍率、纯翻译差值或 Box64 性能。

当前 Hosted 的完整 shell 与 16MiB SHA256 同条件原生对照、采样归因和独立次数诊断见[性能说明](../development/performance.md)。它不覆盖 APK 或完整工作负载，不能据独立 NOP API、生命周期测试或局部区域收益宣称接近原生；产物与输入身份集中于[复现附录](../development/measurements.json)。

DIT 正向测试默认忽略，须在真实 HWCAP 提供 DIT 的环境显式运行 `SHIM_EMIT_DIR=REPORT taskset MASK TEST_BINARY runtime::tests::dit --ignored --test-threads=1 --nocapture`；硬件前置断言不满足即失败。它覆盖所有 Rt、imm4、真实页故障、保护源装入阶段及各恢复点、宿主与 guest 的相反状态，以及正常与故障后宿主恢复。默认设备测试另覆盖特性缺席的软件异常、前序结果和跳过分支；不能把忽略的正向项记为已执行。模拟器的正向结果只证明功能，不能推广到未提供 DIT 的手机或用作性能成绩。

访存成功矩阵使用与地址相关的数据图案，避免错误地址仍读到相同字节。独立原生对照包括带符号载入边界、基址写回、预取、成对/SIMD 访存及跨页故障；跨页 store 的整个可访问页与同机原生行为比较，不假定失败前绝无部分写入。成对/SIMD 夹具用页对齐窗口，原生 oracle 不经过 Compiler，保持访问宽度、逻辑页偏移和对齐条件。寄存器偏移、PC 相对载入和索引写回还逐原生指令检查成功前后的架构状态，提交时机依据未插桩发射物的实际访存区间，不能用恢复后的 PC 自证；SP 写回与分支合流则用连续指令验证。

成对/SIMD 原生参考把基址、数据和索引重定位到独立 ABI 寄存器，避免破坏 Android x18 和宿主 SP。它不验证硬件 SP 对齐异常，也不保持全部别名拓扑；写回别名和基址等于索引的策略由独立模型及逐字 BRK 检验，不能算作对应原生别名对照。原生故障 PC 必须等于被测指令地址；BRK 必须到达实际访存字，未命中的注入点仍校验完整正常结果。

ESR 验证包含合成 UAPI 记录链和真实 `PROT_NONE` 读写错误；后者核对内核交付的 EC、WnR 等适用字段、故障原生 PC、逻辑地址与完整已定义现场，再修改映射权限并由同一线程重试。报告保留源字、最终机器字、原始 ESR 和 si_code，不从 `SEGV_ACCERR` 猜测页表故障层级，也不读取 ISV 无效时的访问宽度或寄存器字段。

`bash shim/tools/control-tests.sh SERIAL REPORT_DIR [CPU_MASK]` 使用当前新 Rust 服务与未修改的 Go 控制驱动做真实互通，构建独立 release peer，不安装 APK。覆盖认证、首次压力报告、FD 权限与引用、重复批次、退役、真实 EMFILE、零软上限、恢复及断连；临时 stdio 命令只存在于独立测试端，不进入产品协议。库内测试另覆盖首报拒绝/超时、认证/空闲/在途请求取消、真实发送背压，以及反向报告挂起时的正向 FD 交付。这些验证不替代 APK 内执行器生命周期与普通程序验收。
